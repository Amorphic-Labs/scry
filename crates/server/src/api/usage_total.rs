//! Read an exact range from a published call table. Only progress and calendar boundaries
//! come from the stores at request time.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use scry_count::{CellView, Sum};
use scry_query::{QueryShape, TimeRange, TimeZone, TimeZones};
use scry_schema::{EventId, SessionId, TenantId, UsageSource};
use scry_store::CursorKey;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::{ListRange, Params, RangeParams};
use crate::caller::Caller;
use crate::counter::{Counted, UsageRead};
use crate::metrics::{
    Interface, compile_problem, invalid, parse_filter, parse_time_zone, set_once,
};
use crate::normalize::run_off_workers;
use crate::pipeline::{HistoryImport, read_history_import};
use crate::problem::RangeNames;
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
    /// Usage in the total without a known local day, when a daily breakdown was requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    undated: Option<UsageSum>,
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

#[derive(Debug, PartialEq, Eq, Serialize, ToSchema)]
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

#[derive(Default, Hash, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct UsageTotalParams {
    /// The decimal table identifier returned by a previous read. Absent for the latest.
    #[param(value_type = Option<String>, pattern = "^[0-9]+$")]
    pub(super) table: Option<u64>,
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
    pub(super) fn parse(pairs: Vec<(String, String)>, zones: &TimeZones) -> Result<Self, Problem> {
        let mut params = Self::default();
        for (name, value) in pairs {
            match name.as_str() {
                "from" | "to" => (), // Parsed by ListRange.
                "table" => set_once(
                    &mut params.table,
                    &name,
                    crate::metrics::parse_table(&value)?,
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

    pub(super) fn matches(&self, counted: &Counted, cell: &CellView) -> bool {
        if let Some(repository) = &self.repository
            && counted
                .projects
                .checkout(cell.session)
                .and_then(|p| p.repository.as_ref())
                != Some(repository)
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
    ) -> (UsageSum, Vec<UsageDay>, Option<UsageSum>) {
        let last = (range.end_ns() - 1).div_euclid(900_000_000_000);
        let first = last + 1 - i64::try_from(dates.len()).expect("a calendar fits in memory");
        let sums = counted.table.sum_by(range.start()..range.end(), |cell| {
            if !self.matches(counted, cell) {
                return None;
            }
            Some(cell.day_by(|q| dates.get(usize::try_from(q - first).ok()?)))
        });
        let mut total = Sum::default();
        let mut days = Vec::new();
        let mut undated = None;
        for (day, sum) in sums {
            total += sum;
            if let Some(day) = day {
                days.push(UsageDay {
                    day: day.to_owned(),
                    total: sum.into(),
                });
            } else if !dates.is_empty() {
                undated = Some(sum.into());
            }
        }
        (total.into(), days, undated)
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
) -> Result<Response, Problem> {
    let params = UsageTotalParams::parse(pairs, &app.time_zones)?;
    if let Some(zone) = &params.time_zone {
        let shape = QueryShape::Series {
            bucket: "1d".parse().expect("daily bucket"),
            time_zone: zone.clone(),
        };
        shape
            .bucket_bound(range)
            .map_err(|error| compile_problem(&error, &shape, Interface::Api, RangeNames::RANGE))?;
    }
    let tenant = app.reader_tenant(caller).await?;
    let (counted, read) = UsageRead::start(&app, tenant, params.table)?;
    let permit = Arc::clone(&app.usage_reads)
        .try_acquire_owned()
        .map_err(|_| Problem::busy("Usage readers are busy.".into(), Duration::from_secs(1)))?;
    let stores = Arc::clone(&app.stores);
    let (sum, unread) = tokio::join!(
        run_off_workers(move || {
            // Even the calendar can decode nearly 200,000 quarter hours.
            let dates = if let Some(zone) = &params.time_zone {
                // A rise can start before the requested range but on the same local
                // day. Include the preceding day even across a clock change.
                let start = range.start_ns().saturating_sub(2 * 86_400_000_000_000);
                let calendar =
                    TimeRange::new(chrono::DateTime::from_timestamp_nanos(start), range.end())
                        .expect("an extended range");
                tokio::runtime::Handle::current()
                    .block_on(stores.clickhouse.quarter_dates(calendar, zone))
                    .map_err(Problem::internal)?
            } else {
                Vec::new()
            };
            Ok::<_, Problem>((params.totals(&counted, range, &dates), permit))
        }),
        unread(&app, tenant)
    );
    let ((total, days, undated), permit) = sum?;
    let mut unread = unread?;
    unread.pending = read.check(&app).await?;
    let response = run_off_workers(move || {
        let _permit = permit;
        let body = Json(UsageTotal {
            table: read.number.to_string(),
            total,
            days,
            undated,
            unread,
        });
        ([(header::CACHE_CONTROL, "no-store")], body).into_response()
    })
    .await;
    // A purge on another server can also finish while the response is encoded.
    read.check(&app).await?;
    Ok(response)
}

/// One line of a numbered table. Only a request's first iteration adds a call.
#[derive(Debug, Serialize, Deserialize)]
pub struct VerificationCall {
    /// The owning session.
    pub session: SessionId,
    /// The request's event id, a hash of its native name.
    pub event: EventId,
    /// Requests added by this line.
    pub calls: u64,
    /// Input, cache read, five-minute write, hour write, output and unspecified write.
    pub tokens: [u64; 6],
    /// Reasoning within output.
    pub reasoning: u64,
    /// Whether a running total holds these tokens and no call does.
    pub unlisted: bool,
}

impl From<scry_count::CountedCall<'_>> for VerificationCall {
    fn from(line: scry_count::CountedCall<'_>) -> Self {
        Self {
            session: line.cell.session,
            event: line.id.event(),
            calls: line.sum.calls,
            tokens: line.sum.tokens,
            reasoning: line.sum.reasoning,
            unlisted: line.cell.source != UsageSource::Recorded,
        }
    }
}

/// A part of one numbered table, for `scry verify`. Only this binary's own command reads it, so the
/// OpenAPI document leaves it out.
#[derive(Debug, Serialize, Deserialize)]
pub struct VerificationPage {
    /// Request this table on the next page.
    pub table: u64,
    /// Last included session, or null at the end.
    pub next: Option<SessionId>,
    /// Claude Code and Codex usage, in session order.
    pub lines: Vec<VerificationCall>,
    /// Whether stored or local history is still being read into the count. Only the first page
    /// looks.
    pub importing: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerifyParams {
    table: Option<u64>,
    after: Option<SessionId>,
}

/// Answers a part of the count, without any transcript text, name or path.
#[tracing::instrument(name = "query", skip_all, fields(route = "verify"))]
pub(crate) async fn verify(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(params): Params<VerifyParams>,
) -> Result<Response, Problem> {
    let tenant = app.reader_tenant(caller).await?;
    let counter = app
        .counters
        .get(tenant)
        .ok_or_else(|| Problem::busy("Usage is loading.".into(), Duration::from_secs(1)))?;
    let counted = counter.at(params.table)?;
    let table = counted.number;
    let importing = params.table.is_none()
        && (read_history_import(&app, tenant).await?.is_importing
            || !app
                .stores
                .postgres
                .read_unfinished_replays()
                .await
                .map_err(Problem::internal)?
                .is_empty());
    // Refusing a page would fail the whole check, so wait for the other readers.
    let permit = Arc::clone(&app.usage_reads)
        .acquire_owned()
        .await
        .expect("the semaphore is never closed");
    let response = run_off_workers(move || {
        let _permit = permit;
        let (lines, next) = verification_lines(&counted, params.after, 4096);
        let page = VerificationPage {
            table,
            next,
            lines,
            importing,
        };
        ([(header::CACHE_CONTROL, "no-store")], Json(page)).into_response()
    })
    .await;
    // A purge here or on another server invalidates even an already encoded page.
    let state = app
        .stores
        .postgres
        .usage_state(tenant)
        .await
        .map_err(Problem::internal)?;
    counter.check_read(table, params.table.is_some(), state.as_ref())?;
    Ok(response)
}

/// The lines of the sessions past `after`, whole sessions until `line_count_min` is reached, and
/// the last session then.
fn verification_lines(
    counted: &Counted,
    after: Option<SessionId>,
    line_count_min: usize,
) -> (Vec<VerificationCall>, Option<SessionId>) {
    let mut lines = Vec::new();
    for session in counted.table.sessions().filter(|id| Some(*id) > after) {
        if !matches!(
            counted.harnesses.get(&session).map(AsRef::as_ref),
            Some("claude-code" | "codex")
        ) {
            continue;
        }
        let calls = counted.table.calls(session).into_iter();
        lines.extend(calls.map(VerificationCall::from));
        // Finish a session before paging so a request's iterations stay together.
        if lines.len() >= line_count_min {
            return (lines, Some(session));
        }
    }
    (lines, None)
}

#[cfg(test)]
pub(super) mod tests {
    mod readings;

    use super::*;
    use chrono::{DateTime, TimeDelta, Utc};
    use proptest::prelude::*;
    use scry_count::{
        CallKey, CallLine, CallList, ClassId, Cost, Held, LineOrigin, ModelCallLine, PriceBook,
        Tokens,
    };
    use scry_query::test_util::time_zones;
    use scry_schema::{LlmCallId, SessionId, Speed, UsageSource};
    use scry_store::server::counter::CallClass;

    #[test]
    fn a_read_never_falls_back_on_bad_parameters() {
        let zones = time_zones(&["UTC"]);
        for (key, value) in [
            ("table", "-1"),
            ("table", "+1"),
            ("table", "1.0"),
            ("table", ""),
            ("table", "18446744073709551616"),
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
        for (key, value) in [
            ("table", "1"),
            ("time_zone", "UTC"),
            ("bucket", "1d"),
            ("repository", "a"),
        ] {
            let param = (key.to_owned(), value.to_owned());
            assert!(UsageTotalParams::parse(vec![param.clone(), param], &zones).is_err());
        }
    }

    #[test]
    fn amounts_beyond_exact_floating_point_integers_keep_the_last_digit() {
        let sum = Sum {
            cost: Cost((1 << 53) + 1),
            ..Sum::default()
        };
        assert_eq!(UsageSum::from(sum).cost_usd, "9.007199254740993");
    }

    pub(crate) fn history(start: DateTime<Utc>) -> Counted {
        let [first, second] = [1, 2].map(|n| SessionId::from_bytes([n; 16]));
        let lists = [first, second].map(|session| {
            let mut list = CallList::new(session);
            let mut facts = scry_count::CallFacts::new();
            let lines = (0..100_u8).map(|n| {
                let id = CallKey::Request {
                    call: LlmCallId::from_bytes([n + if session == first { 0 } else { 100 }; 16]),
                    message: 1,
                };
                if session == first {
                    facts.insert(id.event(), ClassId(1));
                }
                let model = if n % 2 == 0 {
                    "claude-opus-5-5"
                } else {
                    "claude-haiku-5-5"
                };
                CallLine {
                    session,
                    at: start + TimeDelta::seconds(i64::from(n) * 977),
                    holds: Held::Model(ModelCallLine {
                        position: None,
                        id,
                        model: Some(model.parse().expect("model")),
                        tokens: Some(Tokens::from([1_000_001, 2, 3, 4, 5, 0])),
                        reasoning: 3,
                        parts: Box::default(),
                        is_finished: true,
                        origin: LineOrigin::Own,
                        source: UsageSource::Recorded,
                        speed: Some(Speed::Standard),
                        service_tier: None,
                        region: None,
                    }),
                }
            });
            list.join(lines).expect("same session");
            let mut list = Arc::new(list);
            list.set_facts(&facts).expect("one class");
            list
        });
        let class = CallClass {
            account: "login".into(),
            account_kind: "user".into(),
            person_id: "person".into(),
            billing_kind: "included".into(),
            started_by: "harness".into(),
            call_model: None,
            speed: None,
            service_tier: None,
        };
        Counted {
            number: 1,
            table: scry_count::count(&lists, PriceBook::built_in()),
            aborted: Arc::default(),
            classes: BTreeMap::from([(ClassId(1), class)]),
            harnesses: Arc::new(BTreeMap::from([
                (first, "claude-code".into()),
                (second, "codex".into()),
            ])),
            projects: Arc::new({
                let mut projects = scry_store::server::counter::Projects::default();
                for (session, repo) in [(first, "one"), (second, "two")] {
                    projects.members.insert(
                        session,
                        scry_store::server::counter::Project {
                            session_id: session,
                            root: session,
                            repository: Some(repo.into()),
                            branch: None,
                            moves: Vec::new(),
                        }
                        .into(),
                    );
                }
                projects
            }),
        }
    }

    #[test]
    fn verification_pages_hold_each_listed_call_once_and_only_its_hashes_and_counts() {
        let mut counted = history("2026-03-08T07:00:00Z".parse().expect("time"));
        let (whole, next) = verification_lines(&counted, None, 201);
        assert_eq!((whole.len(), next), (200, None));
        let (first, next) = verification_lines(&counted, None, 1);
        assert_eq!(next, Some(SessionId::from_bytes([1; 16])));
        let (second, next) = verification_lines(&counted, next, 1);
        assert_eq!(verification_lines(&counted, next, 1).0.len(), 0);
        let events = |lines: &[VerificationCall]| lines.iter().map(|l| l.event).collect::<Vec<_>>();
        assert_eq!([events(&first), events(&second)].concat(), events(&whole));
        assert_eq!(
            serde_json::to_value(&first[0]).expect("a line"),
            serde_json::json!({
                "session": "01".repeat(16), "event": "00".repeat(16), "calls": 1,
                "tokens": [1_000_001, 2, 3, 4, 5, 0], "reasoning": 3, "unlisted": false,
            })
        );
        counted.harnesses = Arc::new(BTreeMap::from([(
            SessionId::from_bytes([1; 16]),
            "grok-build".into(),
        )]));
        assert!(verification_lines(&counted, None, 1).0.is_empty());
    }

    proptest! {
        #[test]
        fn filtered_quarters_and_days_equal_individual_calls(
            offset in 0..90_000_i64, seconds in 1..100_000_i64,
        ) {
            let start = "2026-03-08T07:00:00Z".parse::<DateTime<Utc>>().expect("time");
            let counted = history(start);
            let from = start + TimeDelta::seconds(offset);
            let to = from + TimeDelta::seconds(seconds);
            let range = TimeRange::new(from, to).expect("positive interval");
            // Local midnights around the spring clock change are 23 hours apart.
            let day = |second| match second {
                ..3600 => "2026-03-07",
                3600..86400 => "2026-03-08",
                _ => "2026-03-09",
            };
            let dates: Vec<_> = (offset/900..=(offset+seconds-1)/900)
                .map(|quarter| day(quarter*900).to_owned()).collect();
            let first = SessionId::from_bytes([1; 16]);
            for choice in ["", "repository", "harness:claude-code", "speed:standard", "source:recorded",
                "account:login", "billing_kind:included", "account_kind:user", "person_id:person",
                "started_by:harness", &format!("session_id:{first}"), "model:claude-opus-5-5"] {
                let pairs = match choice {
                    "" => vec![],
                    "repository" => vec![("repository".into(), "ONE".into())],
                    _ => vec![("filter".into(),choice.to_owned())],
                };
                let params = UsageTotalParams::parse(pairs, &time_zones(&["UTC"])).expect("filter");
                let (total, days, undated) = params.totals(&counted, range, &dates);
                prop_assert_eq!(undated, None);
                let mut expected = BTreeMap::<_,Sum>::new();
                let mut all = Sum::default();
                for call in counted.table.calls_in(from..to) {
                    let at = (call.at-start).num_seconds();
                    let selected = match choice {
                        "" | "speed:standard" | "source:recorded" => true,
                        "model:claude-opus-5-5" => at / 977 % 2 == 0,
                        _ => call.cell.session == first,
                    };
                    if selected {
                        *expected.entry(day(at)).or_default() += call.sum;
                        all += call.sum;
                    }
                }
                prop_assert_eq!(total, UsageSum::from(all), "filter {}", choice);
                prop_assert_eq!(days.len(), expected.len());
                for row in days {
                    prop_assert_eq!(row.total, UsageSum::from(expected[row.day.as_str()]));
                }
            }
        }

        #[test]
        fn a_decimal_table_round_trips_without_losing_precision(number in any::<u64>()) {
            let params = UsageTotalParams::parse(vec![("table".into(), number.to_string())], &time_zones(&["UTC"])).expect("table number");
            prop_assert_eq!(params.table, Some(number));
        }
    }
}
