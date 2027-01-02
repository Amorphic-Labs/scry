//! `POST /api/v0/monitors/backtest`: when a draft monitor would have fired over the recent past,
//! from its own runs replayed by the runner's code, with nothing written.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::runner::backtest::{
    BACKTEST_BYTES_MAX, BACKTEST_SPAN_SECONDS_MAX, BACKTEST_START_DEADLINE, BACKTEST_SWAP_WAIT_MAX,
    Backtest, BacktestError, backtest, grouped_digits,
};
use super::runner::now;
use super::{Alert, MonitorRun, NewMonitor, parsed_new_monitor, source};
use crate::api::Params;
use crate::caller::Caller;
use crate::problem::FieldError;
use crate::{App, Problem};

/// What a backtest of a draft monitor replayed. Live session state requirements
/// are ignored because historical process state is unavailable.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MonitorBacktest {
    /// Each run of the monitor's own schedule over the span, oldest first, as the runs list shows
    /// a run. A run's `ran_at` is its due time, since it never ran then.
    runs: Vec<MonitorRun>,
    /// Each alert episode the runs opened, oldest first, as the alerts list shows one: resolved,
    /// or firing or pending at the last run. Their ids name no stored alert, and since the draft
    /// has no id yet, `monitor_id` is the nil UUID, which `subject` and `fingerprint` name too.
    alerts: Vec<Alert>,
    /// The span it replayed, ending at its last run, in seconds: its runs times the monitor's
    /// period.
    span_seconds: u32,
    /// What its runs read, summed from ClickHouse's reports.
    #[schema(maximum = 9_007_199_254_740_991_u64)]
    bytes_read: u64,
    /// How long it took, in milliseconds.
    #[schema(maximum = 9_007_199_254_740_991_u64)]
    elapsed_ms: u64,
    /// How long its newest run, which reads first, took from when it held the monitor runs' lock,
    /// in milliseconds with a fraction: the time a span's estimate counts for each of its runs. It
    /// includes the run's wait for a reader turn, though not its wait for a replay's swap.
    probe_elapsed_ms: f64,
    /// What its newest run read, from ClickHouse's report, in bytes; 0 when that run's query
    /// failed or reported nothing: the read a span's estimate counts for each of its runs.
    #[schema(maximum = 9_007_199_254_740_991_u64)]
    probe_bytes_read: u64,
    /// The time budget, in milliseconds: a span whose runs, at `probe_elapsed_ms` each, would
    /// take longer is refused, as is one whose last run hasn't started this long after the
    /// request began.
    #[schema(maximum = 9_007_199_254_740_991_u64)]
    time_budget_ms: u64,
    /// The read budget, in bytes: a span whose runs, at `probe_bytes_read` each, would read more
    /// is refused, as is one whose runs read this much before its last run.
    #[schema(maximum = 9_007_199_254_740_991_u64)]
    read_budget_bytes: u64,
}

/// The span a backtest replays.
#[derive(Clone, Copy, Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct BacktestParams {
    /// The span to replay, ending now, in seconds: at least the monitor's period and at most 7
    /// days, replayed as the whole periods it holds. Absent, the monitor's own period, so one
    /// run.
    #[param(minimum = 1, maximum = 604_800)]
    span_seconds: Option<u32>,
}

/// Replays every run of a draft monitor's own schedule over the recent past and answers when it
/// would have fired. Nothing is written: no alert, run or kept match row. Its runs fall on whole
/// periods since the Unix epoch, while a saved monitor's keep the phase of its last change, which
/// a draft doesn't have yet, so a live run can fall up to one period off a backtest's over the
/// same rows. It reads the data as stored now, one run's query at a time, the newest first, and
/// refuses a span shorter than the period, one whose runs, at that run's measured time and read,
/// would pass a minute or 8 GiB, and one whose answer, its runs and the alert episodes they open,
/// passes 64 MiB, never answering with part of the span. One backtest runs at a time; another meanwhile answers busy, as does one
/// whose run waits 20 s for a replay's swap to finish.
#[utoipa::path(
    post,
    path = "/api/v0/monitors/backtest",
    tag = "monitors",
    params(BacktestParams),
    request_body = NewMonitor,
    responses(
        (status = 200, description = "What the backtest replayed", body = MonitorBacktest),
        (status = 422, description = "The body doesn't parse, a field is refused, such as an unknown metric, or the span is shorter than the monitor's period or replaying it whole would pass the time, read or answer budget", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The caller's tenant couldn't be resolved or checked", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Another backtest is running, a replay is swapping rows in, or ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn backtest_monitor(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(params): Params<BacktestParams>,
    body: Result<Json<NewMonitor>, JsonRejection>,
) -> Result<axum::response::Response, Problem> {
    let started = monotonic_now();
    let monitor = parsed_new_monitor(Uuid::nil(), body, &app.registry, now())?;
    let span_seconds = params.span_seconds.unwrap_or(monitor.every_seconds);
    if span_seconds > BACKTEST_SPAN_SECONDS_MAX {
        return Err(span_refused(format!(
            "must be at most {} days",
            BACKTEST_SPAN_SECONDS_MAX / (24 * 60 * 60)
        )));
    }
    // A span shorter than the period holds no run of the monitor's schedule.
    if span_seconds < monitor.every_seconds {
        return Err(span_refused(format!(
            "must be at least the monitor's period of {} seconds",
            grouped_digits(&monitor.every_seconds)
        )));
    }
    let run_count = span_seconds / monitor.every_seconds;
    let source =
        source(&monitor.query, &monitor.group_by, &app.registry).map_err(Problem::validation)?;
    let tenant = app.reader_tenant(caller).await?;
    // By the start deadline, the running backtest has started its last run.
    let Ok(_gate) = app.backtests.try_acquire() else {
        return Err(Problem::busy(
            "another backtest is running".to_owned(),
            BACKTEST_START_DEADLINE,
        ));
    };
    let Backtest {
        runs,
        alerts,
        bytes_read,
        probe_elapsed,
        probe_bytes_read,
    } = backtest(&app, &monitor, &source, tenant, now(), run_count, || {
        started.elapsed()
    })
    .await
    .map_err(|err| match err {
        BacktestError::SpanUnfit(unfit) => span_refused(unfit.to_string()),
        BacktestError::SwapWaitTimedOut => Problem::busy(err.to_string(), BACKTEST_SWAP_WAIT_MAX),
    })?;
    let answer = MonitorBacktest {
        span_seconds: run_count * monitor.every_seconds,
        runs,
        alerts,
        bytes_read,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        probe_elapsed_ms: fractional_ms(probe_elapsed),
        probe_bytes_read,
        time_budget_ms: u64::try_from(BACKTEST_START_DEADLINE.as_millis())
            .expect("a minute's milliseconds fit a u64"),
        read_budget_bytes: BACKTEST_BYTES_MAX,
    };
    crate::metrics::counted::json(&app, source.usage(), answer).await
}

/// A refusal of the span, saying why.
fn span_refused(message: String) -> Problem {
    Problem::validation(vec![FieldError {
        field: "/span_seconds".to_owned(),
        message,
    }])
}

/// `duration` in milliseconds, keeping the fraction of a millisecond.
fn fractional_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// When the request began, on the monotonic clock its time budget counts from.
#[expect(
    clippy::disallowed_methods,
    reason = "a backtest's time budget counts from its own request"
)]
fn monotonic_now() -> Instant {
    Instant::now()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::fractional_ms;

    #[test]
    fn a_probes_time_keeps_its_fraction_of_a_millisecond() {
        let cases = [(0, 0.0), (500, 0.5), (5_500, 5.5), (60_000_000, 60_000.0)];
        for (micros, ms) in cases {
            let answered = fractional_ms(Duration::from_micros(micros));
            assert!((answered - ms).abs() < 1e-9, "{micros} µs as {answered} ms");
        }
    }
}
