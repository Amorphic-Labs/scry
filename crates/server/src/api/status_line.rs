//! `GET /status-line`: what `scry statusline` prints, in one read. Every open terminal asks each
//! few seconds, and several at the same moment, so they share what the stores are asked.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, TimeDelta, Utc};
use scry_count::Sum;
use scry_feature_quota::{LatestReading, latest_readings};
use scry_query::{BillingKind, TimeRange};
use scry_schema::{HarnessKind, QuotaWindow, TenantId};
use scry_store::CursorKey;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::time::Instant;
use utoipa::{IntoParams, ToSchema};

use super::Params;
use super::quota::READINGS_DAYS;
use crate::caller::Caller;
use crate::counter::{Counted, UsageRead};
use crate::failures::LoopKey;
use crate::normalize::run_off_workers;
use crate::pipeline::read_history_import;
use crate::states::{LiveSession, SessionStateTable};
use crate::{App, Problem};

/// The age from which what the stores said is read again, behind the answer.
const READ_AGAIN_AFTER: Duration = Duration::from_secs(5);

/// The age from which an answer waits for that read, as after an hour without a terminal.
const WAIT_AFTER: Duration = Duration::from_mins(1);

/// How long an answer waits at most for the stores and the sum. A slow one takes its own part of a
/// line and no other.
const WAIT_MAX: Duration = Duration::from_millis(18);

/// How long it waits at most with the check of the cost, as a line has 35 ms for everything.
const ANSWER_MAX: Duration = Duration::from_millis(30);

/// How many checks run at once, so those of a store that hangs leave it connections for the rest.
static CHECKS: Semaphore = Semaphore::const_new(4);

/// How many costs are kept: one for each time zone people ask from.
const COSTS_MAX: usize = 4;

/// Which day's cost is asked for.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct StatusLineParams {
    /// When the person's day began, RFC 3339 with an offset.
    from: DateTime<Utc>,
}

/// What a status line shows. A part that isn't known yet is null.
#[derive(Serialize, ToSchema)]
pub(crate) struct StatusLine {
    /// The sessions that wait for a person, by id, as `GET /sessions/states` has them. A subagent
    /// isn't another: its approval or question is its session's state too, and a limit it hit is
    /// its session's to handle.
    #[schema(required = true)]
    waiting: Option<BTreeMap<String, LiveSession>>,
    /// The working sessions that would wait unseen, as nothing reports their approval prompts.
    unseen_approvals: usize,
    /// The day's cost.
    #[schema(required = true)]
    today: Option<DayCost>,
    /// The latest reading of each login's windows, by harness, account and window. A login with
    /// none in the last 8 days is absent.
    #[schema(required = true)]
    quota: Option<Vec<QuotaReading>>,
}

/// A day's cost at list prices in US dollars, exact to fifteen decimal places.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
struct DayCost {
    /// Null when calls were made and none has a price.
    #[schema(required = true)]
    cost_usd: Option<String>,
    /// The cost by how it is paid, which adds up to it.
    billing: BilledCosts,
    /// Whether the cost may leave calls out: one has no price, history is being read or replayed,
    /// or reading or counting new calls last failed.
    is_incomplete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
struct BilledCosts {
    /// Paid per token.
    metered: String,
    /// Past a plan's limit, paid as extra usage or credits.
    overflow: String,
    /// Covered by a plan, so the cost isn't billed.
    included: String,
    /// No record shows how it is paid.
    unknown: String,
}

/// One window's latest reading.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
struct QuotaReading {
    /// The harness, such as `claude-code`.
    #[schema(value_type = String)]
    harness: HarnessKind,
    /// The login's account, as the harness names it; null when unknown.
    #[schema(required = true)]
    account: Option<String>,
    /// The account's email, from its OTel calls; null when none names one.
    #[schema(required = true)]
    email: Option<String>,
    /// The window, such as `five_hour`.
    #[schema(value_type = String)]
    window: QuotaWindow,
    /// Its used share, 0 to 100, as the reading has it; null when it holds none.
    #[schema(required = true)]
    used_percent: Option<f64>,
    /// When the window resets; null while it isn't open. Once it has passed, the reading says
    /// nothing about the period since.
    #[schema(required = true)]
    resets_at: Option<DateTime<Utc>>,
    /// When the provider computed the reading.
    fetched_at: DateTime<Utc>,
}

impl From<LatestReading> for QuotaReading {
    fn from(reading: LatestReading) -> Self {
        let LatestReading {
            harness,
            account,
            email,
            window,
            used_percent,
            resets_at,
            fetched_at,
            ..
        } = reading;
        Self {
            harness,
            account,
            email,
            window,
            used_percent,
            resets_at,
            fetched_at,
        }
    }
}

/// What the answers share.
#[derive(Default)]
pub(crate) struct Shared {
    /// What the stores said, and when.
    stored: Mutex<Option<(Instant, Stored)>>,
    /// Held while they are asked, so one read runs at a time.
    reading: Arc<tokio::sync::Mutex<()>>,
    /// The costs last summed, the newest first. Held while one is summed, so callers at the same
    /// moment wait for one sum.
    costs: Arc<tokio::sync::Mutex<Vec<CachedCost>>>,
}

struct CachedCost {
    key: CostKey,
    until: Instant,
    cost: DayCost,
}

/// What a sum is of: a new count has another number, a deletion takes the count away, and a day
/// in another time zone begins at another moment.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CostKey {
    tenant: TenantId,
    count: u64,
    from: DateTime<Utc>,
}

/// What the stores say; a part whose read failed is `None`.
#[derive(Clone, Default)]
struct Stored {
    /// Whether history is being imported or replayed.
    is_rebuilding: Option<bool>,
    quota: Option<Arc<[QuotaReading]>>,
}

impl Shared {
    fn stored(&self) -> Option<(Instant, Stored)> {
        let stored = self.stored.lock().unwrap_or_else(PoisonError::into_inner);
        stored.clone()
    }

    fn keep(&self, stored: Stored) {
        *self.stored.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((monotonic_now(), stored));
    }

    /// The cost of `key`, from `sum` unless it is kept.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the spawned sum must hold the guard until it publishes the cost"
    )]
    async fn cost(
        &self,
        key: CostKey,
        sum: impl Future<Output = DayCost> + Send + 'static,
    ) -> Option<DayCost> {
        let mut costs = Arc::clone(&self.costs).lock_owned().await;
        // The range ends at the time of the request. A call from a fast clock can enter
        // it without the count changing.
        let now = monotonic_now();
        costs.retain(|entry| entry.until > now);
        if let Some(entry) = costs.iter().find(|entry| entry.key == key) {
            return Some(entry.cost.clone());
        }
        // Only the sum outlives a caller. Cancelled waiters release their counts immediately.
        tokio::spawn(async move {
            let cost = sum.await;
            let entry = CachedCost {
                key,
                until: now + READ_AGAIN_AFTER,
                cost: cost.clone(),
            };
            costs.insert(0, entry);
            costs.truncate(COSTS_MAX);
            cost
        })
        .await
        .ok()
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "how old a read is counts in monotonic time"
)]
fn monotonic_now() -> Instant {
    Instant::now()
}

/// What the stores said at most [`READ_AGAIN_AFTER`] ago, or longer when they are slow to answer.
/// It waits [`WAIT_MAX`] at most.
async fn stored<R>(shared: &Shared, read: R) -> Stored
where
    R: Future<Output = ()> + Send + 'static,
{
    let age = || {
        shared
            .stored()
            .map(|(at, _)| monotonic_now().duration_since(at))
    };
    let previous = age();
    // Only the reader outlives the request. Don't queue a task for each terminal behind it.
    if previous.is_none_or(|age| age >= READ_AGAIN_AFTER)
        && let Ok(turn) = Arc::clone(&shared.reading).try_lock_owned()
        && age().is_none_or(|age| age >= READ_AGAIN_AFTER)
    {
        tokio::spawn(async move {
            let _turn = turn;
            read.await;
        });
    }
    if previous.is_none_or(|age| age >= WAIT_AFTER) {
        let _ = tokio::time::timeout(WAIT_MAX, shared.reading.lock()).await;
    }
    let Some((at, mut stored)) = shared.stored() else {
        return Stored::default();
    };
    // A dated quota can still be shown, but a stalled read can't vouch for the cost.
    if monotonic_now().duration_since(at) >= WAIT_AFTER {
        stored.is_rebuilding = None;
    }
    stored
}

/// Asks the stores what [`stored`] gives, unless that was just done.
async fn read_stored(app: Arc<App>, tenant: TenantId) {
    let shared = &app.status_line;
    let (is_rebuilding, quota) = tokio::join!(is_rebuilding(&app, tenant), read_quota(&app));
    let kept = |problem: &Problem| tracing::warn!(?problem, "a status line's read failed");
    let stored = Stored {
        is_rebuilding: is_rebuilding.inspect_err(kept).ok(),
        // An old reading says its age, so the last ones stand in.
        quota: quota
            .inspect_err(kept)
            .ok()
            .or_else(|| shared.stored()?.1.quota),
    };
    shared.keep(stored);
}

async fn is_rebuilding(app: &App, tenant: TenantId) -> Result<bool, Problem> {
    let (history, replays) = tokio::try_join!(read_history_import(app, tenant), async {
        let replays = app.stores.postgres.read_unfinished_replays();
        replays.await.map_err(Problem::internal)
    })?;
    Ok(history.is_importing || !replays.is_empty())
}

async fn read_quota(app: &App) -> Result<Arc<[QuotaReading]>, Problem> {
    let now = crate::link::now();
    let range = TimeRange::new(now - TimeDelta::days(READINGS_DAYS.into()), now)
        .map_err(Problem::internal)?;
    let readings = latest_readings(range);
    let readings = app.stores.clickhouse.fetch(&readings).await;
    let readings = readings.map_err(Problem::internal)?;
    Ok(readings.into_iter().map(QuotaReading::from).collect())
}

/// The cost of `counted`'s calls in `range`.
fn sum(counted: &Counted, range: TimeRange) -> DayCost {
    let sums = counted.table.sum_by(range.start()..range.end(), |cell| {
        let class = counted.classes.get(&cell.class);
        Some(class.map_or(BillingKind::Unknown.as_str(), |class| &class.billing_kind))
    });
    let mut total = Sum::default();
    for sum in sums.values() {
        total += *sum;
    }
    let paid = |kind: BillingKind| {
        let sum = sums.get(kind.as_str()).copied().unwrap_or_default();
        sum.cost.to_string()
    };
    let is_unknown = total.unpriced > 0 && total.cost.0 == 0;
    DayCost {
        cost_usd: (!is_unknown).then(|| total.cost.to_string()),
        billing: BilledCosts {
            metered: paid(BillingKind::Metered),
            overflow: paid(BillingKind::Overflow),
            included: paid(BillingKind::Included),
            unknown: paid(BillingKind::Unknown),
        },
        // Nothing says what a request that failed half-way cost.
        is_incomplete: total.unpriced > 0
            || counted
                .aborted
                .iter()
                .any(|(at, _)| (range.start_ns()..range.end_ns()).contains(at)),
    }
}

/// The cost of `range` in the latest count; `None` while there is none, as after a deletion.
async fn today(app: Arc<App>, tenant: TenantId, range: TimeRange) -> Option<(UsageRead, DayCost)> {
    let (counted, read) = UsageRead::start(&app, tenant, None).ok()?;
    let key = CostKey {
        tenant,
        count: read.number,
        from: range.start(),
    };
    let summed = run_off_workers(move || sum(&counted, range));
    Some((read, app.status_line.cost(key, summed).await?))
}

/// Reads what a status line shows: who waits, the day's cost and each login's quota.
///
/// The sessions are as of now and the cost is that of the latest count. What the stores are asked
/// beside that is shared by every caller for 5 seconds.
#[utoipa::path(
    get,
    path = "/api/v0/status-line",
    tag = "sessions",
    params(StatusLineParams),
    responses(
        (status = 200, description = "What is known of each part", body = StatusLine),
        (status = 400, description = "`from` isn't a time in the past", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The caller's tenant wasn't resolved", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn status_line(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(StatusLineParams { from }): Params<StatusLineParams>,
) -> Result<Json<StatusLine>, Problem> {
    let deadline = monotonic_now() + ANSWER_MAX;
    let tenant = app.reader_tenant(caller).await?;
    // At midnight the day is empty, which a range can't be.
    let end = crate::link::now() + TimeDelta::seconds(1);
    let range = TimeRange::new(from, end)?;
    let read = read_stored(Arc::clone(&app), tenant);
    let (stored, cost) = tokio::join!(
        stored(&app.status_line, read),
        tokio::time::timeout(WAIT_MAX, today(Arc::clone(&app), tenant, range))
    );
    // The last wait before the answer: a deletion on any server that ended by now ends the count.
    let today = async {
        let (read, mut cost) = cost.ok()??;
        let turn = CHECKS.acquire().await.ok()?;
        let checked = Arc::clone(&app);
        // On its own task, so a new connection that takes too long is there for the next caller.
        let check = tokio::spawn(async move {
            let _turn = turn;
            read.check(&checked).await
        });
        check.await.ok()?.ok()?;
        let counter = app.counters.get(tenant)?;
        let has_failed = app.running.iter().any(|key| {
            matches!(key, CursorKey::Scan { .. })
                && app.failures.get(&LoopKey::Cursor(key.clone())).is_some()
        });
        cost.is_incomplete |=
            stored.is_rebuilding.unwrap_or(true) || has_failed || counter.has_failed();
        Some(cost)
    };
    let today = tokio::time::timeout_at(deadline, today)
        .await
        .ok()
        .flatten();
    let (waiting, unseen_approvals) = SessionStateTable::now(&app, tenant, caller).waiting();
    Ok(Json(StatusLine {
        waiting,
        unseen_approvals,
        today,
        quota: stored.quota.map(|quota| quota.to_vec()),
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn at(hour: u32) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH + TimeDelta::hours(hour.into())
    }

    fn cost(usd: &str) -> DayCost {
        DayCost {
            cost_usd: Some(usd.into()),
            billing: BilledCosts {
                metered: usd.into(),
                overflow: "0".into(),
                included: "0".into(),
                unknown: "0".into(),
            },
            is_incomplete: false,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn callers_at_the_same_moment_share_a_sum_and_another_count_or_day_has_its_own() {
        let shared = Shared::default();
        let sums = Arc::new(AtomicUsize::new(0));
        let key = |count, hour| CostKey {
            tenant: TenantId::from_uuid(uuid::Uuid::nil()),
            count,
            from: at(hour),
        };
        let ask = async |key: CostKey| {
            let sums = Arc::clone(&sums);
            shared
                .cost(key, async move {
                    sums.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    cost(&sums.load(Ordering::Relaxed).to_string())
                })
                .await
                .expect("sum finished")
        };
        let all = tokio::join!(ask(key(1, 0)), ask(key(1, 0)), ask(key(1, 0)));
        assert_eq!(all, (cost("1"), cost("1"), cost("1")));
        assert_eq!(ask(key(1, 0)).await, cost("1"), "kept for the next");
        assert_eq!(ask(key(2, 0)).await, cost("2"), "a new count");
        assert_eq!(
            ask(key(2, 8)).await,
            cost("3"),
            "a day in another time zone"
        );
        assert_eq!(ask(key(2, 0)).await, cost("2"), "both are kept");
        // A call ahead of the server clock enters today's range without a new count.
        tokio::time::sleep(Duration::from_secs(5)).await;
        let next = tokio::join!(ask(key(2, 0)), ask(key(2, 0)));
        assert_eq!(next, (cost("4"), cost("4")));
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_caller_leaves_one_sum_for_the_rest() {
        let shared = Arc::new(Shared::default());
        let key = CostKey {
            tenant: TenantId::from_uuid(uuid::Uuid::nil()),
            count: 1,
            from: at(0),
        };
        let slow = shared.cost(key, async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            cost("1")
        });
        assert!(tokio::time::timeout(WAIT_MAX, slow).await.is_err());
        let mut others = tokio::task::JoinSet::new();
        for _ in 0..10 {
            let shared = Arc::clone(&shared);
            others.spawn(async move { shared.cost(key, async { cost("2") }).await });
        }
        while let Some(answer) = others.join_next().await {
            assert_eq!(answer.expect("caller finished"), Some(cost("1")));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_read_cannot_keep_reporting_a_finished_import() {
        let shared = Shared::default();
        shared.keep(Stored {
            is_rebuilding: Some(false),
            quota: None,
        });
        tokio::time::sleep(Duration::from_secs(61)).await;
        let stale = stored(&shared, std::future::pending()).await;
        assert_eq!(stale.is_rebuilding, None);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_waits_for_the_stores_only_when_it_has_nothing_recent() {
        let shared: &'static Shared = Box::leak(Box::default());
        let asked: &'static AtomicUsize = Box::leak(Box::default());
        // Every read finds the opposite of the one before, after `seconds`.
        let ask = |seconds| {
            stored(shared, async move {
                tokio::time::sleep(Duration::from_secs_f32(seconds)).await;
                let is_rebuilding = Some(asked.fetch_add(1, Ordering::Relaxed).is_multiple_of(2));
                shared.keep(Stored {
                    is_rebuilding,
                    quota: None,
                });
            })
        };
        let pass = |seconds| tokio::time::sleep(Duration::from_secs(seconds));
        assert_eq!(
            ask(0.5).await.is_rebuilding,
            None,
            "it doesn't wait for a slow read"
        );
        pass(1).await;
        assert_eq!(
            ask(0.).await.is_rebuilding,
            Some(true),
            "which goes on without it"
        );
        pass(5).await;
        assert_eq!(
            ask(0.).await.is_rebuilding,
            Some(true),
            "the next read runs behind it"
        );
        pass(1).await;
        assert_eq!(ask(0.).await.is_rebuilding, Some(false));
        assert_eq!(asked.load(Ordering::Relaxed), 2);
        pass(60).await;
        assert_eq!(
            ask(0.).await.is_rebuilding,
            Some(true),
            "it waits for a quick one"
        );
    }

    #[test]
    fn an_aborted_request_only_marks_its_own_day_incomplete() {
        let start = at(0);
        let mut counted = crate::api::usage_total::tests::history(start);
        let day = TimeRange::new(start, at(24)).expect("a day");
        counted.aborted = Arc::new(vec![(day.end_ns(), String::new())]);
        assert!(!sum(&counted, day).is_incomplete);
        counted.aborted = Arc::new(vec![(day.start_ns(), String::new())]);
        assert!(sum(&counted, day).is_incomplete);
    }

    #[test]
    fn a_days_cost_is_split_by_how_it_is_paid() {
        let start = at(0);
        let counted = crate::api::usage_total::tests::history(start);
        // The first session's calls are included in a plan and nothing says how the second's are
        // paid. Each makes one call every 977 s.
        let of = |seconds| {
            let range = TimeRange::new(start, start + TimeDelta::seconds(seconds));
            sum(&counted, range.expect("a range"))
        };
        let DayCost {
            cost_usd, billing, ..
        } = of(1);
        assert_eq!(billing.included, billing.unknown);
        assert_eq!(billing.metered, "0.000000000000000");
        assert_eq!(cost_usd.as_deref(), Some("8.000302800000000"));
        assert_eq!(billing.included, "4.000151400000000");
    }
}
