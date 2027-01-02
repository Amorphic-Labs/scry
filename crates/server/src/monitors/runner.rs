//! The runner loop: every 10 seconds it runs each tenant's due monitors over their ranges,
//! writes each change of an alert to `alerts` once, and records each run in ClickHouse's
//! `core_monitor_run`.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use scry_query::{
    CompileError, CompiledQuery, InvalidTimeRangeError, MetricQuery, Param, ParamValue, Statement,
    TENANT_SQL, TimeRange,
};
use scry_schema::{MonitorRunRow, ReadStats, TenantId};
use scry_store::server::mcp::{ErrorCode, QuerySqlError, SqlLimits};
use scry_store::server::monitors::{FenceGeneration, FetchTenantsError, MonitorRunLock};
use scry_store::{
    CheckReaderTenantError, ClickHouseQueryError, FetchMetricAnswerError, MetricAnswer,
    PostgresError, PostgresQueryError,
};
use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{Instrument as _, debug, info_span};
use uuid::Uuid;

pub(super) mod backtest;

use super::match_history::Certificate;
use super::{
    ALERT_COLUMNS, Alert, AlertState, AlertTarget, Comparison, CrossingGroup, DimensionValue,
    Group, MetricSource, Monitor, MonitorCondition, OnNoData, OpenedAlert, RunStatus,
    RunStatusKind, Severity, Source, SqlParameter, StoredAlert, StoredMonitor, by_monitor,
    json_text, monitors_query, optional_float_text, param, running_source, text,
};
use crate::live::LiveEvent;
use crate::metrics::MetricUnit;
use crate::problem::{FieldError, sql_refusal_message};
use crate::repeat::{IdleWait, Progress, repeat};
use crate::{App, Problem, ProblemKind, notifications};

/// How often the runner looks for due monitors, and so the shortest run period a monitor may
/// take.
pub(super) const TICK_SECONDS: u32 = 10;

/// How long ClickHouse keeps a monitor's runs: `core_monitor_run`'s TTL, 7 days.
pub(super) const RUNS_KEPT_SECONDS: u64 = 7 * 24 * 60 * 60;

/// The most a run reads of its query's answer; a query that returns more judges no group.
const RUN_LIMITS: SqlLimits = SqlLimits {
    rows: 10_000,
    bytes: 16 << 20,
    timeout: Duration::from_secs(30),
};

/// The most a preview shows of a query's answer.
pub(super) const PREVIEW_LIMITS: SqlLimits = SqlLimits {
    rows: 1000,
    bytes: 4 << 20,
    timeout: Duration::from_secs(30),
};

/// An answer's rows keyed by a monitor's groups.
#[derive(Debug, PartialEq)]
struct KeyedRows {
    /// Each group's value.
    groups: BTreeMap<Group, GroupValue>,
    /// Each row's group, in answer order.
    row_groups: Vec<Group>,
}

/// One row of a query's answer by column, as the runner keys it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GroupValue {
    /// The `value` column; `None` for a match monitor, and where the query returned null.
    value: Option<f64>,
    /// The `samples` column; 0 where the query has none.
    samples: u64,
}

/// Reading a tenant's monitors, open alerts or schedules failed, so its monitors wait for the
/// next pass.
#[derive(Debug, Error)]
pub(crate) enum FetchTenantStateError {
    /// Reading the monitors failed.
    #[error("cannot read the tenant's monitors")]
    Monitors(#[source] PostgresQueryError),
    /// Reading the open alerts failed.
    #[error("cannot read the tenant's open alerts")]
    OpenAlerts(#[source] PostgresQueryError),
    /// Reading the monitors' schedules failed.
    #[error("cannot read the tenant's monitor schedules")]
    Schedules(#[source] PostgresQueryError),
}

/// Running a monitor's query failed.
#[derive(Debug, Error)]
pub(super) enum QueryError {
    /// The metric refused the monitor's query, as a change of its definition can.
    #[error("the monitor's metric refuses its query")]
    Compile(#[source] CompileError),
    /// The count has not loaded or was revoked during the read.
    #[error("cannot read the counted metric")]
    Count(Problem),
    /// Reading the metric failed.
    #[error("cannot read the monitor's metric")]
    Metric(#[source] ClickHouseQueryError),
    /// Reading the metric ran past this timeout, so it was given up.
    #[error("the monitor's metric ran past {} s", .0.as_secs())]
    MetricTimedOut(Duration),
    /// The SQL failed, or ClickHouse refused it.
    #[error("cannot run the monitor's SQL")]
    Sql(#[source] QuerySqlError),
    /// The readers don't read the monitor's tenant, or which one they read couldn't be checked.
    #[error("cannot read the monitor's metric as its tenant")]
    ReaderTenant(#[source] CheckReaderTenantError),
    /// Waiting for a replay's swap to end failed.
    #[error("cannot wait for a replay's swap")]
    WaitForSwap(#[source] PostgresError),
}

impl QueryError {
    /// What a person reads of the failure: what ClickHouse's refusal of their SQL says, else the
    /// chain of errors.
    fn message(&self) -> String {
        self.refusal_message().unwrap_or_else(|| {
            let mut message = self.to_string();
            let mut source = self.source();
            while let Some(err) = source {
                message = format!("{message}: {err}");
                source = err.source();
            }
            message
        })
    }

    /// What the author of the SQL reads when ClickHouse refused it, rather than failing it;
    /// `None` for any other failure.
    fn refusal_message(&self) -> Option<String> {
        match self {
            Self::Sql(err) => sql_refusal_message(err),
            Self::Count(_)
            | Self::Compile(_)
            | Self::Metric(_)
            | Self::MetricTimedOut(_)
            | Self::ReaderTenant(_)
            | Self::WaitForSwap(_) => None,
        }
    }

    /// The problem a query answers: a refusal for load or a waited-out reader turn is busy; a
    /// setting the read-only reader refused has its own; any other refusal is about the caller's
    /// own SQL, so it goes back to them as the query's field error; anything else is the server's.
    pub(super) fn problem(self) -> Problem {
        if let Self::Count(problem) = self {
            return problem;
        }
        if scry_store::is_busy(&self) {
            return Problem::internal(self);
        }
        let Some(message) = self.refusal_message() else {
            return Problem::internal(self);
        };
        let is_setting_refused = matches!(
            self,
            Self::Sql(QuerySqlError::Refused {
                code: Some(ErrorCode::READONLY),
                ..
            })
        );
        if is_setting_refused {
            return Problem::detailed(ProblemKind::SettingRefused, message);
        }
        Problem::validation(vec![FieldError {
            field: "/query/sql".to_owned(),
            message,
        }])
    }
}

/// Keying a query's rows by a monitor's groups found no one value per group.
#[derive(Debug, Error)]
enum GroupRowsError {
    /// Two rows of a threshold monitor share one group.
    #[error("two of the query's rows fall in one group of the monitor")]
    SharedGroup,
    /// The rows lack a column the monitor reads.
    #[error("the query's rows have no column `{0}`")]
    MissingColumn(String),
    /// A row has fewer values than the answer has columns.
    #[error("a row of the query's answer has fewer values than its columns")]
    ShortRow,
    /// A `value` or `samples` cell isn't a number.
    #[error("the query's `{0}` column holds something other than a number")]
    NotANumber(&'static str),
    /// The query returned more than a run reads.
    #[error("the query returned more rows than a run reads")]
    TooManyRows,
}

/// Starts the runner loop on `tracker`, running each monitor when it is due, and sending each
/// firing and resolution on `live`. The loop ends on `cancel`, dropping its clone of `live`.
pub(crate) fn spawn(
    app: &Arc<App>,
    live: &broadcast::Sender<LiveEvent>,
    tracker: &TaskTracker,
    cancel: &CancellationToken,
) {
    let (app, live) = (Arc::clone(app), live.clone());
    let looped = repeat(
        cancel.clone(),
        Duration::from_secs(TICK_SECONDS.into()),
        IdleWait::Poll,
        move || {
            let (app, live) = (Arc::clone(&app), live.clone());
            async move {
                run_pass(&app, &live, now()).await?;
                Ok::<_, FetchTenantsError>(Progress::Idle)
            }
        },
        // `repeat` logs a failed pass; the next retries it, and the alerts keep the states the
        // last good pass wrote.
        |_| {},
    );
    tracker.spawn(looped.instrument(info_span!("monitors")));
}

/// The range a run at `now` reads: `range_seconds` long, ending `delay_seconds` before `now`;
/// fails when `range_seconds` is 0.
pub(super) fn run_range(
    range_seconds: u32,
    delay_seconds: u32,
    now: DateTime<Utc>,
) -> Result<TimeRange, InvalidTimeRangeError> {
    let end = now - TimeDelta::seconds(i64::from(delay_seconds));
    TimeRange::new(end - TimeDelta::seconds(i64::from(range_seconds)), end)
}

/// The runner's clock: each run's range ends, and its alerts start or end, now.
#[expect(
    clippy::disallowed_methods,
    reason = "a monitor's range ends at its run, and a snooze ends at a time"
)]
pub(super) fn now() -> DateTime<Utc> {
    Utc::now()
}

/// An alert's or a run's id, drawn at the edge (crates/STYLE.md Data 6).
#[expect(
    clippy::disallowed_methods,
    reason = "each alert of a group and each run is a new occurrence"
)]
fn new_occurrence_id() -> Uuid {
    Uuid::new_v4()
}

/// Runs every tenant's due monitors at `now`. A tenant whose monitors can't be read is skipped
/// until the next pass.
pub(super) async fn run_pass(
    app: &App,
    live: &broadcast::Sender<LiveEvent>,
    now: DateTime<Utc>,
) -> Result<(), FetchTenantsError> {
    for tenant in app.stores.postgres.fetch_tenants().await? {
        if let Err(err) = run_tenant(app, live, tenant, now).await {
            debug!(%tenant, error = &err as &dyn Error, "tenant's monitors not run");
        }
    }
    Ok(())
}

/// Runs `tenant`'s monitors that are due at `now`: one that never ran, or whose next run is due.
/// Every open alert of a monitor that is disabled, snoozed or waiting ends at once: a pending
/// one is dropped and a firing one resolves.
pub(crate) async fn run_tenant(
    app: &App,
    live: &broadcast::Sender<LiveEvent>,
    tenant: TenantId,
    now: DateTime<Utc>,
) -> Result<(), FetchTenantStateError> {
    let postgres = &app.stores.postgres;
    let monitors: Vec<StoredMonitor> = postgres
        .fetch(tenant, &monitors_query())
        .await
        .map_err(FetchTenantStateError::Monitors)?;
    let open: Vec<StoredAlert> = postgres
        .fetch(tenant, &open_alerts_query())
        .await
        .map_err(FetchTenantStateError::OpenAlerts)?;
    let schedules: Vec<Schedule> = postgres
        .fetch(tenant, &schedules_query())
        .await
        .map_err(FetchTenantStateError::Schedules)?;
    // Kept as long as the run log keeps runs; a failure is logged, and the next pass tries again.
    if let Err(err) = postgres
        .execute(tenant, &expired_match_runs_statement(now))
        .await
    {
        debug!(%tenant, error = &err as &dyn Error, "expired match runs not deleted");
    }
    let mut open_by_monitor = by_monitor(open);
    let next_by_monitor: BTreeMap<Uuid, DateTime<Utc>> = schedules
        .into_iter()
        .map(|schedule| (schedule.monitor_id, schedule.next_at))
        .collect();

    for StoredMonitor {
        monitor,
        updated_at,
        ..
    } in monitors.into_iter().map(StoredMonitor::applied)
    {
        let open = open_by_monitor.remove(&monitor.id).unwrap_or_default();
        let source = running_source(&monitor, &app.registry, now);
        let pass = MonitorPass {
            app,
            live,
            tenant,
            monitor: &monitor,
            updated_at,
            unit: source.as_ref().and_then(Source::unit),
            now,
        };
        let Some(source) = source else {
            pass.write(
                transitions(&monitor, &Judgement::default(), open),
                EndReason::Inactive,
            )
            .await;
            continue;
        };
        // A monitor's first run is due at once, at its last change, which two runners read
        // alike, so only one of them claims it; a pass whose clock reads earlier, as a test's
        // does, schedules it at its own time instead.
        let due_at = match next_by_monitor.get(&monitor.id) {
            Some(&next_at) if next_at > now => continue,
            Some(&next_at) => next_at,
            None => updated_at.min(now),
        };
        pass.run(&source, due_at, open).await;
    }
    Ok(())
}

/// What a monitor's query returned: its columns and the rows that fit the limits.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct QueryAnswer {
    /// The column names, in the query's order.
    pub(super) columns: Vec<String>,
    /// Each column's ClickHouse type, in the order of `columns`.
    pub(super) column_types: Box<[Box<str>]>,
    /// Each row's values in the order of `columns`.
    pub(super) rows: Vec<Vec<Value>>,
    /// Whether rows past the limits were dropped.
    pub(super) is_truncated: bool,
    /// What ClickHouse reported reading for it; `None` when it reported nothing.
    pub(super) read: Option<ReadStats>,
}

/// What `source` returns over `range` for `tenant`, within `limits`. A metric's answer has a
/// column per dimension it keeps, then `samples` and `value`.
pub(super) async fn query_answer(
    app: &App,
    source: &Source<'_>,
    tenant: TenantId,
    range: TimeRange,
    limits: SqlLimits,
) -> Result<QueryAnswer, QueryError> {
    match source {
        Source::Metric(source) => {
            let query = source.query(range);
            app.stores
                .clickhouse
                .check_reader_tenant(tenant)
                .await
                .map_err(QueryError::ReaderTenant)?;
            if matches!(source.metric.source, scry_query::MetricSource::Counted(_)) {
                let limit = source
                    .metric
                    .series_limit(&query)
                    .map_err(QueryError::Compile)?;
                let read = crate::metrics::counted::metric(
                    app,
                    tenant,
                    source.usage.get().map(|read| read.number),
                    source.metric,
                    &query,
                    limit,
                );
                let (scry_store::PageRead { mut page, read }, usage) =
                    tokio::time::timeout(limits.timeout, read)
                        .await
                        .map_err(|_| QueryError::MetricTimedOut(limits.timeout))?
                        .map_err(QueryError::Count)?;
                source.usage.get_or_init(|| usage);
                let is_truncated = page.next.is_some() || page.rows.len() > limits.rows;
                page.rows.truncate(limits.rows);
                return Ok(metric_answer(
                    source,
                    &query,
                    MetricAnswer {
                        rows: page.rows,
                        is_truncated,
                        read,
                    },
                ));
            }
            let compiled = source.metric.compile(&query).map_err(QueryError::Compile)?;
            let mut answer = app
                .stores
                .clickhouse
                .fetch_metric_answer(
                    &compiled.query,
                    limits.rows,
                    new_occurrence_id(),
                    limits.timeout,
                )
                .await
                .map_err(|err| match err {
                    FetchMetricAnswerError::TimedOut(timeout) => {
                        QueryError::MetricTimedOut(timeout)
                    }
                    FetchMetricAnswerError::Read(source) => QueryError::Metric(source),
                })?;
            // Groups past the page are more than the monitor judges, as rows past the limit are.
            let page = compiled.page(answer.rows);
            answer.rows = page.rows;
            answer.is_truncated |= page.next.is_some();
            Ok(metric_answer(source, &query, answer))
        }
        Source::Sql { sql, parameters } => {
            let answer = app
                .stores
                .clickhouse
                .query_sql(
                    tenant,
                    sql,
                    &sql_params(parameters),
                    range,
                    new_occurrence_id(),
                    limits,
                )
                .await
                .map_err(QueryError::Sql)?;
            Ok(QueryAnswer {
                columns: answer.columns,
                column_types: answer.column_types,
                rows: answer.rows,
                is_truncated: answer.is_truncated,
                read: answer.read,
            })
        }
    }
}

/// Runs `read`, monitor `monitor_id`'s reads of ClickHouse, while no replay swaps a session's
/// rows in, waiting while a swap holds the monitor runs' lock, and returns what it read.
async fn while_unswapped<T>(
    app: &App,
    monitor_id: Uuid,
    read: impl Future<Output = Result<T, QueryError>>,
) -> Result<T, QueryError> {
    let lock = app
        .stores
        .postgres
        .lock_monitor_run()
        .await
        .map_err(QueryError::WaitForSwap)?;
    while_held(lock, monitor_id, read).await
}

/// Runs `read`, monitor `monitor_id`'s reads of ClickHouse, while it holds the monitor runs'
/// `lock`, and returns what it read once the lock is released.
async fn while_held<T>(lock: MonitorRunLock, monitor_id: Uuid, read: impl Future<Output = T>) -> T {
    let answer = read.await;
    // A failed release ends the lock session, which releases the lock too.
    if let Err(err) = lock.release().await {
        debug!(%monitor_id, error = &err as &dyn Error, "monitor runs' lock not released");
    }
    answer
}

/// `answer`'s rows of `source`'s metric `query` as a query's answer: a column per dimension the
/// query keeps, in the metric's order, then `samples` and the value the monitor reads as `value`.
fn metric_answer(
    source: &MetricSource<'_>,
    query: &MetricQuery,
    answer: MetricAnswer,
) -> QueryAnswer {
    let dimension_names: Vec<String> = source
        .metric
        .kept_dimensions(query)
        .map(|dimension| dimension.name.to_string())
        .collect();
    // The types of the values written below: a dimension as text, the samples, and a value that
    // reads as null when it isn't a finite number.
    let column_types = dimension_names
        .iter()
        .map(|_| Box::<str>::from("String"))
        .chain(["UInt64".into(), "Nullable(Float64)".into()])
        .collect();
    let columns = dimension_names
        .into_iter()
        .chain(["samples".to_owned(), "value".to_owned()])
        .collect();
    let value_index = source
        .metric
        .values
        .iter()
        .position(|value| value.name == source.value.name)
        .expect("the value is its metric's");
    let rows = answer
        .rows
        .into_iter()
        .map(|row| {
            // An unknown dimension reads as the empty string, as a group spells it.
            let dimensions = row
                .dimensions
                .iter()
                .map(|dimension| Value::String(dimension.clone().unwrap_or_default()));
            // A value that isn't a finite number reads as null.
            let value = row
                .values
                .get(value_index)
                .copied()
                .flatten()
                .and_then(serde_json::Number::from_f64)
                .map_or(Value::Null, Value::Number);
            dimensions
                .chain([Value::from(row.samples), value])
                .collect()
        })
        .collect();
    QueryAnswer {
        columns,
        column_types,
        rows,
        is_truncated: answer.is_truncated,
        read: answer.read,
    }
}

/// The parameters a monitor's SQL reads, each as the text ClickHouse reads its type from.
fn sql_params(parameters: &[SqlParameter]) -> Vec<Param> {
    parameters
        .iter()
        .map(|parameter| text(&parameter.name, parameter.value.clone()))
        .collect()
}

/// `answer`'s rows keyed by `monitor`'s groups: one row each for a threshold monitor, which
/// reads its `value` column and, for a minimum count, its `samples` column; any number of rows
/// for a match monitor.
fn keyed_rows(monitor: &Monitor, answer: &QueryAnswer) -> Result<KeyedRows, GroupRowsError> {
    if answer.is_truncated {
        return Err(GroupRowsError::TooManyRows);
    }
    let column = |name: &str| answer.columns.iter().position(|column| column == name);
    let required =
        |name: &str| column(name).ok_or_else(|| GroupRowsError::MissingColumn(name.to_owned()));
    let keys: Vec<usize> = monitor
        .group_by
        .iter()
        .map(|name| required(name))
        .collect::<Result<_, _>>()?;
    let (value_column, samples_column) = match monitor.condition {
        MonitorCondition::Threshold { min_count, .. } => {
            let samples_column = if min_count > 0 {
                Some(required("samples")?)
            } else {
                column("samples")
            };
            (Some(required("value")?), samples_column)
        }
        MonitorCondition::Match { .. } => (None, None),
    };
    let is_threshold = value_column.is_some();

    let mut groups = BTreeMap::new();
    let mut row_groups = Vec::with_capacity(answer.rows.len());
    for row in &answer.rows {
        // A row whose SQL picked another output format can be shorter than the column names.
        let cell = |i: usize| row.get(i).ok_or(GroupRowsError::ShortRow);
        let group: Group = monitor
            .group_by
            .iter()
            .zip(&keys)
            .map(|(dimension, &i)| {
                Ok(DimensionValue {
                    dimension: dimension.clone(),
                    value: cell_text(cell(i)?),
                })
            })
            .collect::<Result<_, GroupRowsError>>()?;
        let group_value = GroupValue {
            value: match value_column.map(cell).transpose()? {
                Some(value) if !value.is_null() => {
                    Some(number(value).ok_or(GroupRowsError::NotANumber("value"))?)
                }
                Some(_) | None => None,
            },
            samples: samples_column
                .map(|i| {
                    number(cell(i)?)
                        .and_then(whole_count)
                        .ok_or(GroupRowsError::NotANumber("samples"))
                })
                .transpose()?
                .unwrap_or(0),
        };
        // Each row's own group, which `groups` dedupes; a run reads at most the answer's row cap.
        row_groups.push(group.clone());
        if groups.insert(group, group_value).is_some() && is_threshold {
            return Err(GroupRowsError::SharedGroup);
        }
    }
    Ok(KeyedRows { groups, row_groups })
}

/// The alert each row of `row_groups`, in answer order, belongs to after the run, as
/// `open_alert_ids` holds each group's open alert: its own group's when `monitor` is per group,
/// else the monitor's one alert, of the group with no dimensions.
fn row_alerts(
    monitor: &Monitor,
    row_groups: &[Group],
    open_alert_ids: &BTreeMap<Group, Uuid>,
) -> Vec<Option<Uuid>> {
    if !monitor.is_per_group {
        return vec![open_alert_ids.get(&Group::new()).copied(); row_groups.len()];
    }
    row_groups
        .iter()
        .map(|group| open_alert_ids.get(group).copied())
        .collect()
}

/// A cell as a group's dimension value: a string as it is, anything else as its JSON text.
fn cell_text(cell: &Value) -> String {
    match cell {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A cell as a number, when it is one. ClickHouse may quote a 64-bit integer, so a string that
/// parses is a number too.
fn number(cell: &Value) -> Option<f64> {
    match cell {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

/// `value` as a count, when it is whole and non-negative.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "checked whole and within range first"
)]
fn whole_count(value: f64) -> Option<u64> {
    (value.fract() == 0.0 && (0.0..=u64::MAX as f64).contains(&value)).then_some(value as u64)
}

/// Whether `candidate` is further past the thresholds than `current`, read by `comparison`; a
/// value beats none.
fn is_further(comparison: Comparison, candidate: Option<f64>, current: Option<f64>) -> bool {
    match (candidate, current) {
        (Some(candidate), Some(current)) => match comparison {
            Comparison::AtMost => candidate < current,
            Comparison::AtLeast => candidate > current,
        },
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// A monitor's groups at its grain: each group's own when the monitor is per group, else one
/// group with no dimensions: for a threshold monitor, at the furthest value of the groups with
/// its minimum count of samples, or, when none has it, at one of the others, which doesn't
/// cross; for a match monitor, at any of its rows.
fn judged_values(
    monitor: &Monitor,
    groups: BTreeMap<Group, GroupValue>,
) -> BTreeMap<Group, GroupValue> {
    if monitor.is_per_group {
        return groups;
    }
    let judged = match monitor.condition {
        MonitorCondition::Threshold {
            comparison,
            min_count,
            ..
        } => furthest(groups, comparison, min_count),
        // A match monitor's rows hold no value to compare: any one of them crosses.
        MonitorCondition::Match { .. } => groups.into_values().next(),
    };
    judged
        .map(|group_value| (Group::new(), group_value))
        .into_iter()
        .collect()
}

/// The furthest value, read by `comparison`, of the `groups` with `min_count` samples, else one
/// of the others; `None` for no group.
fn furthest(
    groups: BTreeMap<Group, GroupValue>,
    comparison: Comparison,
    min_count: u64,
) -> Option<GroupValue> {
    // A group short of the minimum count can't cross, so it mustn't hide one that can; with
    // none that can, one of them still says the query returned rows.
    let (counted, short): (Vec<GroupValue>, Vec<GroupValue>) = groups
        .into_values()
        .partition(|group_value| group_value.samples >= min_count);
    counted
        .into_iter()
        .reduce(|current, candidate| {
            if is_further(comparison, candidate.value, current.value) {
                candidate
            } else {
                current
            }
        })
        .or_else(|| short.into_iter().next())
}

/// The level a group crosses on this run at `group_value`, from at least the monitor's minimum
/// count of samples: for a threshold monitor, the highest level its value crosses, or for an
/// alert already open at `open`, the highest it hasn't come back past; for a match monitor,
/// its severity.
fn crossed(monitor: &Monitor, group_value: GroupValue, open: Option<Severity>) -> Option<Severity> {
    let (comparison, thresholds, min_count) = match monitor.condition {
        MonitorCondition::Threshold {
            comparison,
            thresholds,
            min_count,
        } => (comparison, thresholds, min_count),
        MonitorCondition::Match { severity } => return Some(severity),
    };
    if group_value.samples < min_count {
        return None;
    }
    let value = group_value.value?;
    match open {
        Some(open) => thresholds.held(comparison, value, open),
        None => thresholds.entered(comparison, value),
    }
}

/// What the runs a monitor's trigger counts before this one found.
#[derive(Debug, Default)]
struct EarlierRuns {
    /// How many crossed on each group.
    crossing: BTreeMap<Group, u32>,
    /// How many returned no row.
    empty: u32,
}

impl EarlierRuns {
    /// Counts one more judged run, which returned no row when `is_empty` and crossed on the
    /// groups of `crossing`.
    fn count(&mut self, is_empty: bool, crossing: impl IntoIterator<Item = Group>) {
        self.empty += u32::from(is_empty);
        for group in crossing {
            *self.crossing.entry(group).or_insert(0) += 1;
        }
    }
}

/// What one run found of a monitor's groups.
#[derive(Debug, Default)]
struct Judgement {
    /// Every group the query returned a row for, at the monitor's grain.
    values: BTreeMap<Group, GroupValue>,
    /// The groups that cross on this run, at the level they enter at.
    entered: BTreeMap<Group, Severity>,
    /// What the trigger's earlier runs found.
    earlier: EarlierRuns,
    /// Whether an open alert with no row keeps its state: the monitor's `on_no_data` is `keep`,
    /// and it is a threshold monitor or the query returned no row at all.
    is_kept_without_data: bool,
    /// Whether the monitor's no-data alert holds: its `on_no_data` is `alert`, and the query
    /// returned no row.
    is_no_data: bool,
}

impl Judgement {
    /// What `monitor`'s run found in `groups`, with what its trigger's `earlier` runs found.
    fn of(monitor: &Monitor, groups: BTreeMap<Group, GroupValue>, earlier: EarlierRuns) -> Self {
        let values = judged_values(monitor, groups);
        let entered = values
            .iter()
            .filter_map(|(group, &group_value)| {
                crossed(monitor, group_value, None).map(|severity| (group.clone(), severity))
            })
            .collect();
        let is_empty = values.is_empty();
        Self {
            values,
            entered,
            earlier,
            is_kept_without_data: monitor.on_no_data == OnNoData::Keep
                && (matches!(monitor.condition, MonitorCondition::Threshold { .. }) || is_empty),
            is_no_data: monitor.on_no_data == OnNoData::Alert && is_empty,
        }
    }

    /// How many of the runs the monitor's trigger counts `group` crossed on, this one included.
    fn crossing_runs(&self, group: &Group) -> u32 {
        self.earlier.crossing.get(group).copied().unwrap_or(0)
            + u32::from(self.entered.contains_key(group))
    }

    /// How many of the runs the monitor's trigger counts returned no row, this one included.
    fn empty_runs(&self) -> u32 {
        self.earlier.empty + u32::from(self.is_no_data)
    }

    /// The groups that crossed on this run, as the run log keeps them.
    fn crossing(&self) -> Vec<CrossingGroup> {
        self.entered
            .iter()
            .map(|(group, &severity)| CrossingGroup {
                group: group.clone(),
                severity,
                value: self
                    .values
                    .get(group)
                    .and_then(|group_value| group_value.value),
            })
            .collect()
    }
}

/// What one run does to one of a monitor's alerts.
#[derive(Debug, PartialEq)]
enum Transition {
    /// An open alert still crosses: it takes the run's value and level, and fires on this run
    /// when `is_firing_now`.
    Hold {
        alert: StoredAlert,
        value: Option<f64>,
        severity: Severity,
        is_firing_now: bool,
    },
    /// A firing alert ends.
    Resolve(StoredAlert),
    /// A pending alert that crossed on none of the counted runs goes, never having fired.
    Drop(StoredAlert),
    /// An alert stays as it is: a pending one whose earlier runs still count, or one whose
    /// rows stopped under `on_no_data` `keep`.
    Keep(StoredAlert),
    /// A group starts crossing, or the query returns no row under `on_no_data` `alert`: an
    /// alert opens, firing at once when `is_firing_now`.
    Open {
        target: AlertTarget,
        value: Option<f64>,
        severity: Severity,
        is_firing_now: bool,
    },
}

/// The transitions `judgement` makes of `monitor`'s `open` alerts: a pure function of one run,
/// so a backtest can replay a monitor's runs without writing.
///
/// An alert fires once its group has crossed on the monitor's `trigger_after_runs` of its
/// last `trigger_from_runs` runs. A firing alert holds while its value hasn't come back past
/// the `resolve_at` of a level it crossed, rising and falling between warning and critical as
/// one alert; a pending one holds while it crosses. One that no longer holds resolves, or, when
/// pending, goes once none of the counted runs crossed; under `on_no_data` `keep` one whose
/// rows stopped stays as it is. An alert of a group the monitor no longer fires per ends.
fn transitions(
    monitor: &Monitor,
    judgement: &Judgement,
    open: Vec<StoredAlert>,
) -> Vec<Transition> {
    let needed = monitor.trigger_after_runs;
    // A no-data alert is as urgent as the monitor's top level.
    let no_data_severity = match monitor.condition {
        MonitorCondition::Threshold { thresholds, .. } => thresholds.top(),
        MonitorCondition::Match { severity } => severity,
    };
    let mut transitions = Vec::new();
    let mut open_groups = BTreeSet::new();
    let mut has_no_data_alert = false;
    for alert in open {
        let is_fired = alert.fired_at.is_some();
        // A person changed the monitor's groups, or whether it is per group, so the alert's
        // group never returns a row, whatever `on_no_data` says.
        let is_off_grain = matches!(
            &alert.target,
            AlertTarget::Group { group } if !is_at_grain(monitor, group)
        );
        if is_off_grain {
            transitions.push(if is_fired {
                Transition::Resolve(alert)
            } else {
                Transition::Drop(alert)
            });
            continue;
        }
        let (held, runs, row) = match &alert.target {
            AlertTarget::NoData => {
                has_no_data_alert = true;
                let held = judgement.is_no_data.then_some(no_data_severity);
                (held, judgement.empty_runs(), None)
            }
            AlertTarget::Group { group } => {
                open_groups.insert(group.clone());
                let row = judgement.values.get(group).copied();
                let held = match row {
                    Some(group_value) if is_fired => {
                        crossed(monitor, group_value, Some(alert.severity))
                    }
                    Some(_) => judgement.entered.get(group).copied(),
                    None => None,
                };
                (held, judgement.crossing_runs(group), row)
            }
        };
        // A no-data alert holds the run's lack of rows, so it never counts as without data.
        let has_row = alert.target == AlertTarget::NoData || row.is_some();
        transitions.push(match held {
            Some(severity) => Transition::Hold {
                value: row.and_then(|group_value| group_value.value),
                severity,
                is_firing_now: !is_fired && runs >= needed,
                alert,
            },
            None if !has_row && judgement.is_kept_without_data => Transition::Keep(alert),
            None if is_fired => Transition::Resolve(alert),
            None if runs == 0 => Transition::Drop(alert),
            None => Transition::Keep(alert),
        });
    }

    for (group, &severity) in &judgement.entered {
        if !open_groups.contains(group) {
            transitions.push(Transition::Open {
                target: AlertTarget::Group {
                    group: group.clone(),
                },
                value: judgement
                    .values
                    .get(group)
                    .and_then(|group_value| group_value.value),
                severity,
                is_firing_now: judgement.crossing_runs(group) >= needed,
            });
        }
    }
    if judgement.is_no_data && !has_no_data_alert {
        transitions.push(Transition::Open {
            target: AlertTarget::NoData,
            value: None,
            severity: no_data_severity,
            is_firing_now: judgement.empty_runs() >= needed,
        });
    }
    transitions
}

/// Whether `group` names the dimensions `monitor` fires per, in order: its `group_by` when it is
/// per group, else none.
fn is_at_grain(monitor: &Monitor, group: &Group) -> bool {
    let dimensions: &[String] = if monitor.is_per_group {
        &monitor.group_by
    } else {
        &[]
    };
    group
        .iter()
        .map(|dimension_value| &dimension_value.dimension)
        .eq(dimensions)
}

/// What one run of a monitor found, as `core_monitor_run` keeps it.
struct Ran {
    /// When the run was due, as its claim names it.
    scheduled_at: DateTime<Utc>,
    status: RunStatus,
    groups_returned: usize,
    crossing: Vec<CrossingGroup>,
    /// The monitor's firing alerts after the run.
    alert_ids: Vec<Uuid>,
    /// What ClickHouse reported reading for the run's query; `None` when it reported nothing.
    read: Option<ReadStats>,
}

impl Ran {
    /// A run whose answer went unjudged, due at `scheduled_at`: it keeps every alert of `open`,
    /// and records the firing ones.
    fn unjudged(
        scheduled_at: DateTime<Utc>,
        status: RunStatus,
        open: &[StoredAlert],
        read: Option<ReadStats>,
    ) -> Self {
        Self {
            scheduled_at,
            status,
            groups_returned: 0,
            crossing: Vec::new(),
            alert_ids: firing_alert_ids(open),
            read,
        }
    }
}

/// The ids of the firing alerts of `open`, as a run records them.
fn firing_alert_ids(open: &[StoredAlert]) -> Vec<Uuid> {
    open.iter()
        .filter(|alert| alert.fired_at.is_some())
        .map(|alert| alert.alert_id)
        .collect()
}

/// What a run reads of ClickHouse: its query's answer, and the earlier runs its trigger counts.
struct Readings {
    answer: QueryAnswer,
    earlier: EarlierRuns,
}

/// What a monitor's writes left: its firing alerts, the open alert of each group, and whether
/// any write failed.
struct Written {
    firing_alert_ids: Vec<Uuid>,
    /// Each group's alert open after the run, pending or firing, or kept as stored when its
    /// write failed; a group whose alert didn't open, or that another runner ended or fired
    /// first, has none.
    open_alert_ids: BTreeMap<Group, Uuid>,
    has_failed_write: bool,
}

/// What a hold of one open alert wrote.
struct Held {
    /// The alert's id while it fires after the run.
    firing: Option<Uuid>,
    /// Whether it is known to be open after the run: true as stored when a write failed, false
    /// when another runner ended it, or fired or ended it before this run could.
    is_known_open: bool,
    /// Whether one of its writes failed.
    has_failed_write: bool,
}

/// One monitor's turn in one pass: where it writes the monitor's changes and sends them.
struct MonitorPass<'a> {
    app: &'a App,
    live: &'a broadcast::Sender<LiveEvent>,
    tenant: TenantId,
    monitor: &'a Monitor,
    /// When the definition in `monitor` was written.
    updated_at: DateTime<Utc>,
    /// What the monitor's query counts; `None` for SQL, and while it is disabled, snoozed or
    /// waits.
    unit: Option<MetricUnit>,
    now: DateTime<Utc>,
}

#[derive(Clone, Copy)]
enum EndReason {
    Inactive,
    Reading,
}
impl MonitorPass<'_> {
    /// The range the monitor reads now.
    fn range(&self) -> TimeRange {
        run_range(
            self.monitor.range_seconds,
            self.monitor.delay_seconds,
            self.now,
        )
        .expect("a saved monitor's range is at least a second")
    }

    /// Runs the monitor on `source` for the run due at `due_at`, once it claims that run: a
    /// group that crosses with no open alert becomes pending, and fires once it has crossed on
    /// the monitor's `trigger_after_runs` of its last `trigger_from_runs` runs; an open one that
    /// still crosses keeps its new value. A firing alert that no longer crosses resolves, and a
    /// pending one that crossed on none of those runs is dropped, unless it has no row and
    /// `on_no_data` keeps it. A query that fails, or whose rows the monitor's groups can't key,
    /// leaves every alert as it is, and a write that fails is retried on the next run. The run
    /// is recorded in `core_monitor_run`, after a certified match monitor's run keeps its rows.
    async fn run(&self, source: &Source<'_>, due_at: DateTime<Utc>, open: Vec<StoredAlert>) {
        // Before the first snapshot, absence would resolve every open alert for a full period.
        if self.monitor.requires_state.is_some() && self.app.state_table(self.tenant).number == 0 {
            return;
        }
        let range = self.range();
        // A first load or a deletion can leave a counted monitor without a table. Keep
        // its run due for the next pass instead of skipping a whole alerting period.
        let counted = matches!(source, Source::Metric(metric)
            if matches!(metric.metric.source, scry_query::MetricSource::Counted(_)));
        if !counted && !self.claim(due_at).await {
            return;
        }
        // Taken before the query begins, so a purge that ends after it withholds the rows.
        let capture = match Certificate::of(self.monitor) {
            Some(certificate) => self
                .take_capture_generation()
                .await
                .map(|generation| (certificate, generation)),
            None => None,
        };
        let result = self.read(source, range).await;
        if counted {
            if matches!(&result, Err(QueryError::Count(problem))
                if problem.is(ProblemKind::Busy) || problem.is(ProblemKind::TableGone))
            {
                return;
            }
            if !self.claim(due_at).await {
                return;
            }
        }
        let Readings {
            mut answer,
            earlier,
        } = match result {
            Ok(readings) => readings,
            Err(err) => {
                debug!(monitor_id = %self.monitor.id, error = &err as &dyn Error, "monitor's query failed");
                let status = RunStatus::QueryFailed {
                    error: err.message(),
                };
                self.record(range, Ran::unjudged(due_at, status, &open, None))
                    .await;
                return;
            }
        };
        // Filter before grouping so the run log, alert transitions and kept matches agree.
        // Backtests cannot reconstruct a process's live state at an earlier time.
        if let Some(required) = self.monitor.requires_state
            && let Some(column) = answer.columns.iter().position(|name| name == "session_id")
        {
            let table = self.app.state_table(self.tenant);
            answer.rows.retain(|row| {
                row.get(column)
                    .and_then(Value::as_str)
                    .and_then(|id| id.parse::<scry_schema::SessionId>().ok())
                    .and_then(|id| table.sessions.get(&id))
                    .is_some_and(|session| match required {
                        super::RequiredState::Working => {
                            matches!(session.state, scry_schema::SessionState::Working { .. })
                        }
                    })
            });
        }
        let KeyedRows { groups, row_groups } = match keyed_rows(self.monitor, &answer) {
            Ok(keyed) => keyed,
            // Judging rows the groups can't key would resolve alerts on groups no row was read
            // for, so the answer is as unread as a failed query's.
            Err(err) => {
                let status = RunStatus::RowsUnfit {
                    error: err.to_string(),
                };
                self.record(range, Ran::unjudged(due_at, status, &open, answer.read))
                    .await;
                return;
            }
        };
        let groups_returned = groups.len();
        let judgement = Judgement::of(self.monitor, groups, earlier);
        let written = self
            .write(
                transitions(self.monitor, &judgement, open),
                EndReason::Reading,
            )
            .await;
        // Before the run log records the run, so a run it lists has finished its capture; a run
        // that returned no row keeps none.
        if let Some((certificate, generation)) = capture
            && !answer.rows.is_empty()
        {
            let alerts = row_alerts(self.monitor, &row_groups, &written.open_alert_ids);
            self.keep_matches(certificate, due_at, generation, &answer, &alerts)
                .await;
        }
        let run = Ran {
            scheduled_at: due_at,
            status: if written.has_failed_write {
                RunStatus::WriteFailed
            } else {
                RunStatus::Ok
            },
            groups_returned,
            crossing: judgement.crossing(),
            alert_ids: written.firing_alert_ids,
            read: answer.read,
        };
        self.record(range, run).await;
    }

    /// Takes the fence generation a capture compares with each purge's end's; `None` when it
    /// can't be taken, which is logged, and the run keeps no rows.
    async fn take_capture_generation(&self) -> Option<FenceGeneration> {
        match self.app.stores.postgres.take_fence_generation().await {
            Ok(generation) => Some(generation),
            Err(err) => {
                debug!(monitor_id = %self.monitor.id, error = &err as &dyn Error, "match rows not captured");
                None
            }
        }
    }

    /// Keeps the rows of `answer`, the certified run due at `due_at` that took `generation` before
    /// its query, each with its alert in `row_alerts`, unless a purge withholds them. A write
    /// that fails, or an answer that doesn't fit the certificate, is logged, and the run keeps no
    /// rows.
    async fn keep_matches(
        &self,
        certificate: &'static Certificate,
        due_at: DateTime<Utc>,
        generation: FenceGeneration,
        answer: &QueryAnswer,
        row_alerts: &[Option<Uuid>],
    ) {
        let run = match certificate.match_run(
            self.tenant,
            due_at,
            self.now,
            generation,
            answer,
            row_alerts,
        ) {
            Ok(run) => run,
            Err(err) => {
                debug!(monitor_id = %self.monitor.id, error = &err as &dyn Error, "match rows not captured");
                return;
            }
        };
        if let Err(err) = self.app.stores.postgres.keep_match_run(&run).await {
            debug!(monitor_id = %self.monitor.id, error = &err as &dyn Error, "match rows not kept");
        }
    }

    /// `source`'s answer over `range` and the earlier runs, read while no replay swaps a
    /// session's rows in.
    async fn read(&self, source: &Source<'_>, range: TimeRange) -> Result<Readings, QueryError> {
        while_unswapped(self.app, self.monitor.id, async {
            let answer = query_answer(self.app, source, self.tenant, range, RUN_LIMITS).await?;
            let earlier = self.earlier_runs().await;
            if let Some(usage) = source.usage() {
                usage.check(self.app).await.map_err(QueryError::Count)?;
            }
            Ok(Readings { answer, earlier })
        })
        .await
    }

    /// Claims the run due at `due_at` by moving the monitor's next run on from it; whether
    /// this runner claimed it. Another runner that claimed it first, an edit since the pass
    /// read the monitor, or a claim that failed, which is logged, leaves it to them or the next
    /// pass.
    async fn claim(&self, due_at: DateTime<Utc>) -> bool {
        let every = TimeDelta::seconds(i64::from(self.monitor.every_seconds));
        // A run on time keeps the schedule's phase, so a tick's lateness doesn't add up.
        let aligned = due_at + every;
        let next_at = if due_at <= self.now && aligned > self.now {
            aligned
        } else {
            self.now + every
        };
        let claim = claim_statement(
            self.tenant,
            self.monitor.id,
            self.updated_at,
            due_at,
            next_at,
        );
        self.execute(&claim).await == Some(1)
    }

    /// What the runs before this one that the monitor's trigger counts found. A run whose query
    /// failed or whose rows the monitor's groups couldn't key isn't counted; when the runs can't
    /// be read, none is, which is logged.
    async fn earlier_runs(&self) -> EarlierRuns {
        let mut earlier = EarlierRuns::default();
        let limit = self.monitor.trigger_from_runs - 1;
        if limit == 0 {
            return earlier;
        }
        let clickhouse = &self.app.stores.clickhouse;
        if let Err(err) = clickhouse.check_reader_tenant(self.tenant).await {
            debug!(monitor_id = %self.monitor.id, error = &err as &dyn Error, "earlier monitor runs not read");
            return earlier;
        }
        let query = earlier_runs_query(self.monitor.id, limit);
        let runs: Vec<EarlierRun> = match clickhouse.fetch(&query).await {
            Ok(runs) => runs,
            Err(err) => {
                debug!(monitor_id = %self.monitor.id, error = &err as &dyn Error, "earlier monitor runs not read");
                return earlier;
            }
        };
        for run in runs {
            let crossing = match CrossingGroup::parse_list(&run.crossing) {
                Ok(crossing) => crossing,
                Err(err) => {
                    debug!(monitor_id = %self.monitor.id, error = &err as &dyn Error, "earlier monitor run's crossing groups not read");
                    continue;
                }
            };
            earlier.count(
                run.groups_returned == 0,
                crossing.into_iter().map(|crossing| crossing.group),
            );
        }
        earlier
    }

    /// Writes `transitions`. An alert opens only when none of its group is open, fires only
    /// from pending, and a resolution changes only an open alert, so a live event goes out only
    /// for a transition this pass wrote; a firing alert whose level rose or fell sends its new
    /// state. A write that fails is logged and the monitor's other alerts go on.
    async fn write(&self, transitions: Vec<Transition>, reason: EndReason) -> Written {
        let mut written = Written {
            firing_alert_ids: Vec::new(),
            open_alert_ids: BTreeMap::new(),
            has_failed_write: false,
        };
        let transitions_empty = transitions.is_empty();
        for transition in transitions {
            match transition {
                Transition::Hold {
                    alert,
                    value,
                    severity,
                    is_firing_now,
                } => {
                    let open = match &alert.target {
                        AlertTarget::Group { group } => Some((group.clone(), alert.alert_id)),
                        AlertTarget::NoData => None,
                    };
                    let held = self.hold(alert, value, severity, is_firing_now).await;
                    if held.is_known_open {
                        written.open_alert_ids.extend(open);
                    }
                    written.firing_alert_ids.extend(held.firing);
                    written.has_failed_write |= held.has_failed_write;
                }
                Transition::Resolve(alert) => {
                    let id = alert.alert_id;
                    if self.resolve(alert, reason).await.is_none() {
                        written.firing_alert_ids.push(id);
                        written.has_failed_write = true;
                    }
                }
                Transition::Drop(alert) => {
                    let dropped = self.execute(&drop_pending_statement(alert.alert_id)).await;
                    written.has_failed_write |= dropped.is_none();
                }
                Transition::Keep(alert) => {
                    if alert.fired_at.is_some() {
                        written.firing_alert_ids.push(alert.alert_id);
                    }
                    if let AlertTarget::Group { group } = alert.target {
                        written.open_alert_ids.insert(group, alert.alert_id);
                    }
                }
                Transition::Open {
                    target,
                    value,
                    severity,
                    is_firing_now,
                } => {
                    let alert_id = new_occurrence_id();
                    let opened = Opened {
                        alert_id,
                        target: &target,
                        severity,
                        is_fired: is_firing_now,
                        value,
                    };
                    let insert = open_statement(self.tenant, self.monitor.id, self.now, &opened);
                    let inserted = if is_firing_now {
                        let firing = AlertState::Firing {
                            alert: self.opened(alert_id, target.clone(), severity),
                            fired_at: self.now,
                            value,
                        };
                        self.announce(insert, firing).await
                    } else {
                        self.execute(&insert).await
                    };
                    match inserted {
                        Some(1) => {
                            if let AlertTarget::Group { group } = target {
                                written.open_alert_ids.insert(group, alert_id);
                            }
                            if is_firing_now {
                                written.firing_alert_ids.push(alert_id);
                            }
                        }
                        Some(_) => {}
                        None => written.has_failed_write = true,
                    }
                }
            }
        }
        // Groups are committed independently. Release them together once this run is complete.
        if matches!(reason, EndReason::Reading) && !transitions_empty {
            self.execute(&notifications::finish_run(self.monitor.id, self.now))
                .await;
        }
        written
    }

    async fn resolve(&self, alert: StoredAlert, reason: EndReason) -> Option<u64> {
        let resolution = resolution_statement(alert.alert_id, self.now);
        let resolved = AlertState::Resolved {
            alert: self.opened(alert.alert_id, alert.target, alert.severity),
            fired_at: alert.fired_at.expect("only a fired alert resolves"),
            resolved_at: self.now,
            value: alert.value,
        };
        if matches!(reason, EndReason::Reading) {
            return self.announce(resolution, resolved).await;
        }
        // Disabling or snoozing changes the inbox without indicating a recovery.
        let changed = self.execute(&resolution).await?;
        if changed == 1 {
            self.send(resolved);
        }
        Some(changed)
    }

    /// Writes an open alert's new value and level, then fires it when `is_firing_now`, and sends
    /// its state when it fires or a firing alert's level changes. A write that fails or finds the
    /// alert ended leaves it as stored and sends nothing.
    async fn hold(
        &self,
        alert: StoredAlert,
        value: Option<f64>,
        severity: Severity,
        is_firing_now: bool,
    ) -> Held {
        let update = hold_statement(alert.alert_id, value, severity);
        let firing = |fired_at| AlertState::Firing {
            alert: self.opened(alert.alert_id, alert.target.clone(), severity),
            fired_at,
            value,
        };
        let changed = if let Some(fired_at) = alert.fired_at
            && severity > alert.severity
        {
            self.announce(update, firing(fired_at)).await
        } else {
            self.execute(&update).await
        };
        match (changed, alert.fired_at) {
            (None, fired_at) => {
                return Held {
                    firing: fired_at.map(|_| alert.alert_id),
                    is_known_open: true,
                    has_failed_write: true,
                };
            }
            // Another runner ended it after this pass read it.
            (Some(0), _) => {
                return Held {
                    firing: None,
                    is_known_open: false,
                    has_failed_write: false,
                };
            }
            (Some(_), Some(fired_at)) if alert.severity > severity => self.send(firing(fired_at)),
            (Some(_), Some(_)) => {
                return Held {
                    firing: Some(alert.alert_id),
                    is_known_open: true,
                    has_failed_write: false,
                };
            }
            (Some(_), None) if is_firing_now => {
                let fire = fire_statement(alert.alert_id, self.now);
                match self.announce(fire, firing(self.now)).await {
                    Some(1) => {}
                    // A failed write leaves it pending, as stored; firing none, another runner
                    // fired or ended it first, so whether it is open is unknown.
                    fired => {
                        return Held {
                            firing: None,
                            is_known_open: fired.is_none(),
                            has_failed_write: fired.is_none(),
                        };
                    }
                }
            }
            (Some(_), None) => {
                return Held {
                    firing: None,
                    is_known_open: true,
                    has_failed_write: false,
                };
            }
        }
        Held {
            firing: Some(alert.alert_id),
            is_known_open: true,
            has_failed_write: false,
        }
    }

    /// What the monitor's alert `alert_id` holds in every state.
    const fn opened(&self, alert_id: Uuid, target: AlertTarget, severity: Severity) -> OpenedAlert {
        OpenedAlert {
            alert_id,
            target,
            severity,
            unit: self.unit,
        }
    }

    /// Records `run`, over `range`, in `core_monitor_run`; a failed insert is logged.
    async fn record(&self, range: TimeRange, run: Ran) {
        let row = MonitorRunRow {
            tenant_id: self.tenant,
            run_id: new_occurrence_id(),
            monitor_id: self.monitor.id,
            scheduled_at: run.scheduled_at,
            ran_at: self.now,
            range_start: range.start(),
            range_end: range.end(),
            status: run.status.kind().as_str().to_owned(),
            groups_returned: u32::try_from(run.groups_returned).unwrap_or(u32::MAX),
            crossing: json_text(&run.crossing),
            alert_ids: run.alert_ids,
            read: run.read,
            error: run.status.into_error(),
        };
        if let Err(err) = self.app.stores.clickhouse.insert_monitor_run(&row).await {
            debug!(monitor_id = %self.monitor.id, error = &err as &dyn Error, "monitor run not recorded");
        }
    }

    /// Writes `change`, which fires or resolves an alert into `state`, and the message about it to
    /// the address a person set in one transaction, then sends `state` once it changed the alert;
    /// answers as [`Self::execute`] does.
    async fn announce(&self, change: Statement, state: AlertState) -> Option<u64> {
        let alert = Alert::of(self.monitor, state);
        let message = notifications::alert_statement(self.tenant, self.monitor, &alert, self.now)
            .expect("the alert fires or resolves");
        let written = self
            .app
            .stores
            .postgres
            .execute_all(self.tenant, &[change, message])
            .await;
        let [changed, _] = self.logged(written)?;
        if changed == 1 {
            self.send_alert(alert);
        }
        Some(changed)
    }

    /// How many rows `statement` changed; `None` when it failed, which is logged.
    async fn execute(&self, statement: &Statement) -> Option<u64> {
        self.logged(
            self.app
                .stores
                .postgres
                .execute(self.tenant, statement)
                .await,
        )
    }

    /// What a write of an alert gave; `None` when it failed, which is logged.
    fn logged<T>(&self, written: Result<T, PostgresQueryError>) -> Option<T> {
        written
            .inspect_err(|err| {
                debug!(monitor_id = %self.monitor.id, error = err as &dyn Error, "alert not written");
            })
            .ok()
    }

    fn send(&self, state: AlertState) {
        self.send_alert(Alert::of(self.monitor, state));
    }

    fn send_alert(&self, alert: Alert) {
        // No subscriber is fine: the event is only for live views.
        let _ = self.live.send(LiveEvent::Alert {
            tenant_id: self.tenant,
            alert,
        });
    }
}

/// When a monitor's next run is due.
#[derive(Debug, Deserialize)]
pub(super) struct Schedule {
    pub(super) monitor_id: Uuid,
    pub(super) next_at: DateTime<Utc>,
}

/// An earlier run, as a monitor's trigger counts it.
#[derive(Debug, Deserialize)]
struct EarlierRun {
    /// The crossing groups as the API's JSON.
    crossing: String,
    groups_returned: u32,
}

/// The open and pending alerts of the transaction's tenant.
fn open_alerts_query() -> CompiledQuery<StoredAlert> {
    CompiledQuery::new(
        format!("SELECT {ALERT_COLUMNS} FROM alerts WHERE resolved_at IS NULL ORDER BY alert_id"),
        vec![],
    )
}

/// The run log's horizon at `now`: a monitor match run that ran before it has expired.
pub(super) fn kept_horizon(now: DateTime<Utc>) -> DateTime<Utc> {
    now - TimeDelta::seconds(i64::try_from(RUNS_KEPT_SECONDS).expect("7 days fit"))
}

/// The delete of the transaction's tenant's match runs, and so their rows, that ran before the
/// run log's horizon at `now`.
fn expired_match_runs_statement(now: DateTime<Utc>) -> Statement {
    Statement::new(
        "DELETE FROM monitor_match_runs WHERE ran_at < $1",
        vec![param("before", ParamValue::Instant(kept_horizon(now)))],
    )
}

/// The transaction's tenant's monitors' schedules.
fn schedules_query() -> CompiledQuery<Schedule> {
    CompiledQuery::new("SELECT monitor_id, next_at FROM monitor_schedules", vec![])
}

/// Monitor `monitor_id`'s `limit` latest runs that judged their groups.
fn earlier_runs_query(monitor_id: Uuid, limit: u32) -> CompiledQuery<EarlierRun> {
    CompiledQuery::new(
        format!(
            "SELECT crossing, groups_returned FROM core_monitor_run \
             WHERE {TENANT_SQL} AND monitor_id = {{monitor_id:UUID}} \
             AND status NOT IN ({{failed:String}}, {{unfit:String}}) \
             ORDER BY scheduled_at DESC LIMIT {{limit:UInt32}}"
        ),
        vec![
            text("monitor_id", monitor_id.to_string()),
            text("failed", RunStatusKind::QueryFailed.as_str().to_owned()),
            text("unfit", RunStatusKind::RowsUnfit.as_str().to_owned()),
            param("limit", ParamValue::UInt32(limit)),
        ],
    )
}

/// The claim of the run due at `due_at` of monitor `monitor_id` as written at `updated_at`,
/// moving its next run to `next_at`; it writes nothing when another runner moved it first, or
/// when the monitor changed since the pass read it, so a pass never claims a run of a replaced
/// definition. An edit after the claim takes effect on the next pass.
pub(super) fn claim_statement(
    tenant: TenantId,
    monitor_id: Uuid,
    updated_at: DateTime<Utc>,
    due_at: DateTime<Utc>,
    next_at: DateTime<Utc>,
) -> Statement {
    // The share lock makes an edit that commits during the claim either wait for it or be seen
    // by it.
    Statement::new(
        "INSERT INTO monitor_schedules (tenant_id, monitor_id, next_at) \
         SELECT tenant_id, monitor_id, $3 FROM monitors \
         WHERE tenant_id = $1 AND monitor_id = $2::uuid AND updated_at = $5 FOR SHARE \
         ON CONFLICT (tenant_id, monitor_id) \
         DO UPDATE SET next_at = EXCLUDED.next_at WHERE monitor_schedules.next_at = $4",
        vec![
            param("tenant_id", ParamValue::Tenant(tenant)),
            text("monitor_id", monitor_id.to_string()),
            param("next_at", ParamValue::Instant(next_at)),
            param("due_at", ParamValue::Instant(due_at)),
            param("updated_at", ParamValue::Instant(updated_at)),
        ],
    )
}

/// An alert a run opens.
struct Opened<'a> {
    alert_id: Uuid,
    target: &'a AlertTarget,
    severity: Severity,
    /// Whether it fires as it opens, at its pending time.
    is_fired: bool,
    value: Option<f64>,
}

/// The insert of `opened`, monitor `monitor_id`'s, as pending since `now`; it writes nothing
/// while its group has an open alert.
fn open_statement(
    tenant: TenantId,
    monitor_id: Uuid,
    now: DateTime<Utc>,
    opened: &Opened<'_>,
) -> Statement {
    // The table keeps a no-data alert as one with no group.
    let (group, is_no_data) = match opened.target {
        AlertTarget::Group { group } => (group.as_slice(), false),
        AlertTarget::NoData => (&[][..], true),
    };
    Statement::new(
        "INSERT INTO alerts (tenant_id, alert_id, monitor_id, group_values, is_no_data, \
         severity, pending_since, fired_at, value) \
         VALUES ($1, $2::uuid, $3::uuid, $4::jsonb, $5, $6, $7, CASE WHEN $8 THEN $7 END, \
         NULLIF($9, '')::double precision) ON CONFLICT DO NOTHING",
        vec![
            param("tenant_id", ParamValue::Tenant(tenant)),
            text("alert_id", opened.alert_id.to_string()),
            text("monitor_id", monitor_id.to_string()),
            text("group_values", json_text(group)),
            param("is_no_data", ParamValue::Bool(is_no_data)),
            text("severity", opened.severity.as_str().to_owned()),
            param("pending_since", ParamValue::Instant(now)),
            param("is_fired", ParamValue::Bool(opened.is_fired)),
            text("value", optional_float_text(opened.value)),
        ],
    )
}

/// The update that fires a pending alert at `now`.
fn fire_statement(alert_id: Uuid, now: DateTime<Utc>) -> Statement {
    Statement::new(
        "UPDATE alerts SET fired_at = $2 \
         WHERE alert_id = $1::uuid AND fired_at IS NULL AND resolved_at IS NULL",
        vec![
            text("alert_id", alert_id.to_string()),
            param("fired_at", ParamValue::Instant(now)),
        ],
    )
}

/// The delete of a pending alert that stopped crossing before it fired.
fn drop_pending_statement(alert_id: Uuid) -> Statement {
    Statement::new(
        "DELETE FROM alerts WHERE alert_id = $1::uuid AND fired_at IS NULL",
        vec![text("alert_id", alert_id.to_string())],
    )
}

/// The update of an open alert's value and level to the latest run's.
fn hold_statement(alert_id: Uuid, value: Option<f64>, severity: Severity) -> Statement {
    Statement::new(
        "UPDATE alerts SET value = NULLIF($2, '')::double precision, severity = $3 \
         WHERE alert_id = $1::uuid AND resolved_at IS NULL",
        vec![
            text("alert_id", alert_id.to_string()),
            text("value", optional_float_text(value)),
            text("severity", severity.as_str().to_owned()),
        ],
    )
}

/// The resolution of a firing alert at `now`, keeping its last value.
fn resolution_statement(alert_id: Uuid, now: DateTime<Utc>) -> Statement {
    Statement::new(
        "UPDATE alerts SET resolved_at = $2 \
         WHERE alert_id = $1::uuid AND fired_at IS NOT NULL AND resolved_at IS NULL",
        vec![
            text("alert_id", alert_id.to_string()),
            param("resolved_at", ParamValue::Instant(now)),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use scry_query::{MetricRow, Registry};
    use scry_store::server::mcp::DecodeAnswerError;
    use scry_store::{DatabaseName, Target};

    use crate::monitors::tests::{at_least, critical, harness, metric, monitor};
    use crate::monitors::{Level, NewMonitor, Thresholds, source};

    #[test]
    fn matches_expire_seven_days_after_the_run() {
        let now: DateTime<Utc> = "2026-01-05T12:34:56Z".parse().expect("a valid time");
        assert_eq!(
            kept_horizon(now),
            "2025-12-29T12:34:56Z"
                .parse::<DateTime<Utc>>()
                .expect("a valid time")
        );
    }

    #[test]
    fn a_refusal_coded_readonly_is_the_setting_refused_problem_whatever_its_text() {
        let problem_type = |code, message: &str| {
            let problem = QueryError::Sql(QuerySqlError::Refused {
                database: DatabaseName::for_target(&Target::Install),
                code,
                message: message.to_owned(),
            })
            .problem();
            serde_json::to_value(problem).expect("serializes")["type"].clone()
        };
        let readonly = "Code: 164. DB::Exception: Cannot modify 'max_threads' setting in \
                        readonly mode. (READONLY)";
        assert_eq!(
            problem_type(Some(ErrorCode::READONLY), readonly),
            "/problems/setting-refused"
        );
        // A message that quotes the code's name under another code is the SQL's own error.
        assert_eq!(
            problem_type(Some(ErrorCode(62)), "Syntax error near '(READONLY)'"),
            "/problems/validation"
        );
    }

    #[test]
    fn sql_answered_in_another_format_is_told_the_format_scry_reads() {
        let err = QueryError::Sql(QuerySqlError::Decode {
            database: DatabaseName::for_target(&Target::Install),
            source: DecodeAnswerError::NoColumnNames,
        });
        assert!(err.message().contains("JSONCompactEachRowWithProgress"));
    }

    fn answer(columns: &[&str], rows: Vec<Vec<Value>>) -> QueryAnswer {
        QueryAnswer {
            columns: columns.iter().map(|&column| column.to_owned()).collect(),
            column_types: columns.iter().map(|_| Box::<str>::from("String")).collect(),
            rows,
            is_truncated: false,
            read: None,
        }
    }

    fn created(new: NewMonitor) -> Monitor {
        Monitor::created(Uuid::nil(), new)
    }

    fn by_harness(min_count: u64) -> Monitor {
        let mut new = monitor("test.errors", &["harness"]);
        new.condition = at_least(critical(5.0), min_count);
        created(new)
    }

    fn group_value(value: f64, samples: u64) -> GroupValue {
        GroupValue {
            value: Some(value),
            samples,
        }
    }

    #[test]
    fn each_threshold_group_is_its_one_row_and_two_rows_in_one_group_are_refused() {
        let columns = ["harness", "class", "samples", "value"];
        let rows = vec![
            vec!["codex".into(), "".into(), 3.into(), 6.0.into()],
            vec!["claude-code".into(), "".into(), "1".into(), 2.0.into()],
        ];
        assert_eq!(
            keyed_rows(&by_harness(0), &answer(&columns, rows))
                .expect("one row per group")
                .groups,
            BTreeMap::from([
                (harness("claude-code"), group_value(2.0, 1)),
                (harness("codex"), group_value(6.0, 3)),
            ])
        );

        // Two classes of one harness have no one value per harness.
        let rows = vec![
            vec!["codex".into(), "rate_limit".into(), 3.into(), 6.0.into()],
            vec!["codex".into(), "timeout".into(), 1.into(), 2.0.into()],
        ];
        assert!(matches!(
            keyed_rows(&by_harness(0), &answer(&columns, rows)),
            Err(GroupRowsError::SharedGroup)
        ));
    }

    #[test]
    fn a_metric_monitor_reads_its_metric_at_its_group_by_grain_with_each_groups_samples() {
        // `test.errors` has a harness and a class; the monitor keeps the harness alone.
        let registry =
            Registry::new([metric("test.errors", &["harness", "class"])]).expect("unique ids");
        let monitor = by_harness(3);
        let Ok(Source::Metric(source)) = source(&monitor.query, &monitor.group_by, &registry)
        else {
            panic!("the monitor reads its metric");
        };
        let start = DateTime::from_timestamp(1_800_000_000, 0).expect("a valid instant");
        let range = TimeRange::new(start, start + TimeDelta::minutes(10)).expect("a range");
        let query = source.query(range);
        let compiled = source.metric.compile(&query).expect("compiles");
        assert!(
            compiled
                .query
                .sql()
                .contains("tuple(`harness`) AS `metric.dimensions`"),
            "{}",
            compiled.query.sql()
        );

        // One row per harness, each with the samples its value comes from.
        let row = |harness: &str, samples, value| MetricRow {
            start,
            dimensions: Box::new([Some(harness.to_owned())]),
            samples,
            values: Box::new([Some(value)]),
        };
        let rows = vec![row("claude-code", 2, 9.0), row("codex", 3, 6.0)];
        let answer = metric_answer(
            &source,
            &query,
            MetricAnswer {
                rows,
                is_truncated: false,
                read: None,
            },
        );
        assert_eq!(answer.columns, ["harness", "samples", "value"]);
        assert_eq!(
            answer
                .column_types
                .iter()
                .map(AsRef::as_ref)
                .collect::<Vec<_>>(),
            ["String", "UInt64", "Nullable(Float64)"]
        );
        let groups = keyed_rows(&monitor, &answer)
            .expect("one row per harness")
            .groups;
        assert_eq!(
            groups,
            BTreeMap::from([
                (harness("claude-code"), group_value(9.0, 2)),
                (harness("codex"), group_value(6.0, 3)),
            ])
        );
        // Its minimum count of 3 reads the samples: Claude Code's 9 over 2 doesn't cross.
        let crossed_at = |harness_name| crossed(&monitor, groups[&harness(harness_name)], None);
        assert_eq!(crossed_at("claude-code"), None);
        assert_eq!(crossed_at("codex"), Some(Severity::Critical));
    }

    #[test]
    fn rows_that_lack_a_column_or_a_number_or_pass_the_limit_are_refused() {
        let rows = || vec![vec!["codex".into(), 6.0.into()]];
        assert!(matches!(
            keyed_rows(&by_harness(0), &answer(&["model", "value"], rows())),
            Err(GroupRowsError::MissingColumn(column)) if column == "harness"
        ));
        // A minimum count reads `samples`.
        assert!(matches!(
            keyed_rows(&by_harness(1), &answer(&["harness", "value"], rows())),
            Err(GroupRowsError::MissingColumn(column)) if column == "samples"
        ));
        assert!(matches!(
            keyed_rows(
                &by_harness(0),
                &answer(
                    &["harness", "value"],
                    vec![vec!["codex".into(), "x".into()]]
                )
            ),
            Err(GroupRowsError::NotANumber("value"))
        ));
        let mut truncated = answer(&["harness", "value"], rows());
        truncated.is_truncated = true;
        assert!(matches!(
            keyed_rows(&by_harness(0), &truncated),
            Err(GroupRowsError::TooManyRows)
        ));
    }

    fn matching() -> Monitor {
        let mut new = monitor("test.errors", &["session_id"]);
        new.condition = MonitorCondition::Match {
            severity: Severity::Warning,
        };
        created(new)
    }

    /// A monitor per harness, from `min_count` samples, with a warning level at 3 below its
    /// critical 5, each resolving at `resolve_at`.
    fn levelled(resolve_at: Option<f64>, min_count: u64) -> Monitor {
        let thresholds = Thresholds::Both {
            critical: Level {
                value: 5.0,
                resolve_at,
            },
            warning: Level {
                value: 3.0,
                resolve_at: resolve_at.map(|_| 2.0),
            },
        };
        let mut new = monitor("test.errors", &["harness"]);
        new.condition = at_least(thresholds, min_count);
        created(new)
    }

    #[test]
    fn a_match_monitor_keys_each_row_by_its_columns_and_every_row_crosses_at_its_severity() {
        let rows = vec![
            vec!["s1".into(), 7.into()],
            vec!["s1".into(), 8.into()],
            vec![Value::from(42), 1.into()],
        ];
        let KeyedRows { groups, row_groups } =
            keyed_rows(&matching(), &answer(&["session_id", "n"], rows)).expect("keyed");
        let session = |value: &str| {
            vec![DimensionValue {
                dimension: "session_id".to_owned(),
                value: value.to_owned(),
            }]
        };
        assert_eq!(row_groups, [session("s1"), session("s1"), session("42")]);
        let judgement = Judgement::of(&matching(), groups, EarlierRuns::default());
        assert_eq!(
            judgement.entered,
            BTreeMap::from([
                (session("42"), Severity::Warning),
                (session("s1"), Severity::Warning)
            ])
        );
    }

    #[test]
    fn match_rows_keep_their_group_alert_or_the_monitors_shared_alert_in_answer_order() {
        let mut monitor = by_harness(1);
        let rows = [harness("codex"), harness("claude-code"), harness("codex")];
        let alert = Uuid::from_u128(7);
        let per_group = BTreeMap::from([(harness("codex"), alert)]);
        assert_eq!(
            row_alerts(&monitor, &rows, &per_group),
            [Some(alert), None, Some(alert)]
        );

        monitor.is_per_group = false;
        let shared = BTreeMap::from([(Group::new(), alert)]);
        assert_eq!(row_alerts(&monitor, &rows, &shared), [Some(alert); 3]);
    }

    #[test]
    fn a_group_enters_at_the_highest_level_it_crosses_from_enough_samples() {
        let values = BTreeMap::from([
            (harness("a"), group_value(5.0, 20)),
            (harness("b"), group_value(5.0, 19)),
            (harness("c"), group_value(4.0, 50)),
            (harness("d"), group_value(1.0, 50)),
            (
                harness("e"),
                GroupValue {
                    value: None,
                    samples: 50,
                },
            ),
        ]);
        let monitor = levelled(None, 20);
        let judgement = Judgement::of(&monitor, values, EarlierRuns::default());
        assert_eq!(
            judgement.entered,
            BTreeMap::from([
                (harness("a"), Severity::Critical),
                (harness("c"), Severity::Warning)
            ])
        );
    }

    #[test]
    fn an_open_alert_holds_a_level_until_its_value_comes_back_past_its_resolve_at() {
        let monitor = levelled(Some(4.0), 0);
        let held = |value, open| crossed(&monitor, group_value(value, 1), Some(open));
        // Critical holds down to its resolve-at, 4, then falls to warning, which holds down to
        // 2.
        assert_eq!(held(4.5, Severity::Critical), Some(Severity::Critical));
        assert_eq!(held(3.5, Severity::Critical), Some(Severity::Warning));
        assert_eq!(held(2.5, Severity::Warning), Some(Severity::Warning));
        assert_eq!(held(1.5, Severity::Warning), None);
        // A warning alert rises to critical only once its value crosses 5.
        assert_eq!(held(4.5, Severity::Warning), Some(Severity::Warning));
        assert_eq!(held(5.0, Severity::Warning), Some(Severity::Critical));
        // A value that isn't a number ends it.
        assert_eq!(held(f64::NAN, Severity::Critical), None);
    }

    #[test]
    fn a_warning_only_monitor_fires_and_holds_at_warning() {
        let mut monitor = by_harness(0);
        let warning = Level {
            value: 1.0,
            resolve_at: None,
        };
        monitor.condition = at_least(Thresholds::Warning(warning), 0);
        let crosses = |value, open| crossed(&monitor, group_value(value, 1), open);
        assert_eq!(crosses(1.0, None), Some(Severity::Warning));
        assert_eq!(crosses(0.0, None), None);
        assert_eq!(
            crosses(9.0, Some(Severity::Warning)),
            Some(Severity::Warning)
        );
        assert_eq!(crosses(0.0, Some(Severity::Warning)), None);
    }

    #[test]
    fn a_monitor_that_isnt_per_group_judges_one_group_at_the_furthest_value() {
        let values = BTreeMap::from([
            (harness("a"), group_value(6.0, 1)),
            (harness("b"), group_value(9.0, 1)),
            (harness("c"), group_value(1.0, 1)),
        ]);
        let mut monitor = by_harness(0);
        assert_eq!(judged_values(&monitor, values.clone()).len(), 3);
        monitor.is_per_group = false;
        assert_eq!(
            judged_values(&monitor, values.clone()),
            BTreeMap::from([(vec![], group_value(9.0, 1))])
        );
        monitor.condition = MonitorCondition::Threshold {
            comparison: Comparison::AtMost,
            thresholds: critical(5.0),
            min_count: 0,
        };
        assert_eq!(
            judged_values(&monitor, values),
            BTreeMap::from([(vec![], group_value(1.0, 1))])
        );
        // No row is no data, for the monitor's one group too.
        assert_eq!(judged_values(&monitor, BTreeMap::new()), BTreeMap::new());
    }

    #[test]
    fn a_monitor_that_isnt_per_group_judges_only_the_groups_with_enough_samples() {
        let mut monitor = by_harness(20);
        monitor.is_per_group = false;
        monitor.condition = at_least(critical(0.25), 20);
        // The furthest value, a's, comes from too few samples to cross; b's crosses.
        let values = BTreeMap::from([
            (harness("a"), group_value(1.0, 2)),
            (harness("b"), group_value(0.5, 100)),
        ]);
        let judgement = Judgement::of(&monitor, values, EarlierRuns::default());
        assert_eq!(
            judgement.entered,
            BTreeMap::from([(vec![], Severity::Critical)])
        );
        assert_eq!(judgement.values[&vec![]], group_value(0.5, 100));
        // With no group of enough samples, the monitor still has a row, which doesn't cross.
        let short = BTreeMap::from([(harness("a"), group_value(1.0, 2))]);
        let judgement = Judgement::of(&monitor, short, EarlierRuns::default());
        assert_eq!(judgement.values.len(), 1);
        assert_eq!(judgement.entered, BTreeMap::new());
    }

    #[test]
    fn a_groups_crossing_runs_and_the_empty_runs_count_this_run_and_the_earlier_ones() {
        let judgement = Judgement {
            entered: BTreeMap::from([(harness("a"), Severity::Critical)]),
            earlier: EarlierRuns {
                crossing: BTreeMap::from([(harness("a"), 2), (harness("b"), 1)]),
                empty: 2,
            },
            is_no_data: true,
            ..Judgement::default()
        };
        assert_eq!(judgement.crossing_runs(&harness("a")), 3);
        assert_eq!(judgement.crossing_runs(&harness("b")), 1);
        assert_eq!(judgement.crossing_runs(&harness("c")), 0);
        assert_eq!(judgement.empty_runs(), 3);
    }

    /// An open alert of `group` at `severity`, fired when `is_fired`.
    fn open(group: &str, severity: Severity, is_fired: bool) -> StoredAlert {
        let at = DateTime::UNIX_EPOCH;
        StoredAlert {
            alert_id: Uuid::nil(),
            monitor_id: Uuid::nil(),
            target: AlertTarget::Group {
                group: harness(group),
            },
            severity,
            pending_since: at,
            fired_at: is_fired.then_some(at),
            resolved_at: None,
            value: Some(1.0),
        }
    }

    fn judged(monitor: &Monitor, values: &[(&str, f64)], earlier: EarlierRuns) -> Judgement {
        let values = values
            .iter()
            .map(|&(group, value)| (harness(group), group_value(value, 1)))
            .collect();
        Judgement::of(monitor, values, earlier)
    }

    #[test]
    fn a_firing_alert_escalates_and_resolves_as_one_alert() {
        let monitor = levelled(Some(4.0), 0);
        let warning = open("a", Severity::Warning, true);
        let run = |value, alert: &StoredAlert| {
            transitions(
                &monitor,
                &judged(&monitor, &[("a", value)], EarlierRuns::default()),
                vec![alert.clone()],
            )
        };
        assert_eq!(
            run(6.0, &warning),
            [Transition::Hold {
                alert: warning.clone(),
                value: Some(6.0),
                severity: Severity::Critical,
                is_firing_now: false,
            }]
        );
        let critical = open("a", Severity::Critical, true);
        assert_eq!(
            run(3.5, &critical),
            [Transition::Hold {
                alert: critical.clone(),
                value: Some(3.5),
                severity: Severity::Warning,
                is_firing_now: false,
            }]
        );
        assert_eq!(run(1.0, &critical), [Transition::Resolve(critical)]);
    }

    #[test]
    fn a_group_fires_once_n_of_its_last_m_runs_cross_and_a_pending_one_goes_once_none_did() {
        let mut monitor = by_harness(0);
        monitor.trigger_after_runs = 2;
        monitor.trigger_from_runs = 3;
        let earlier = |count| EarlierRuns {
            crossing: BTreeMap::from([(harness("a"), count)]),
            empty: 0,
        };
        // The first crossing opens a pending alert.
        assert_eq!(
            transitions(
                &monitor,
                &judged(&monitor, &[("a", 6.0)], earlier(0)),
                vec![]
            ),
            [Transition::Open {
                target: AlertTarget::Group {
                    group: harness("a"),
                },
                value: Some(6.0),
                severity: Severity::Critical,
                is_firing_now: false,
            }]
        );
        // The second fires it.
        let pending = open("a", Severity::Critical, false);
        let second = transitions(
            &monitor,
            &judged(&monitor, &[("a", 6.0)], earlier(1)),
            vec![pending.clone()],
        );
        assert!(matches!(
            second[..],
            [Transition::Hold {
                is_firing_now: true,
                ..
            }]
        ));
        // A pending alert stays while an earlier counted run crossed, and goes once none did.
        let below = |count| {
            transitions(
                &monitor,
                &judged(&monitor, &[("a", 1.0)], earlier(count)),
                vec![pending.clone()],
            )
        };
        assert_eq!(below(1), [Transition::Keep(pending.clone())]);
        assert_eq!(below(0), [Transition::Drop(pending)]);
    }

    #[test]
    fn rows_that_stop_keep_resolve_or_open_the_no_data_alert_as_the_monitor_says() {
        let mut monitor = by_harness(0);
        let firing = open("a", Severity::Critical, true);
        let empty = |monitor: &Monitor| {
            transitions(
                monitor,
                &judged(monitor, &[], EarlierRuns::default()),
                vec![firing.clone()],
            )
        };
        monitor.on_no_data = OnNoData::Keep;
        assert_eq!(empty(&monitor), [Transition::Keep(firing.clone())]);
        monitor.on_no_data = OnNoData::Resolve;
        assert_eq!(empty(&monitor), [Transition::Resolve(firing.clone())]);
        monitor.on_no_data = OnNoData::Alert;
        assert_eq!(
            empty(&monitor),
            [
                Transition::Resolve(firing),
                Transition::Open {
                    target: AlertTarget::NoData,
                    value: None,
                    severity: Severity::Critical,
                    is_firing_now: true,
                }
            ]
        );
    }

    #[test]
    fn an_alert_of_a_group_the_monitor_no_longer_fires_per_ends_whatever_on_no_data_says() {
        let mut monitor = by_harness(0);
        monitor.on_no_data = OnNoData::Keep;
        let firing = open("a", Severity::Critical, true);
        let pending = open("b", Severity::Critical, false);
        let run = |monitor: &Monitor| {
            transitions(
                monitor,
                &judged(monitor, &[], EarlierRuns::default()),
                vec![firing.clone(), pending.clone()],
            )
        };
        // On its own groups, `keep` holds both.
        assert_eq!(
            run(&monitor),
            [
                Transition::Keep(firing.clone()),
                Transition::Keep(pending.clone())
            ]
        );
        let ended = [
            Transition::Resolve(firing.clone()),
            Transition::Drop(pending.clone()),
        ];
        monitor.group_by = vec!["model".to_owned()];
        assert_eq!(run(&monitor), ended);
        monitor.group_by = vec!["harness".to_owned()];
        monitor.is_per_group = false;
        assert_eq!(run(&monitor), ended);
    }

    #[test]
    fn a_row_shorter_than_the_columns_is_refused() {
        // `{"meta":[{"name":"value"}]}` then `{"row":[]}`, as a SQL that picks its own format
        // can answer.
        let mut monitor = by_harness(0);
        monitor.group_by = Vec::new();
        assert!(matches!(
            keyed_rows(&monitor, &answer(&["value"], vec![vec![]])),
            Err(GroupRowsError::ShortRow)
        ));
        let rows = vec![vec![Value::from(3)]];
        assert!(matches!(
            keyed_rows(&by_harness(0), &answer(&["harness", "value"], rows.clone())),
            Err(GroupRowsError::ShortRow)
        ));
        assert!(matches!(
            keyed_rows(
                &by_harness(1),
                &answer(&["value", "harness", "samples"], rows)
            ),
            Err(GroupRowsError::ShortRow)
        ));
    }

    #[test]
    fn a_count_converts_only_when_whole_and_in_range() {
        assert_eq!(whole_count(3.0), Some(3));
        assert_eq!(whole_count(3.5), None);
        assert_eq!(whole_count(-1.0), None);
    }
}
