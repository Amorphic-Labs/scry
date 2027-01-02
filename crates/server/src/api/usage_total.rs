//! Read an exact range from a published call table. Only progress and calendar boundaries
//! come from the stores at request time.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use scry_count::{CellView, Sum};
use scry_query::{BUCKETS_MAX, TimeRange, TimeZone, TimeZones};
use scry_schema::TenantId;
use scry_store::CursorKey;
use serde::Serialize;
use utoipa::{IntoParams, ToSchema};

use super::{ListRange, Params, RangeParams};
use crate::caller::Caller;
use crate::counter::Counted;
use crate::metrics::{invalid, parse_filter, parse_time_zone, set_once};
use crate::normalize::run_off_workers;
use crate::pipeline::{HistoryImport, read_history_import};
use crate::{App, Problem};

/// A count and optional calendar breakdown from one numbered table.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct UsageTotal {
    /// Increasing decimal identifier. Pass it back unchanged to pin another read.
    table: String,
    /// Every matching usage line, including remainders from running totals.
    total: UsageSum,
    /// Nonempty local days in order, empty unless daily totals were requested.
    days: Vec<UsageDay>,
    /// Current import progress, even when reading an older table.
    unread: Unread,
}

#[derive(Debug, Serialize, ToSchema)]
struct UsageDay {
    /// Local date in YYYY-MM-DD form.
    day: String,
    /// Only the part of this day in the requested range.
    total: UsageSum,
}

#[derive(Debug, Serialize, ToSchema)]
struct UsageSum {
    /// Requests, counted once even with several iterations.
    calls: u64,
    /// Usage lines without a reading or a required rate.
    unpriced_line_count: u64,
    /// Known costs in US dollars, exact to fifteen decimal places.
    cost_usd: String,
    input_uncached: u64,
    cache_read: u64,
    cache_write_5m: u64,
    cache_write_1h: u64,
    cache_write_unspecified: u64,
    output: u64,
    /// Reasoning tokens already included in output.
    output_reasoning: u64,
}

impl From<Sum> for UsageSum {
    fn from(sum: Sum) -> Self {
        let [
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            output,
            cache_write_unspecified,
        ] = sum.tokens;
        Self {
            calls: sum.calls,
            unpriced_line_count: sum.unpriced,
            cost_usd: sum.cost.to_string(),
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            output,
            cache_write_unspecified,
            output_reasoning: sum.reasoning,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
struct Unread {
    /// This tenant's raw records past the running scans, counted once per stream.
    raw_records: u64,
    /// Whether the counter has changes not yet published.
    pending: bool,
    /// The history import's progress on this tenant.
    history: HistoryImport,
    /// Whether the install is rebuilding stored history.
    replaying: bool,
}

#[derive(Default, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct UsageTotalParams {
    /// The decimal table identifier returned by a previous read. Absent for the latest.
    #[param(value_type = Option<String>, pattern = "^[0-9]+$")]
    table: Option<u64>,
    /// Request daily totals with `1d`. Defaults to the first configured time zone.
    bucket: Option<String>,
    /// Request daily totals in this configured IANA time zone.
    #[param(value_type = Option<String>)]
    time_zone: Option<TimeZone>,
    /// Match the owning session's root repository, ignoring case.
    repository: Option<String>,
    /// Repeated dimension:value filters. Match any value within each dimension and all
    /// dimensions together. Accepts model, harness, speed, source, `billing_kind`, account,
    /// `account_kind`, `person_id`, `started_by` and `session_id`.
    #[param(value_type = Vec<String>, required = false)]
    filter: BTreeMap<String, BTreeSet<String>>,
}

impl UsageTotalParams {
    fn parse(pairs: Vec<(String, String)>, zones: &TimeZones) -> Result<Self, Problem> {
        let mut params = Self::default();
        for (name, value) in pairs {
            match name.as_str() {
                "from" | "to" => (), // Parsed by ListRange.
                "table" if value.bytes().all(|byte| byte.is_ascii_digit()) => set_once(
                    &mut params.table,
                    &name,
                    value
                        .parse()
                        .map_err(|_| invalid("invalid table number".into()))?,
                )?,
                "bucket" if value == "1d" => set_once(&mut params.bucket, &name, value)?,
                "time_zone" => set_once(
                    &mut params.time_zone,
                    &name,
                    parse_time_zone(zones, &value)?,
                )?,
                "repository" => {
                    set_once(&mut params.repository, &name, value.to_ascii_lowercase())?;
                }
                "filter" => {
                    let filter = parse_filter(&value)?;
                    let dimension = filter.dimension.as_str();
                    if !matches!(
                        dimension,
                        "model"
                            | "harness"
                            | "speed"
                            | "source"
                            | "billing_kind"
                            | "account"
                            | "account_kind"
                            | "person_id"
                            | "started_by"
                            | "session_id"
                    ) {
                        return Err(invalid(format!("unknown usage filter `{dimension}`")));
                    }
                    params
                        .filter
                        .entry(dimension.into())
                        .or_default()
                        .insert(filter.value);
                }
                _ => return Err(invalid(format!("invalid usage parameter `{name}`"))),
            }
        }
        if params.bucket.is_some() && params.time_zone.is_none() {
            params.time_zone = Some(zones.first().clone());
        }
        Ok(params)
    }

    fn matches(&self, counted: &Counted, cell: &CellView) -> bool {
        if let Some(repository) = &self.repository
            && counted.repositories.get(&cell.session) != Some(repository)
        {
            return false;
        }
        let class = counted.classes.get(&cell.class);
        self.filter.iter().all(|(name, values)| {
            let value = match name.as_str() {
                "model" => cell.model.as_ref().map(scry_schema::ModelId::as_str),
                "harness" => counted.harnesses.get(&cell.session).map(AsRef::as_ref),
                "speed" => cell.speed.map(scry_schema::Speed::as_str),
                "source" => Some(cell.source.as_str()),
                "billing_kind" => Some(class.map_or("unknown", |c| c.billing_kind.as_str())),
                "account" => class.map(|c| c.account.as_str()),
                "account_kind" => class.map(|c| c.account_kind.as_str()),
                "person_id" => class.map(|c| c.person_id.as_str()),
                "started_by" => class.map(|c| c.started_by.as_str()),
                "session_id" => return values.contains(&cell.session.to_string()),
                _ => unreachable!("validated filter"),
            };
            value.is_some_and(|value| !value.is_empty() && values.contains(value))
        })
    }

    fn totals(
        &self,
        counted: &Counted,
        range: TimeRange,
        dates: &[String],
    ) -> (UsageSum, Vec<UsageDay>) {
        let first = range.start().timestamp().div_euclid(900);
        let sums = counted.table.sum_by(range.start()..range.end(), |cell| {
            if !self.matches(counted, cell) {
                return None;
            }
            let index = usize::try_from(cell.quarter - first).expect("a quarter in range");
            Some(dates.get(index))
        });
        let mut total = Sum::default();
        let mut days = Vec::new();
        for (day, sum) in sums {
            total += sum;
            if let Some(day) = day {
                days.push(UsageDay {
                    day: day.to_owned(),
                    total: sum.into(),
                });
            }
        }
        (total.into(), days)
    }
}

async fn unread(app: &App, tenant: TenantId) -> Result<Unread, Problem> {
    let mut raw_records = 0;
    let keys: Vec<_> = app
        .running
        .iter()
        .filter(|key| matches!(key, CursorKey::Scan { .. }))
        .cloned()
        .collect();
    let cursors = app
        .stores
        .postgres
        .cursors(&keys)
        .await
        .map_err(Problem::internal)?;
    for key in &keys {
        let CursorKey::Scan { table, .. } = key else {
            continue;
        };
        // A scan can have an input before its first pass creates the cursor.
        let done_hi = cursors
            .iter()
            .find(|row| row.key() == key)
            .map_or(0, scry_store::CursorRow::done_hi);
        let consumer = key.consumer();
        let streams: Vec<_> = app
            .normalizer_inputs
            .iter()
            .filter(|input| {
                input.table.as_ref() == table.as_str() && input.scan_consumer.as_ref() == consumer
            })
            .flat_map(|input| input.streams.iter().map(AsRef::as_ref))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        raw_records += app
            .stores
            .clickhouse
            .unread_records(tenant, *table, &streams, done_hi)
            .await
            .map_err(Problem::internal)?;
    }
    Ok(Unread {
        raw_records,
        history: read_history_import(app, tenant).await?,
        replaying: !app
            .stores
            .postgres
            .read_unfinished_replays()
            .await
            .map_err(Problem::internal)?
            .is_empty(),
        pending: false,
    })
}

/// Counts calls once across all holders before applying the time range or filters.
#[utoipa::path(
    get, path = "/api/v0/usage/total", tag = "usage-cost", params(RangeParams, UsageTotalParams),
    responses(
        (status = 200, description = "Exact totals from one numbered table", body = UsageTotal),
        (status = 400, description = "Invalid range, filter, day or table number", body = Problem, content_type = "application/problem+json"),
        (status = 410, description = "This table is gone. Read the latest and refresh the view.", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "Reading progress or calendar dates failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Usage is loading or busy. Retry after the indicated delay.", body = Problem, content_type = "application/problem+json"),
    )
)]
#[tracing::instrument(name = "query", skip_all, fields(route = "usage_total"))]
pub(crate) async fn usage_total(
    State(app): State<Arc<App>>,
    caller: Caller,
    ListRange(range): ListRange,
    Params(pairs): Params<Vec<(String, String)>>,
) -> Result<Json<UsageTotal>, Problem> {
    let params = UsageTotalParams::parse(pairs, &app.time_zones)?;
    let tenant = app.reader_tenant(caller).await?;
    let counter = app
        .counters
        .get(tenant)
        .ok_or_else(|| Problem::busy("Usage is loading.".into(), Duration::from_secs(1)))?;
    let pinned = params.table.is_some();
    let counted = counter.at(params.table)?;
    let number = counted.number;
    let permit = Arc::clone(&app.usage_reads)
        .try_acquire_owned()
        .map_err(|_| Problem::busy("Usage readers are busy.".into(), Duration::from_secs(1)))?;
    let dates = if let Some(zone) = &params.time_zone {
        if (range.end() - range.start()).num_days() > i64::from(BUCKETS_MAX) {
            return Err(invalid("too many days in range".into()));
        }
        app.stores
            .clickhouse
            .quarter_dates(range, zone)
            .await
            .map_err(Problem::internal)?
    } else {
        Vec::new()
    };
    let ((total, days), unread) = tokio::join!(
        run_off_workers(move || {
            let _permit = permit;
            params.totals(&counted, range, &dates)
        }),
        unread(&app, tenant)
    );
    let mut unread = unread?;
    let state = app
        .stores
        .postgres
        .usage_state(tenant)
        .await
        .map_err(Problem::internal)?;
    let pending = counter.is_pending();
    unread.pending = counter.check_read(number, pinned, state.as_ref())? || pending;
    Ok(Json(UsageTotal {
        table: number.to_string(),
        total,
        days,
        unread,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use scry_query::test_util::time_zones;

    #[test]
    fn a_read_never_falls_back_on_bad_parameters() {
        let zones = time_zones(&["UTC"]);
        for (key, value) in [
            ("table", "-1"),
            ("table", "+1"),
            ("table", "1.0"),
            ("bucket", "1h"),
            ("time_zone", "unknown"),
            ("filter", "other:model"),
            ("filter", "harness"),
            ("extra", "value"),
        ] {
            assert!(
                UsageTotalParams::parse(vec![(key.into(), value.into())], &zones).is_err(),
                "{key}={value}"
            );
        }
        let table = ("table".to_owned(), "1".to_owned());
        assert!(UsageTotalParams::parse(vec![table.clone(), table], &zones).is_err());
    }

    proptest! {
        #[test]
        fn a_decimal_table_round_trips_without_losing_precision(number in any::<u64>()) {
            let params = UsageTotalParams::parse(vec![("table".into(), number.to_string())], &time_zones(&["UTC"])).expect("table number");
            prop_assert_eq!(params.table, Some(number));
        }
    }
}
