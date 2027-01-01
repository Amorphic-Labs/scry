//! A backtest's replay against the live runner's runs over the same rows, its budgets, and the
//! API's refusals and busy answer. The tests that call `backtest` give it an end and a clock of
//! their own, so no run's time depends on the wall clock.

use std::cell::Cell;
use std::collections::BTreeMap;

use scry_query::CompiledQuery;
use serde::Serialize;

use super::*;
use crate::monitors::runner::backtest::{
    BACKTEST_ANSWER_BYTES_MAX, BACKTEST_START_DEADLINE, BACKTEST_SWAP_WAIT_MAX, Backtest,
    BacktestError, SpanUnfitError, backtest,
};
use crate::monitors::{
    ALERT_COLUMNS, AlertState, CrossingGroup, MonitorRun, RunStatus, StoredAlert,
};

/// `monitor` as the editor sends it, ready to replay.
fn draft(monitor: Value) -> Monitor {
    let new: NewMonitor = serde_json::from_value(monitor).expect("a monitor's body");
    Monitor::created(Uuid::nil(), new)
}

/// The instant `seconds` after minute `n`.
fn minutes_and(n: i64, seconds: i64) -> DateTime<Utc> {
    minutes(n) + TimeDelta::seconds(seconds)
}

/// Two minutes before now on the wall clock: inside the newest run's range of a backtest the API
/// ends now, for a monitor that reads the last 10 minutes every minute.
fn recently() -> DateTime<Utc> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the API's backtest ends at the wall clock"
    )]
    let now = Utc::now();
    now - TimeDelta::minutes(2)
}

/// `backtest` of `monitor`'s last `run_count` runs due by `end`, as the setup's tenant, on a clock
/// that never moves, so only the read and answer budgets can refuse it.
async fn backtested(
    setup: &Setup,
    monitor: &Monitor,
    end: DateTime<Utc>,
    run_count: u32,
) -> Result<Backtest, BacktestError> {
    let source = source(&monitor.query, &monitor.group_by, &setup.app.registry).expect("compiles");
    backtest(
        &setup.app,
        monitor,
        &source,
        setup.tenant,
        end,
        run_count,
        || Duration::ZERO,
    )
    .await
}

/// One change of an alert: its firing or its resolution, at an RFC 3339 time, of its group as JSON
/// (null for no data). Ordered by time, then kind.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct AlertChange {
    at: String,
    kind: &'static str,
    group: String,
}

impl AlertChange {
    /// A change of `kind` to `group` at `at`.
    fn new(kind: &'static str, group: &Value, at: &Value) -> Self {
        Self {
            at: at.as_str().expect("a time").to_owned(),
            kind,
            group: group.to_string(),
        }
    }

    /// The changes an alert's `state` stands for: a firing alert's firing, and a resolved one's
    /// firing and resolution.
    fn of(state: &Value) -> Vec<Self> {
        let group = &state["target"]["group"];
        let firing = || Self::new("firing", group, &state["fired_at"]);
        match state["kind"].as_str() {
            Some("firing") => vec![firing()],
            Some("resolved") => vec![
                firing(),
                Self::new("resolved", group, &state["resolved_at"]),
            ],
            _ => Vec::new(),
        }
    }
}

/// Every alert change a backtest's alerts stand for, in time order.
fn backtest_changes(backtest: &Backtest) -> Vec<AlertChange> {
    let mut changes: Vec<_> = backtest
        .alerts
        .iter()
        .flat_map(|alert| AlertChange::of(&serde_json::to_value(&alert.state).expect("serializes")))
        .collect();
    changes.sort();
    changes
}

/// What a run found, as a backtest and the live runner both record it; their alert ids differ, so
/// only the firing alerts' count is kept.
#[derive(Debug, PartialEq)]
struct Finding {
    scheduled_at: DateTime<Utc>,
    status: RunStatus,
    groups_returned: u32,
    crossing: Vec<CrossingGroup>,
    firing: usize,
}

/// What each of `runs` found, oldest first.
fn findings(runs: Vec<MonitorRun>) -> Vec<Finding> {
    let mut findings: Vec<_> = runs
        .into_iter()
        .map(|run| Finding {
            scheduled_at: run.scheduled_at,
            status: run.status,
            groups_returned: run.groups_returned,
            crossing: run.crossing,
            firing: run.alert_ids.len(),
        })
        .collect();
    findings.sort_by_key(|finding| finding.scheduled_at);
    findings
}

/// The runs of `monitor_id` the live runner logged, as the runs list shows them.
async fn live_runs(setup: &Setup, monitor_id: &str) -> Vec<MonitorRun> {
    let uri = format!("/api/v0/monitors/{monitor_id}/runs");
    let (status, _, body) = send(&setup.app, Method::GET, &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_value(body["runs"].clone()).expect("runs")
}

/// Every alert episode of `monitor`, saved as `monitor_id`, that the live runner kept, as its state.
async fn live_alerts(setup: &Setup, monitor: &Monitor, monitor_id: &str) -> Vec<AlertState> {
    let unit = source(&monitor.query, &monitor.group_by, &setup.app.registry)
        .expect("compiles")
        .unit();
    let alerts: CompiledQuery<StoredAlert> =
        CompiledQuery::new(format!("SELECT {ALERT_COLUMNS} FROM alerts"), Vec::new());
    let stored = setup
        .app
        .stores
        .postgres
        .fetch(setup.tenant, &alerts)
        .await
        .expect("reads the alerts");
    stored
        .into_iter()
        .filter(|alert| alert.monitor_id.to_string() == monitor_id)
        .map(|alert| alert.state(unit))
        .collect()
}

/// `states` as JSON without their ids, which a backtest draws for itself, in a fixed order.
fn episodes(states: Vec<AlertState>) -> Vec<Value> {
    let mut episodes: Vec<_> = states
        .into_iter()
        .map(|state| {
            let mut episode = serde_json::to_value(state).expect("serializes");
            episode
                .as_object_mut()
                .expect("a state is an object")
                .remove("alert_id");
            episode
        })
        .collect();
    episodes.sort_by_key(Value::to_string);
    episodes
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_backtest_fires_and_resolves_where_the_live_runner_does() {
    let setup = Setup::new().await;

    // Crossing: 3 calls a run reads at minute 1 and 4 at minute 3, 2 of the last 3 runs firing it.
    // Claude's calls cross at minutes 1 and 5 alone, so its first pending alert is dropped at
    // minute 4, and its second is kept pending at minute 6.
    let mut crossing = calls_monitor("Calls", &setup.model);
    crossing["range_seconds"] = json!(60);
    crossing["trigger_after_runs"] = json!(2);
    crossing["trigger_from_runs"] = json!(3);
    // No data: another model's calls, none until a run at minute 5 reads one.
    let quiet_model = model();
    let mut no_data = calls_monitor("Quiet", &quiet_model);
    no_data["range_seconds"] = json!(60);
    no_data["on_no_data"] = json!("alert");
    no_data["trigger_after_runs"] = json!(2);
    no_data["trigger_from_runs"] = json!(2);
    let crossing_id = create(&setup.app, crossing.clone()).await;
    let no_data_id = create(&setup.app, no_data.clone()).await;
    setup.date_changes().await;
    setup.calls(CODEX, 3, minutes_and(0, 30)).await;
    setup.calls(CLAUDE, 3, minutes_and(0, 30)).await;
    setup.calls(CODEX, 4, minutes_and(2, 30)).await;
    setup.calls(CLAUDE, 3, minutes_and(4, 30)).await;
    insert_calls(
        &setup.database,
        setup.tenant,
        &quiet_model,
        CODEX,
        1,
        minutes_and(4, 30),
    )
    .await;
    // Another tenant's calls of the same model, which neither the runner nor a backtest reads.
    let other = TenantId::from_uuid(Uuid::from_u128(random()));
    insert_calls(
        &setup.database,
        other,
        &setup.model,
        CODEX,
        9,
        minutes_and(3, 30),
    )
    .await;

    // The live runner's changes, run by run.
    let (live, mut events) = broadcast::channel(64);
    let mut live_changes: BTreeMap<String, Vec<AlertChange>> = BTreeMap::new();
    for minute in 1..=6 {
        setup.run(&live, minutes(minute)).await;
        for (monitor_id, state, _) in drained_alerts(&mut events) {
            let (kind, at) = if state["kind"] == "resolved" {
                ("resolved", &state["resolved_at"])
            } else {
                ("firing", &state["fired_at"])
            };
            live_changes
                .entry(monitor_id.to_string())
                .or_default()
                .push(AlertChange::new(kind, &state["target"]["group"], at));
        }
    }
    let at = |n| json!(rfc3339(minutes(n)));
    assert_eq!(
        live_changes[&crossing_id],
        [
            AlertChange::new("firing", &stream(CODEX), &at(3)),
            AlertChange::new("resolved", &stream(CODEX), &at(4)),
        ]
    );
    assert_eq!(
        live_changes[&no_data_id],
        [
            AlertChange::new("firing", &json!(null), &at(2)),
            AlertChange::new("resolved", &json!(null), &at(5)),
        ]
    );
    let before = written(&setup).await;

    // The same runs replayed: each of the six minutes at the monitor's own period, the newest last,
    // each finding what the live run found, and each episode ending as the live one did.
    for (monitor, monitor_id) in [(crossing, crossing_id), (no_data, no_data_id)] {
        let monitor = draft(monitor);
        let backtest = backtested(&setup, &monitor, minutes_and(6, 30), 6)
            .await
            .expect("fits the budgets");
        let due: Vec<_> = backtest.runs.iter().map(|run| run.scheduled_at).collect();
        assert_eq!(due, (1..=6).map(minutes).collect::<Vec<_>>());
        assert_eq!(backtest_changes(&backtest), live_changes[&monitor_id]);
        assert_eq!(
            findings(backtest.runs),
            findings(live_runs(&setup, &monitor_id).await)
        );
        assert_eq!(
            episodes(
                backtest
                    .alerts
                    .into_iter()
                    .map(|alert| alert.state)
                    .collect()
            ),
            episodes(live_alerts(&setup, &monitor, &monitor_id).await)
        );
    }
    assert_eq!(written(&setup).await, before);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_span_whose_runs_would_pass_the_time_budget_is_refused_before_a_second_read() {
    let setup = Setup::new().await;
    let monitor = draft(calls_monitor("Calls", &setup.model));
    let source = source(&monitor.query, &monitor.group_by, &setup.app.registry).expect("compiles");

    // The newest run takes a second on this clock, so 2 h of runs every minute needs 120 s.
    let reads = Cell::new(0_u32);
    let slow_probe = || {
        reads.set(reads.get() + 1);
        Duration::from_secs(u64::from(reads.get() - 1))
    };
    let refused = backtest(
        &setup.app,
        &monitor,
        &source,
        setup.tenant,
        minutes(120),
        120,
        slow_probe,
    )
    .await
    .expect_err("past the time budget");
    assert!(
        matches!(
            refused,
            BacktestError::SpanUnfit(SpanUnfitError::TimeEstimate {
                run_count: 120,
                seconds: 120
            })
        ),
        "{refused:?}"
    );
    // The clock was read only around the newest run's read.
    assert_eq!(reads.get(), 2);

    // A quick newest run, then a clock past the deadline before the next run starts.
    let reads = Cell::new(0_u32);
    let deadline_passes = || {
        reads.set(reads.get() + 1);
        if reads.get() > 2 {
            Duration::from_secs(61)
        } else {
            Duration::ZERO
        }
    };
    let refused = backtest(
        &setup.app,
        &monitor,
        &source,
        setup.tenant,
        minutes(120),
        120,
        deadline_passes,
    )
    .await
    .expect_err("past the start deadline");
    assert!(
        matches!(
            refused,
            BacktestError::SpanUnfit(SpanUnfitError::TimeSpent {
                run_count: 120,
                replayed_count: 1
            })
        ),
        "{refused:?}"
    );

    // A clock already past the deadline refuses even one run, before it reads.
    let refused = backtest(
        &setup.app,
        &monitor,
        &source,
        setup.tenant,
        minutes(120),
        1,
        || Duration::from_secs(61),
    )
    .await
    .expect_err("past the start deadline");
    assert!(
        matches!(
            refused,
            BacktestError::SpanUnfit(SpanUnfitError::TimeSpent {
                run_count: 1,
                replayed_count: 0
            })
        ),
        "{refused:?}"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_backtest_keeps_its_newest_runs_measured_time() {
    let setup = Setup::new().await;
    let monitor = draft(calls_monitor("Calls", &setup.model));
    let source = source(&monitor.query, &monitor.group_by, &setup.app.registry).expect("compiles");

    // On this clock the newest run takes 50 ms and each other run 20 ms: the time its estimate
    // counts for each run is the newest run's, not the backtest's 90 ms over its 3 runs.
    let reads = Cell::new(0_u32);
    let clock = || {
        reads.set(reads.get() + 1);
        match reads.get() {
            1 => Duration::ZERO,
            read => Duration::from_millis(50 + 20 * u64::from(read - 2)),
        }
    };
    let fitting = backtest(
        &setup.app,
        &monitor,
        &source,
        setup.tenant,
        minutes(120),
        3,
        clock,
    )
    .await
    .expect("fits the budgets");
    assert_eq!(fitting.runs.len(), 3);
    assert_eq!(reads.get(), 4);
    assert_eq!(fitting.probe_elapsed, Duration::from_millis(50));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_span_whose_runs_would_pass_the_read_budget_is_refused_before_a_second_read() {
    let setup = Setup::new().await;
    // 100,000 calls 5 minutes before the newest run, which the 5 newest runs read: several MiB a
    // run, past 8 GiB over 7 days of runs every minute (852 KiB a run).
    setup.calls(CODEX, 100_000, minutes(-5)).await;
    let monitor = draft(calls_monitor("Calls", &setup.model));
    let source = source(&monitor.query, &monitor.group_by, &setup.app.registry).expect("compiles");

    let reads = Cell::new(0_u32);
    let counted = || {
        reads.set(reads.get() + 1);
        Duration::ZERO
    };
    let refused = backtest(
        &setup.app,
        &monitor,
        &source,
        setup.tenant,
        minutes(0),
        10_080,
        counted,
    )
    .await
    .expect_err("past the read budget");
    let BacktestError::SpanUnfit(SpanUnfitError::ReadEstimate { run_count, gib }) = refused else {
        panic!("refused for another reason: {refused:?}");
    };
    assert_eq!(run_count, 10_080);
    assert!(gib > 8, "{gib} GiB");
    // The clock was read only around the newest run's read, so no other run read.
    assert_eq!(reads.get(), 2);

    // The same runs over 2 h fit, and what they read is each run's read summed.
    let backtest = backtested(&setup, &monitor, minutes(0), 120)
        .await
        .expect("fits the budgets");
    assert_eq!(backtest.runs.len(), 120);
    let newest_read = backtest.runs.last().and_then(|run| run.read).expect("read");
    assert!(newest_read.bytes_read > 0);
    assert_eq!(backtest.probe_bytes_read, newest_read.bytes_read);
    let read: u64 = backtest
        .runs
        .iter()
        .filter_map(|run| run.read)
        .map(|read| read.bytes_read)
        .sum();
    assert_eq!(backtest.bytes_read, read);
}

/// Asserts that `monitor`'s backtest of `run_count` runs from minute 0 fits the answer budget: its
/// runs' JSON bytes and its alerts', as the API answers them, come to at most 64 MiB.
async fn assert_answer_budget_fit(setup: &Setup, monitor: &Monitor, run_count: u32) {
    // A whole answer would print megabytes, so a fitting span says only that it fit.
    let backtest = backtested(setup, monitor, minutes(i64::from(run_count) - 1), run_count)
        .await
        .expect("fits the budgets");
    assert_eq!(
        backtest.runs.len(),
        usize::try_from(run_count).expect("fits")
    );
    let run_bytes: usize = backtest.runs.iter().map(json_len).sum();
    let alert_bytes: usize = backtest.alerts.iter().map(json_len).sum();
    assert!(
        run_bytes + alert_bytes <= BACKTEST_ANSWER_BYTES_MAX,
        "{run_bytes} bytes of runs and {alert_bytes} of alerts"
    );
}

/// `value`'s length as JSON.
fn json_len(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).expect("serializes").len()
}

/// Asserts that a backtest of `monitor`'s `run_count` runs from minute 0 passes the answer budget
/// after `replayed_count` of them, and that the `replayed_count - 1` runs from minute 0 fit it.
async fn assert_answer_budget_passed(
    setup: &Setup,
    monitor: &Monitor,
    run_count: u32,
    replayed_count: u32,
) {
    // A whole answer would print megabytes, so a fitting span says only that it fit.
    let end = minutes(i64::from(run_count) - 1);
    let Err(refused) = backtested(setup, monitor, end, run_count).await else {
        panic!("{run_count} runs fit the answer budget");
    };
    assert!(
        matches!(
            refused,
            BacktestError::SpanUnfit(SpanUnfitError::AnswerSpent {
                run_count: refused_runs,
                replayed_count: refused_after,
            }) if refused_runs == run_count && refused_after == replayed_count
        ),
        "{refused:?}"
    );
    assert_answer_budget_fit(setup, monitor, replayed_count - 1).await;
}

/// A threshold monitor per `key` whose SQL answers `sql`'s rows, each crossing with a value of 100.
fn keyed_monitor(setup: &Setup, sql: &str) -> Value {
    let mut keyed = with_sql(calls_monitor("Keys", &setup.model), sql);
    keyed["group_by"] = json!(["key"]);
    keyed
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_span_whose_crossing_groups_would_pass_the_answer_budget_is_refused() {
    let setup = Setup::new().await;
    // A match monitor whose runs each cross on 4 groups keyed by 2 MiB: 8 MiB of crossing groups a
    // run, and each group's episode, opened by the first run, holds its key twice more: 24 MiB for
    // the first run and 8 MiB for each later one, so 5 runs fit the 64 MiB budget and the 6th
    // passes it.
    let mut matching = calls_monitor("Long keys", &setup.model);
    matching["condition"] = json!({ "kind": "match", "severity": "warning" });
    matching["query"] = json!({
        "source": "sql",
        "sql": "SELECT repeat(repeat('a', 1024), 2048) || toString(arrayJoin(range(4))) AS key",
        "parameters": [],
    });
    matching["group_by"] = json!(["key"]);
    assert_answer_budget_passed(&setup, &draft(matching), 10, 6).await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_span_whose_kept_alerts_would_pass_the_answer_budget_is_refused() {
    let setup = Setup::new().await;
    // 9,999 groups cross on the run due at minute 0 alone, and no data keeps their alerts firing,
    // so every later run, though nothing crosses on it, names 9,999 firing alerts: about 390 KB a
    // run, so 157 runs fit the 64 MiB budget and the 158th passes it.
    let at_minute_0 = minutes(0).timestamp_nanos_opt().expect("in range");
    let mut kept = keyed_monitor(
        &setup,
        &format!(
            "SELECT toString(arrayJoin(range(9999))) AS key, 100 AS value \
             WHERE toString(getSetting('SQL_scry_to')) = '{at_minute_0}'"
        ),
    );
    kept["on_no_data"] = json!("keep");
    assert_answer_budget_passed(&setup, &draft(kept), 200, 158).await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_span_whose_episodes_would_pass_the_answer_budget_is_refused() {
    let setup = Setup::new().await;
    // Each run crosses on 9,999 groups no other run returns, so each opens 9,999 episodes and
    // resolves the run before's: about 1.4 MB of run and 5.2 MB of firing episodes a run. The
    // answer holds each resolved episode at its resolved length, about 0.4 MB more a run, so 9
    // runs, about 63 MB, fit the 64 MiB budget and the 10th, about 70 MB, passes it.
    let opening = keyed_monitor(
        &setup,
        "SELECT toString(getSetting('SQL_scry_to')) || ':' || toString(arrayJoin(range(9999))) \
         AS key, 100 AS value",
    );
    assert_answer_budget_passed(&setup, &draft(opening), 12, 10).await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_span_whose_pending_episodes_go_unfired_fits_the_answer_budget() {
    let setup = Setup::new().await;
    // Each run crosses on 9,999 groups no other run returns, and an alert fires only after 2 of 3
    // runs, so each run's episodes stay pending and go on the third run after: the answer holds 20
    // runs of about 1 MB and the last 3 runs' pending episodes, which fits the 64 MiB budget.
    let mut pending = keyed_monitor(
        &setup,
        "SELECT toString(getSetting('SQL_scry_to')) || ':' || toString(arrayJoin(range(9999))) \
         AS key, 100 AS value",
    );
    pending["trigger_after_runs"] = json!(2);
    pending["trigger_from_runs"] = json!(3);
    assert_answer_budget_fit(&setup, &draft(pending), 20).await;
}

/// The rows of `table` the tenant's readers see, in Postgres.
async fn postgres_count(setup: &Setup, table: &str) -> Value {
    let count: CompiledQuery<Value> =
        CompiledQuery::new(format!("SELECT count(*) AS n FROM {table}"), Vec::new());
    let rows = setup
        .app
        .stores
        .postgres
        .fetch(setup.tenant, &count)
        .await
        .expect("counts the rows");
    rows[0]["n"].clone()
}

/// What a backtest could have written: the tenant's alerts, schedules, kept match runs and run log.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse binds the tenant"
)]
async fn written(setup: &Setup) -> Vec<Value> {
    let mut counts = Vec::new();
    for table in ["alerts", "monitor_schedules", "monitor_match_runs"] {
        counts.push(postgres_count(setup, table).await);
    }
    let runs: u64 = client_on(&setup.database)
        .query("SELECT count() FROM core_monitor_run WHERE tenant_id = {tenant:UUID}")
        .param("tenant", setup.tenant.to_string())
        .fetch_one()
        .await
        .expect("counts the runs");
    counts.push(json!(runs));
    counts
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_backtest_api_replays_every_run_of_the_span_and_writes_nothing() {
    let setup = Setup::new().await;
    let monitor = calls_monitor("Calls", &setup.model);
    setup.calls(CODEX, 3, recently()).await;
    let before = written(&setup).await;

    let (status, _, backtest) = send(
        &setup.app,
        Method::POST,
        "/api/v0/monitors/backtest?span_seconds=7200",
        Some(monitor.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{backtest}");
    assert_eq!(backtest["span_seconds"], 7200);
    let runs = backtest["runs"].as_array().expect("runs");
    assert_eq!(runs.len(), 120);
    assert_eq!(written(&setup).await, before);

    // It answers the newest run's measured time and read, which a span's estimate counts for each
    // run, and the budgets the estimate is held to.
    let newest_bytes_read = &runs[119]["read"]["bytes_read"];
    assert!(newest_bytes_read.as_u64() > Some(0), "{backtest}");
    assert_eq!(
        &backtest["probe_bytes_read"], newest_bytes_read,
        "{backtest}"
    );
    let probe_elapsed_ms = backtest["probe_elapsed_ms"].as_f64().expect("a time");
    let elapsed_ms = backtest["elapsed_ms"].as_f64().expect("a time");
    assert!(
        probe_elapsed_ms > 0.0 && probe_elapsed_ms <= elapsed_ms,
        "{backtest}"
    );
    assert_eq!(backtest["time_budget_ms"], 60_000);
    assert_eq!(backtest["read_budget_bytes"], 8_589_934_592_u64);

    // A span replays the whole periods it holds.
    let (status, _, backtest) = send(
        &setup.app,
        Method::POST,
        "/api/v0/monitors/backtest?span_seconds=90",
        Some(monitor.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{backtest}");
    assert_eq!(backtest["span_seconds"], 60);
    assert_eq!(backtest["runs"].as_array().map(Vec::len), Some(1));

    // A span past 7 days or shorter than the period, and a draft a save refuses, are refused on
    // their field.
    let mut six_hourly = monitor.clone();
    six_hourly["every_seconds"] = json!(21_600);
    let mut unsaveable = monitor.clone();
    unsaveable["every_seconds"] = json!(0);
    for (span_seconds, draft, field, message) in [
        (604_801, &monitor, "/span_seconds", "must be at most 7 days"),
        (
            30,
            &monitor,
            "/span_seconds",
            "must be at least the monitor's period of 60 seconds",
        ),
        (
            7_200,
            &six_hourly,
            "/span_seconds",
            "must be at least the monitor's period of 21,600 seconds",
        ),
        (60, &unsaveable, "/every_seconds", "a monitor runs every"),
    ] {
        let (status, _, refused) = send(
            &setup.app,
            Method::POST,
            &format!("/api/v0/monitors/backtest?span_seconds={span_seconds}"),
            Some(draft.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
        assert_eq!(refused["errors"][0]["field"], field, "{refused}");
        let refusal = refused["errors"][0]["message"].as_str().expect("a message");
        assert!(refusal.starts_with(message), "{refusal}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_backtest_api_refuses_a_span_past_a_budget_on_its_field() {
    let setup = Setup::new().await;
    // 100,000 calls in the newest run's range, which 7 days of runs every minute can't replay
    // within the time or the read budget.
    setup.calls(CODEX, 100_000, recently()).await;

    let (status, _, refused) = send(
        &setup.app,
        Method::POST,
        "/api/v0/monitors/backtest?span_seconds=604800",
        Some(calls_monitor("Calls", &setup.model)),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(refused["errors"][0]["field"], "/span_seconds", "{refused}");
    let message = refused["errors"][0]["message"].as_str().expect("a message");
    assert!(message.starts_with("needs 10,080 runs"), "{message}");
}

// The first backtest goes on its own task, so the test can hold the monitor runs' lock as a
// replay's swap does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn a_running_backtest_holds_the_gate_and_reads_once_a_replays_swap_is_done() {
    let setup = Setup::new().await;
    let monitor = calls_monitor("Calls", &setup.model);

    // A swap holds the lock: the backtest's one run waits for it, holding the gate.
    let swap = setup
        .app
        .stores
        .postgres
        .exclude_monitor_runs()
        .await
        .expect("locks");
    let running = {
        let (app, monitor) = (Arc::clone(&setup.app), monitor.clone());
        tokio::spawn(async move {
            send(
                &app,
                Method::POST,
                "/api/v0/monitors/backtest",
                Some(monitor),
            )
            .await
        })
    };
    wait_for_blocked_advisory_lock(&setup.app.stores.postgres).await;
    assert_eq!(setup.app.backtests.available_permits(), 0);

    // Another backtest meanwhile answers busy, with when to try again.
    let (status, _, busy) = send(
        &setup.app,
        Method::POST,
        "/api/v0/monitors/backtest",
        Some(monitor),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{busy}");
    assert_eq!(busy["detail"], "another backtest is running");
    assert_eq!(busy["retry_after"], BACKTEST_START_DEADLINE.as_secs());

    // The swap adds 3 calls, which the run reads once the swap is done.
    setup.calls(CODEX, 3, recently()).await;
    swap.release().await.expect("releases");
    let (status, _, backtest) = running
        .await
        .expect("the backtest goes ahead once the swap is done");
    assert_eq!(status, StatusCode::OK, "{backtest}");
    assert_eq!(backtest["runs"][0]["groups_returned"], 1, "{backtest}");
}

// The backtest goes on its own task, so the test can hold the monitor runs' lock as a replay's
// swap does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn a_backtest_estimates_its_span_from_its_newest_runs_read_not_its_wait_for_a_swap() {
    let setup = Setup::new().await;

    // A swap holds the lock for 3 s as the newest of 30 runs starts: timed with that wait, the
    // runs would need 90 s, past the 60 s budget, though they read in well under it.
    let swap = setup
        .app
        .stores
        .postgres
        .exclude_monitor_runs()
        .await
        .expect("locks");
    let running = {
        let (app, monitor) = (Arc::clone(&setup.app), calls_monitor("Calls", &setup.model));
        tokio::spawn(async move {
            send(
                &app,
                Method::POST,
                "/api/v0/monitors/backtest?span_seconds=1800",
                Some(monitor),
            )
            .await
        })
    };
    wait_for_blocked_advisory_lock(&setup.app.stores.postgres).await;
    // test-wait: measure the effect of a real three-second lock wait on the estimate.
    tokio::time::sleep(Duration::from_secs(3)).await;
    swap.release().await.expect("releases");
    let (status, _, backtest) = running
        .await
        .expect("the backtest goes ahead once the swap is done");
    assert_eq!(status, StatusCode::OK, "{backtest}");
    assert_eq!(backtest["runs"].as_array().map(Vec::len), Some(30));
    let probe_elapsed_ms = backtest["probe_elapsed_ms"].as_f64().expect("a time");
    assert!(probe_elapsed_ms < 3_000.0, "{backtest}");
    assert!(backtest["elapsed_ms"].as_u64() >= Some(3_000), "{backtest}");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_backtest_whose_run_waits_out_a_replays_swap_answers_busy() {
    let setup = Setup::new().await;

    // A swap holds the lock past the backtest's wait for it: rather than judge the run otherwise
    // than the live runner, which would wait on, the backtest answers busy.
    let swap = setup
        .app
        .stores
        .postgres
        .exclude_monitor_runs()
        .await
        .expect("locks");
    let backtest = send(
        &setup.app,
        Method::POST,
        "/api/v0/monitors/backtest",
        Some(calls_monitor("Calls", &setup.model)),
    );
    let (status, _, busy) = tokio::time::timeout(BACKTEST_SWAP_WAIT_MAX * 2, backtest)
        .await
        .expect("answers once its wait for the swap runs out");
    swap.release().await.expect("releases");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{busy}");
    assert_eq!(busy["detail"], "a replay is swapping rows in");
    assert_eq!(busy["retry_after"], BACKTEST_SWAP_WAIT_MAX.as_secs());
    assert_eq!(setup.app.backtests.available_permits(), 1);
}
