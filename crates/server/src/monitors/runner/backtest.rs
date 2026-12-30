//! A monitor's own runs replayed over the recent past, judged by the runner's own code, with the
//! alerts and earlier runs kept in memory and nothing written.

use std::collections::VecDeque;
use std::mem;
use std::time::Duration;

use chrono::{DateTime, DurationRound as _, TimeDelta, Utc};
use scry_query::TimeRange;
use scry_schema::TenantId;
use scry_store::PostgresError;
use scry_store::server::monitors::MonitorRunLock;
use serde::Serialize;
use tokio::time::timeout;
use uuid::Builder;

use super::{
    EarlierRuns, Judgement, KeyedRows, QueryAnswer, QueryError, RUN_LIMITS, Ran, Transition,
    firing_alert_ids, keyed_rows, query_answer, run_range, transitions, while_held,
};
use crate::App;
use crate::metrics::MetricUnit;
use crate::monitors::{Alert, Group, Monitor, MonitorRun, RunStatus, Source, StoredAlert};

/// The longest span a backtest replays: the run log's 7 days.
pub(in crate::monitors) const BACKTEST_SPAN_SECONDS_MAX: u32 = 7 * 24 * 60 * 60;

/// The most a backtest's runs read, summed from each answer's reported `bytes_read`.
pub(in crate::monitors) const BACKTEST_BYTES_MAX: u64 = 8 << 30;

/// The most a backtest keeps for its answer, summed as each judged run's JSON bytes and each alert
/// episode's as the answer holds it: it bounds the server's memory and the answer, which long group
/// keys, many crossing groups or many firing alerts over many runs would otherwise take into
/// gigabytes.
pub(in crate::monitors) const BACKTEST_ANSWER_BYTES_MAX: usize = 64 << 20;

/// How long into a backtest a run may still start. A run can take a replay's swap's 20 s wait, the
/// reader turn's 60 s wait and its own 30 s limit, so the answer comes within 170 s, inside the web
/// client's 180 s timeout.
pub(in crate::monitors) const BACKTEST_START_DEADLINE: Duration = Duration::from_secs(60);

/// The longest a backtest's run waits for a replay's swap to release the monitor runs' lock; a
/// live run waits with no limit, so a backtest that waits longer answers busy rather than judge
/// the run otherwise.
pub(in crate::monitors) const BACKTEST_SWAP_WAIT_MAX: Duration = Duration::from_secs(20);

/// Why a backtest answers nothing.
#[derive(Debug, thiserror::Error)]
pub(in crate::monitors) enum BacktestError {
    /// Replaying the whole span would pass a budget.
    #[error(transparent)]
    SpanUnfit(#[from] SpanUnfitError),
    /// A run waited [`BACKTEST_SWAP_WAIT_MAX`] for a replay's swap.
    #[error("a replay is swapping rows in")]
    SwapWaitTimedOut,
}

/// Why a backtest refuses its span: replaying every run in it would pass a budget, and a backtest
/// never answers with part of its span.
#[derive(Debug, thiserror::Error)]
pub(in crate::monitors) enum SpanUnfitError {
    /// Its runs, at the newest run's measured time each, would pass [`BACKTEST_START_DEADLINE`].
    #[error(
        "needs {} runs, about {} s at this monitor's measured rate, past the {} s budget",
        grouped_digits(.run_count),
        grouped_digits(.seconds),
        BACKTEST_START_DEADLINE.as_secs()
    )]
    TimeEstimate { run_count: u32, seconds: u128 },
    /// Its runs, at the newest run's measured read each, would pass [`BACKTEST_BYTES_MAX`].
    #[error(
        "needs {} runs, about {} GiB read at this monitor's measured rate, past the {} GiB budget",
        grouped_digits(.run_count),
        grouped_digits(.gib),
        BACKTEST_BYTES_MAX >> 30
    )]
    ReadEstimate { run_count: u32, gib: u64 },
    /// [`BACKTEST_START_DEADLINE`] passed before its last run started.
    #[error(
        "needs {} runs and passed the {} s budget after {} of them",
        grouped_digits(.run_count),
        BACKTEST_START_DEADLINE.as_secs(),
        grouped_digits(.replayed_count)
    )]
    TimeSpent { run_count: u32, replayed_count: u32 },
    /// Its runs had read [`BACKTEST_BYTES_MAX`] before its last one.
    #[error(
        "needs {} runs and read the {} GiB budget after {} of them",
        grouped_digits(.run_count),
        BACKTEST_BYTES_MAX >> 30,
        grouped_digits(.replayed_count)
    )]
    ReadSpent { run_count: u32, replayed_count: u32 },
    /// Its runs and the episodes the answer holds passed [`BACKTEST_ANSWER_BYTES_MAX`].
    #[error(
        "needs {} runs and its answer passed the {} MiB budget after {} of them",
        grouped_digits(.run_count),
        BACKTEST_ANSWER_BYTES_MAX >> 20,
        grouped_digits(.replayed_count)
    )]
    AnswerSpent { run_count: u32, replayed_count: u32 },
}

/// `count`'s digits in groups of three, as the editor shows a count: 10080 as "10,080".
pub(in crate::monitors) fn grouped_digits(count: &impl ToString) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// What a backtest replayed.
#[derive(Debug)]
pub(in crate::monitors) struct Backtest {
    /// Each replayed run, oldest first.
    pub(in crate::monitors) runs: Vec<MonitorRun>,
    /// Each alert episode the runs opened, oldest first, as the answer holds it: resolved, firing
    /// or pending at the end.
    pub(in crate::monitors) alerts: Vec<Alert>,
    /// What its runs read, summed from each answer's reported `bytes_read`.
    pub(in crate::monitors) bytes_read: u64,
    /// How long its newest run took from when it held the monitor runs' lock: the time the span's
    /// estimate counts for each of its runs.
    pub(in crate::monitors) probe_elapsed: Duration,
    /// What its newest run read, from its answer's reported `bytes_read`, 0 for a failed query or
    /// no report: the read the span's estimate counts for each of its runs.
    pub(in crate::monitors) probe_bytes_read: u64,
}

/// Replays `monitor`'s last `run_count` runs due by `end`, at its own period and on whole periods
/// since the Unix epoch, reading `source` as `tenant` one run at a time. Each run reads its range
/// as the runner's would, waiting while a replay swaps a session's rows in, and its answer goes
/// through `keyed_rows`, `Judgement::of` and `transitions`; the earlier runs a trigger counts are
/// this backtest's own. A run whose query fails, or whose rows don't fit, leaves the alerts as
/// they are, as a live run does.
///
/// The newest run reads first, and its time from when it holds the monitor runs' lock and its
/// read, times the span's runs, refuse a span past a budget before any other run reads; its answer
/// is then the last run's. A span the estimate let through is still refused if the read budget is
/// reached, or `elapsed`, the time since the request began, passes the start deadline, before its
/// last run, or once its runs and the episodes the answer holds pass the answer budget. A run that
/// waits [`BACKTEST_SWAP_WAIT_MAX`] for a replay's swap ends the backtest with
/// [`BacktestError::SwapWaitTimedOut`].
pub(in crate::monitors) async fn backtest(
    app: &App,
    monitor: &Monitor,
    source: &Source<'_>,
    tenant: TenantId,
    end: DateTime<Utc>,
    run_count: u32,
    elapsed: impl Fn() -> Duration,
) -> Result<Backtest, BacktestError> {
    let every = TimeDelta::seconds(i64::from(monitor.every_seconds));
    let last_due = end
        .duration_trunc(every)
        .expect("a monitor's period divides time");

    // The newest run reads first, and its time and read estimate the span's. It is timed from
    // when it holds the monitor runs' lock, so a wait for a replay's swap counts only against the
    // start deadline.
    let newest_range = run_range(monitor.range_seconds, monitor.delay_seconds, last_due)
        .expect("a saveable monitor's range is at least a second");
    let lock = hold_run_lock(app).await?;
    let probe_started = elapsed();
    if probe_started >= BACKTEST_START_DEADLINE {
        // Dropping the lock releases it.
        return Err(SpanUnfitError::TimeSpent {
            run_count,
            replayed_count: 0,
        }
        .into());
    }
    let newest = read_held(app, monitor, source, tenant, newest_range, lock).await;
    let probe_elapsed = elapsed().saturating_sub(probe_started);
    let probe_bytes_read = bytes_of(&newest);
    let time_needed = probe_elapsed.saturating_mul(run_count);
    if time_needed > BACKTEST_START_DEADLINE {
        return Err(SpanUnfitError::TimeEstimate {
            run_count,
            seconds: time_needed.as_millis().div_ceil(1000),
        }
        .into());
    }
    let read_needed = probe_bytes_read.saturating_mul(u64::from(run_count));
    if read_needed > BACKTEST_BYTES_MAX {
        return Err(SpanUnfitError::ReadEstimate {
            run_count,
            gib: read_needed.div_ceil(1 << 30),
        }
        .into());
    }

    // The rest read oldest first, and every run is judged in its order.
    let mut replayed = Vec::with_capacity(usize::try_from(run_count).expect("a u32 fits a usize"));
    let mut alerts = BacktestAlerts::new(monitor, source.unit());
    let mut bytes_read = probe_bytes_read;
    let mut newest = Some((newest_range, newest));
    for runs_after in (0..run_count).rev() {
        let due =
            last_due - TimeDelta::seconds(i64::from(monitor.every_seconds) * i64::from(runs_after));
        // The runs read before this one, the newest first, and judged once this one is.
        let replayed_count = run_count - runs_after;
        let (range, answer) = if runs_after == 0 {
            newest.take().expect("the newest run reads first")
        } else {
            if elapsed() >= BACKTEST_START_DEADLINE {
                return Err(SpanUnfitError::TimeSpent {
                    run_count,
                    replayed_count,
                }
                .into());
            }
            if bytes_read >= BACKTEST_BYTES_MAX {
                return Err(SpanUnfitError::ReadSpent {
                    run_count,
                    replayed_count,
                }
                .into());
            }
            let range = run_range(monitor.range_seconds, monitor.delay_seconds, due)
                .expect("a saveable monitor's range is at least a second");
            let lock = hold_run_lock(app).await?;
            let answer = read_held(app, monitor, source, tenant, range, lock).await;
            bytes_read += bytes_of(&answer);
            (range, answer)
        };
        let run = alerts.judge(due, range, answer);
        if alerts.answer_bytes > BACKTEST_ANSWER_BYTES_MAX {
            return Err(SpanUnfitError::AnswerSpent {
                run_count,
                replayed_count,
            }
            .into());
        }
        replayed.push(run);
    }
    Ok(Backtest {
        runs: replayed,
        alerts: alerts.into_alerts(),
        bytes_read,
        probe_elapsed,
        probe_bytes_read,
    })
}

/// A backtest's alerts and the earlier runs its trigger counts, as each run moves them.
#[derive(Debug)]
struct BacktestAlerts<'a> {
    monitor: &'a Monitor,
    /// What the monitor's query counts.
    unit: Option<MetricUnit>,
    open: Vec<StoredAlert>,
    resolved: Vec<StoredAlert>,
    /// The newest judged runs, up to the `trigger_from_runs - 1` a trigger counts.
    judged: VecDeque<JudgedRun>,
    earlier_kept: usize,
    next_alert: u128,
    /// Each judged run's JSON bytes and each alert episode's as the answer holds it.
    answer_bytes: usize,
}

impl<'a> BacktestAlerts<'a> {
    fn new(monitor: &'a Monitor, unit: Option<MetricUnit>) -> Self {
        let earlier_kept = usize::try_from(monitor.trigger_from_runs - 1).expect("at most 11");
        Self {
            monitor,
            unit,
            open: Vec::new(),
            resolved: Vec::new(),
            judged: VecDeque::with_capacity(earlier_kept),
            earlier_kept,
            next_alert: 0,
            answer_bytes: 0,
        }
    }

    /// Judges the run due at `due`, which read `range` and whose query answered `answer`, as the
    /// runner judges it, and moves the alerts with it. Its `ran_at` is `due`, since it never ran
    /// then.
    fn judge(
        &mut self,
        due: DateTime<Utc>,
        range: TimeRange,
        answer: Result<QueryAnswer, QueryError>,
    ) -> MonitorRun {
        let run = self.ran(due, answer).into_monitor_run(range);
        self.answer_bytes += json_len(&run);
        run
    }

    /// What the run due at `due`, whose query answered `answer`, found, as the runner records it.
    fn ran(&mut self, due: DateTime<Utc>, answer: Result<QueryAnswer, QueryError>) -> Ran {
        let monitor = self.monitor;
        let answer = match answer {
            Ok(answer) => answer,
            Err(err) => {
                let status = RunStatus::QueryFailed {
                    error: err.message(),
                };
                return Ran::unjudged(due, status, &self.open, None);
            }
        };
        let KeyedRows { groups, .. } = match keyed_rows(monitor, &answer) {
            Ok(keyed) => keyed,
            Err(err) => {
                let status = RunStatus::RowsUnfit {
                    error: err.to_string(),
                };
                return Ran::unjudged(due, status, &self.open, answer.read);
            }
        };
        let groups_returned = groups.len();
        let judgement = Judgement::of(monitor, groups, self.earlier_runs());
        for moved in transitions(monitor, &judgement, mem::take(&mut self.open)) {
            self.apply(moved, due);
        }
        let crossing = judgement.crossing();
        if self.earlier_kept > 0 {
            if self.judged.len() == self.earlier_kept {
                self.judged.pop_front();
            }
            self.judged.push_back(JudgedRun {
                crossing: crossing.iter().map(|c| c.group.clone()).collect(),
                is_empty: groups_returned == 0,
            });
        }
        Ran {
            scheduled_at: due,
            status: RunStatus::Ok,
            groups_returned,
            crossing,
            alert_ids: firing_alert_ids(&self.open),
            read: answer.read,
        }
    }

    /// What the judged runs before this one, the trigger's earlier ones, found.
    fn earlier_runs(&self) -> EarlierRuns {
        let mut earlier = EarlierRuns::default();
        for run in &self.judged {
            earlier.count(run.is_empty, run.crossing.iter().cloned());
        }
        earlier
    }

    /// Makes `moved` in memory at the run due at `due`, as the runner's writes would: an alert
    /// still open goes back to the open ones, a resolved one to the resolved, a dropped one
    /// nowhere. A new alert takes the next of this backtest's own ids, which name no stored alert.
    fn apply(&mut self, moved: Transition, due: DateTime<Utc>) {
        match moved {
            Transition::Hold {
                mut alert,
                value,
                severity,
                is_firing_now,
            } => {
                let held_bytes = self.episode_bytes(&alert);
                alert.value = value;
                alert.severity = severity;
                if is_firing_now {
                    alert.fired_at = Some(due);
                }
                self.answer_bytes += self.episode_bytes(&alert);
                self.answer_bytes -= held_bytes;
                self.open.push(alert);
            }
            Transition::Resolve(mut alert) => {
                let held_bytes = self.episode_bytes(&alert);
                alert.resolved_at = Some(due);
                self.answer_bytes += self.episode_bytes(&alert);
                self.answer_bytes -= held_bytes;
                self.resolved.push(alert);
            }
            Transition::Drop(alert) => self.answer_bytes -= self.episode_bytes(&alert),
            Transition::Keep(alert) => self.open.push(alert),
            Transition::Open {
                target,
                value,
                severity,
                is_firing_now,
            } => {
                self.next_alert += 1;
                let alert = StoredAlert {
                    // A custom (version 8) id from the backtest's own count: valid, and never a
                    // stored alert's, which are version 4.
                    alert_id: Builder::from_custom_bytes(self.next_alert.to_be_bytes()).into_uuid(),
                    monitor_id: self.monitor.id,
                    target,
                    severity,
                    pending_since: due,
                    fired_at: is_firing_now.then_some(due),
                    resolved_at: None,
                    value,
                };
                self.answer_bytes += self.episode_bytes(&alert);
                self.open.push(alert);
            }
        }
    }

    /// `alert`'s JSON bytes as the answer holds the episode.
    fn episode_bytes(&self, alert: &StoredAlert) -> usize {
        // `state` takes the alert by value, so each transition measures its episode on a copy,
        // once as it opens or goes and twice as it holds or resolves.
        json_len(&answer_alert(self.monitor, self.unit, alert.clone()))
    }

    /// Each episode the runs opened, oldest first, as the answer holds it: resolved, firing or
    /// pending.
    fn into_alerts(self) -> Vec<Alert> {
        let mut alerts = self.resolved;
        alerts.extend(self.open);
        alerts.sort_by_key(|alert| (alert.pending_since, alert.alert_id));
        alerts
            .into_iter()
            .map(|alert| answer_alert(self.monitor, self.unit, alert))
            .collect()
    }
}

/// `alert`, an episode of `monitor`, whose query counts `unit`, as the answer holds it.
fn answer_alert(monitor: &Monitor, unit: Option<MetricUnit>, alert: StoredAlert) -> Alert {
    Alert::of(monitor, alert.state(unit))
}

impl Ran {
    /// The run, which read `range`, as the runs list shows a run, with `ran_at` its due time.
    fn into_monitor_run(self, range: TimeRange) -> MonitorRun {
        let Self {
            scheduled_at,
            status,
            groups_returned,
            crossing,
            alert_ids,
            read,
        } = self;
        MonitorRun {
            scheduled_at,
            ran_at: scheduled_at,
            range_start: range.start(),
            range_end: range.end(),
            status,
            groups_returned: u32::try_from(groups_returned).unwrap_or(u32::MAX),
            crossing,
            alert_ids,
            read: read.map(Into::into),
        }
    }
}

/// The monitor runs' lock, held as a live run holds it for its reads, once no replay swaps a
/// session's rows in; [`BacktestError::SwapWaitTimedOut`] when a swap holds it past
/// [`BACKTEST_SWAP_WAIT_MAX`].
async fn hold_run_lock(app: &App) -> Result<Result<MonitorRunLock, PostgresError>, BacktestError> {
    timeout(
        BACKTEST_SWAP_WAIT_MAX,
        app.stores.postgres.lock_monitor_run(),
    )
    .await
    .map_err(|_| BacktestError::SwapWaitTimedOut)
}

/// What a run of `monitor` reads over `range`, as the runner's run would, while it holds `lock`.
async fn read_held(
    app: &App,
    monitor: &Monitor,
    source: &Source<'_>,
    tenant: TenantId,
    range: TimeRange,
    lock: Result<MonitorRunLock, PostgresError>,
) -> Result<QueryAnswer, QueryError> {
    match lock {
        Ok(lock) => {
            let read = query_answer(app, source, tenant, range, RUN_LIMITS);
            while_held(lock, monitor.id, read).await
        }
        // As a live run whose lock fails, a failed run.
        Err(err) => Err(QueryError::WaitForSwap(err)),
    }
}

/// What `answer` read, as ClickHouse reported it; 0 for a failed query or no report.
fn bytes_of(answer: &Result<QueryAnswer, QueryError>) -> u64 {
    answer
        .as_ref()
        .ok()
        .and_then(|answer| answer.read)
        .map_or(0, |read| read.bytes_read)
}

/// `value`'s length as JSON, as the answer holds it.
fn json_len(value: &impl Serialize) -> usize {
    serde_json::to_vec(value)
        .expect("a run or an alert serializes")
        .len()
}

/// What one judged run found, as a later run's trigger counts it.
#[derive(Debug)]
struct JudgedRun {
    crossing: Vec<Group>,
    is_empty: bool,
}

#[cfg(test)]
mod tests {
    use super::{SpanUnfitError, grouped_digits};

    #[test]
    fn a_refusal_groups_its_counts_in_thousands() {
        let refusal = SpanUnfitError::TimeEstimate {
            run_count: 10_080,
            seconds: 302_400,
        };
        assert_eq!(
            refusal.to_string(),
            "needs 10,080 runs, about 302,400 s at this monitor's measured rate, past the 60 s \
             budget"
        );
        let counts = [0_u64, 999, 1_000, 60_480, 1_234_567];
        assert_eq!(
            counts.map(|count| grouped_digits(&count)),
            ["0", "999", "1,000", "60,480", "1,234,567"]
        );
    }
}
