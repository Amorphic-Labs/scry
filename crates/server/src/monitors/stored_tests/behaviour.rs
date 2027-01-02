//! The built-in match monitors over the agents' behaviour, loop, stuck and cache miss, each run
//! by the runner over the tool and model calls a test writes: each matches its subject once, as
//! one alert that a restart and the next run keep. A second runner's run of the same slot is
//! `two_runners_at_once_write_and_send_each_change_once`'s.
#![expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use scry_query::CompiledQuery;
use scry_schema::{HarnessKind, SessionId, Sha256Hash};
use scry_store::test_util::{
    HeldMonitorMatches, HeldTable, match_run, wait_for_blocked_table_lock,
};

use super::*;
use crate::api::PageParams;
use crate::monitors::match_history::{CERTIFICATES, Certificate, read_match_history};
use crate::monitors::{MonitorOrigin, MonitorQuery};
use crate::stored_tests::app_reading;

/// The built-in loop monitor's id.
const LOOP: &str = "00000000-0000-4000-8000-000000000019";
/// The built-in stuck monitor's id.
const STUCK: &str = "00000000-0000-4000-8000-00000000001a";
/// The built-in cache-miss monitor's id.
const CACHE_MISS: &str = "00000000-0000-4000-8000-00000000001b";

/// The calls that wait by design, as (tool, kind, category): on a subagent or another agent, a
/// question to the person, a schedule and a plan's approval.
const WAITING: [(&str, &str, &str); 4] = [
    ("Agent", "subagent", "agent_message"),
    ("AskUserQuestion", "builtin", "question"),
    ("ScheduleWakeup", "builtin", "schedule"),
    ("ExitPlanMode", "builtin", "plan"),
];

/// `at` in nanoseconds, as a `fromUnixTimestamp64Nano` placeholder binds it.
fn nanos(at: DateTime<Utc>) -> i64 {
    at.timestamp_nanos_opt().expect("in range")
}

/// A match alert's group of `columns`, each a (column, value) pair in `group_by` order.
fn group(columns: &[(&str, &str)]) -> Value {
    columns
        .iter()
        .map(|(dimension, value)| json!({ "dimension": dimension, "value": value }))
        .collect()
}

/// One tool call a test writes.
struct ToolCall<'a> {
    /// The stream that wrote it, which names its harness.
    stream: &'a str,
    session: &'a str,
    turn: Option<&'a str>,
    tool: &'a str,
    kind: &'a str,
    category: &'a str,
    digest: Option<u64>,
    at: DateTime<Utc>,
    /// How its end, when it has one, says it ended.
    status: &'a str,
}

impl<'a> ToolCall<'a> {
    /// A Bash call in `session`'s `turn` at `at`, with arguments of digest 1, that fails.
    fn bash(session: &'a str, turn: &'a str, at: DateTime<Utc>) -> Self {
        Self {
            stream: CLAUDE,
            session,
            turn: Some(turn),
            tool: "Bash",
            kind: "builtin",
            category: "shell",
            digest: Some(1),
            at,
            status: "error",
        }
    }

    /// The call `(tool, kind, category)` of [`WAITING`] in `session`'s `turn` at `at`, with
    /// arguments of digest 1.
    fn waiting(
        (tool, kind, category): (&'a str, &'a str, &'a str),
        session: &'a str,
        turn: &'a str,
        at: DateTime<Utc>,
    ) -> Self {
        Self {
            tool,
            kind,
            category,
            ..Self::bash(session, turn, at)
        }
    }
}

impl Setup {
    /// The test's setup with the tenant installed, so its built-in monitors are seeded.
    async fn seeded() -> Self {
        let setup = Self::new().await;
        setup
            .app
            .stores
            .postgres
            .install_tenant(setup.tenant)
            .await
            .expect("inserts the tenant");
        setup
    }

    /// Writes `call`, with an end at `ended` when given; returns its id.
    async fn tool_call(&self, call: &ToolCall<'_>, ended: Option<DateTime<Utc>>) -> String {
        let id = hex_id();
        let ToolCall {
            stream,
            session,
            turn,
            tool,
            kind,
            category,
            digest,
            at,
            status,
        } = *call;
        client_on(&self.database)
            .query(
                "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, \
                 start_time, name, kind, category, arguments_digest) \
                 SELECT {tenant:UUID}, toFixedString(unhex({id:String}), 16), \
                    fromUnixTimestamp64Nano({at_ns:Int64}, 'UTC'), {stream:String}, \
                    toFixedString(unhex({session:String}), 16), \
                    toFixedString(unhex({turn:Nullable(String)}), 16), \
                    fromUnixTimestamp64Nano({at_ns:Int64}, 'UTC'), {tool:String}, {kind:String}, \
                    {category:String}, {digest:Nullable(UInt64)}",
            )
            .param("tenant", self.tenant.to_string())
            .param("id", &id)
            .param("at_ns", nanos(at))
            .param("stream", stream)
            .param("session", session)
            .param("turn", turn)
            .param("tool", tool)
            .param("kind", kind)
            .param("category", category)
            .param("digest", digest)
            .execute()
            .await
            .expect("inserts the tool call");
        if let Some(ended) = ended {
            self.tool_call_end(stream, session, &id, ended, status)
                .await;
        }
        id
    }

    /// Writes the end at `ended`, from `stream`, of `session`'s tool call `id`, which ended as
    /// `status` says.
    async fn tool_call_end(
        &self,
        stream: &str,
        session: &str,
        id: &str,
        ended: DateTime<Utc>,
        status: &str,
    ) {
        client_on(&self.database)
            .query(
                "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
                 end_time, status) \
                 SELECT {tenant:UUID}, toFixedString(unhex({id:String}), 16), \
                    fromUnixTimestamp64Nano({ended_ns:Int64}, 'UTC'), {stream:String}, \
                    toFixedString(unhex({session:String}), 16), \
                    fromUnixTimestamp64Nano({ended_ns:Int64}, 'UTC'), {status:String}",
            )
            .param("tenant", self.tenant.to_string())
            .param("id", id)
            .param("ended_ns", nanos(ended))
            .param("stream", stream)
            .param("session", session)
            .param("status", status)
            .execute()
            .await
            .expect("inserts the tool call's end");
    }

    /// Writes a Claude Code model call in `session` from `start` to `end`, which wrote
    /// `cache_write_1h` one-hour cache tokens.
    async fn llm_call(
        &self,
        session: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        cache_write_1h: u64,
    ) {
        client_on(&self.database)
            .query(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                 start_time, end_time, served_model, cache_write_1h) \
                 SELECT {tenant:UUID}, toFixedString(unhex({id:String}), 16), \
                    fromUnixTimestamp64Nano({start_ns:Int64}, 'UTC'), {stream:String}, \
                    toFixedString(unhex({session:String}), 16), \
                    fromUnixTimestamp64Nano({start_ns:Int64}, 'UTC'), \
                    fromUnixTimestamp64Nano({end_ns:Int64}, 'UTC'), {model:String}, \
                    {cache_write_1h:UInt64}",
            )
            .param("tenant", self.tenant.to_string())
            .param("id", hex_id())
            .param("start_ns", nanos(start))
            .param("end_ns", nanos(end))
            .param("stream", CLAUDE)
            .param("session", session)
            .param("model", &self.model)
            .param("cache_write_1h", cache_write_1h)
            .execute()
            .await
            .expect("inserts the model call");
    }

    /// A server started again on the test's database, which reads its alerts back.
    async fn restarted(&self) -> Arc<App> {
        app_on((*self.database).clone(), self.tenant).await
    }
}

/// The live events of `monitor_id`'s alerts waiting on `events`, as (state kind, group); the
/// other built-in monitors' events are dropped.
fn changes_of(
    events: &mut broadcast::Receiver<LiveEvent>,
    monitor_id: &str,
) -> Vec<(Value, Value)> {
    drained_alerts(events)
        .into_iter()
        .filter(|(id, _, _)| id.to_string() == monitor_id)
        .map(|(_, state, _)| (state["kind"].clone(), state["target"]["group"].clone()))
        .collect()
}

/// `changes`, ordered by their JSON text, so two alerts compare whatever order they came in.
fn sorted(mut changes: Vec<(Value, Value)>) -> Vec<(Value, Value)> {
    changes.sort_by_key(|change| serde_json::to_string(change).expect("serializes"));
    changes
}

/// `monitor_id`'s alerts that `GET /alerts` lists, as (state kind, group).
async fn alerts_of(app: &Arc<App>, monitor_id: &str) -> Vec<(Value, Value)> {
    listed(app, monitor_id)
        .await
        .into_iter()
        .map(|(kind, group, _)| (kind, group))
        .collect()
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_loop_monitor_matches_a_turn_repeating_one_call_once_across_a_restart() {
    let setup = Setup::seeded().await;
    let (session, turn) = (hex_id(), hex_id());
    // Three calls with one tool's same arguments that fail loop.
    let repeated = ToolCall::bash(&session, &turn, start());
    for _ in 0..3 {
        setup.tool_call(&repeated, Some(minutes(1))).await;
    }
    // Two failing with other arguments don't, nor do two more of the same arguments in another
    // turn of the session, since a loop is counted per turn, nor five of other arguments that
    // succeed, since a repeat that succeeds is a read or a poll.
    let other = ToolCall {
        digest: Some(2),
        ..ToolCall::bash(&session, &turn, start())
    };
    let other_turn = hex_id();
    for _ in 0..2 {
        setup.tool_call(&other, Some(minutes(1))).await;
        setup
            .tool_call(
                &ToolCall::bash(&session, &other_turn, start()),
                Some(minutes(1)),
            )
            .await;
    }
    // Nor do two failing calls of the same arguments in each of two turns of another session,
    // which a count per session would add up to four.
    let (spread, spread_turns) = (hex_id(), [hex_id(), hex_id()]);
    for spread_turn in &spread_turns {
        for _ in 0..2 {
            setup
                .tool_call(
                    &ToolCall::bash(&spread, spread_turn, start()),
                    Some(minutes(1)),
                )
                .await;
        }
    }
    let succeeding = ToolCall {
        digest: Some(3),
        status: "ok",
        ..ToolCall::bash(&session, &turn, start())
    };
    for _ in 0..5 {
        setup.tool_call(&succeeding, Some(minutes(1))).await;
    }
    // Nor do five failing calls with no turn, five with no arguments, or five of a call that
    // waits by design, which repeats its arguments while it waits.
    let no_turn = ToolCall {
        turn: None,
        ..ToolCall::bash(&session, &turn, start())
    };
    let no_arguments = ToolCall {
        digest: None,
        ..ToolCall::bash(&session, &turn, start())
    };
    let waiting = WAITING.map(|tool| ToolCall::waiting(tool, &session, &turn, start()));
    for call in [&no_turn, &no_arguments].into_iter().chain(&waiting) {
        for _ in 0..5 {
            setup.tool_call(call, Some(minutes(1))).await;
        }
    }
    let (live, mut events) = broadcast::channel(64);

    setup.run(&live, minutes(2)).await;
    let looping = group(&[
        ("session_id", &session),
        ("turn_id", &turn),
        ("tool", "Bash"),
        ("arguments_digest", "0000000000000001"),
    ]);
    let firing = (json!("firing"), looping.clone());
    assert_eq!(changes_of(&mut events, LOOP), std::slice::from_ref(&firing));

    // A new server reads the alert back, and its next run sends nothing.
    let restarted = setup.restarted().await;
    run_pass(&restarted, &live, minutes(3)).await.expect("runs");
    assert_eq!(changes_of(&mut events, LOOP), []);
    assert_eq!(alerts_of(&restarted, LOOP).await, [firing]);

    // Once the range passes the calls, the match ends, once.
    run_pass(&restarted, &live, minutes(62))
        .await
        .expect("runs");
    let resolved = (json!("resolved"), looping);
    assert_eq!(
        changes_of(&mut events, LOOP),
        std::slice::from_ref(&resolved)
    );
    assert_eq!(alerts_of(&restarted, LOOP).await, [resolved]);
}

async fn other_working_sessions(setup: &Setup) -> Vec<String> {
    // A session that called on past a call with no end, and a call that ended, aren't stuck.
    let moved_on = hex_id();
    let turn = hex_id();
    setup
        .tool_call(&ToolCall::bash(&moved_on, &turn, start()), None)
        .await;
    setup
        .tool_call(
            &ToolCall::bash(&moved_on, &turn, minutes(1)),
            Some(minutes(2)),
        )
        .await;
    let ended = hex_id();
    setup
        .tool_call(
            &ToolCall::bash(&ended, &hex_id(), start()),
            Some(minutes(1)),
        )
        .await;
    // Nor is a session whose last call, with no end, waits by design.
    let mut sessions = vec![moved_on, ended];
    for tool in WAITING {
        let (session, turn) = (hex_id(), hex_id());
        setup
            .tool_call(&ToolCall::waiting(tool, &session, &turn, start()), None)
            .await;
        sessions.push(session);
    }
    sessions
}

#[tokio::test]
#[ignore = "needs the services"]
async fn upgrading_an_edited_stuck_monitor_leaves_its_copy_independent() {
    let mut setup = Setup::seeded().await;
    let (_, _, list) = send(&setup.app, Method::GET, "/api/v0/monitors", None).await;
    let mut definition = list["monitors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|monitor| monitor["id"] == STUCK)
        .unwrap()
        .clone();
    let fields = definition.as_object_mut().unwrap();
    for field in ["id", "origin", "requires_state"] {
        fields.remove(field);
    }
    definition["every_seconds"] = json!(600);
    let uri = format!("/api/v0/monitors/{STUCK}");
    let (status, _, edited) = send(&setup.app, Method::PUT, &uri, Some(definition.clone())).await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["origin"]["is_edited"], true);
    definition["name"] = json!("Long calls");
    let copy = create(&setup.app, definition).await;

    // Recreate the schema just before this migration, with both saved definitions in place.
    let postgres = &setup.app.stores.postgres;
    execute_as_owner(postgres, "ALTER TABLE monitors DROP COLUMN requires_state").await;
    execute_as_owner(
        postgres,
        "DELETE FROM _sqlx_migrations WHERE version = 20270101130857",
    )
    .await;
    for _ in 0..2 {
        postgres.migrate().await.unwrap();
        let (_, _, list) = send(&setup.app, Method::GET, "/api/v0/monitors", None).await;
        let monitors = list["monitors"].as_array().unwrap();
        let monitor = |id: &str| monitors.iter().find(|m| m["id"] == id).unwrap();
        assert_eq!(monitor(STUCK), &edited);
        assert_eq!(monitor(STUCK)["requires_state"], "working");
        assert!(monitor(&copy)["requires_state"].is_null());
    }
    let session = hex_id();
    setup
        .tool_call(&ToolCall::bash(&session, &hex_id(), start()), None)
        .await;
    let (live, mut events) = broadcast::channel(64);
    setup.run(&live, minutes(31)).await;
    assert_eq!(changes_of(&mut events, STUCK), []);
    assert_eq!(alerts_of(&setup.app, &copy).await.len(), 1);
    // Startup didn't consume the built-in's slot. A fresh file can show work without hooks.
    crate::stored_tests::set_states(
        &mut setup.app,
        &[(
            &session,
            scry_schema::SessionState::Working {
                since: start(),
                can_see_approvals: false,
            },
        )],
    );
    setup.run(&live, minutes(32)).await;
    assert_eq!(changes_of(&mut events, STUCK).len(), 1);
    crate::stored_tests::set_states(
        &mut setup.app,
        &[(
            &session,
            scry_schema::SessionState::Stopped { since: minutes(33) },
        )],
    );
    setup.run(&live, minutes(43)).await;
    assert_eq!(changes_of(&mut events, STUCK)[0].0, "resolved");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_stuck_monitor_matches_a_call_with_no_end_that_its_session_waits_on() {
    use crate::stored_tests::set_states;
    use scry_schema::SessionState;
    let mut setup = Setup::seeded().await;
    // The stuck session's last tool call has no end; it started half a minute in.
    let stuck = hex_id();
    let hung = setup
        .tool_call(
            &ToolCall::bash(&stuck, &hex_id(), start() + TimeDelta::seconds(30)),
            None,
        )
        .await;
    // A call hung since seven hours before the test's clock starts is stuck as long as the
    // monitor's 24-hour range holds it.
    let overnight = hex_id();
    let overnight_call = setup
        .tool_call(
            &ToolCall::bash(&overnight, &hex_id(), start() - TimeDelta::hours(7)),
            None,
        )
        .await;
    // A call that has run exactly 30 whole minutes when a run's range ends is stuck too.
    let exact = hex_id();
    let exact_call = setup
        .tool_call(&ToolCall::bash(&exact, &hex_id(), minutes(5)), None)
        .await;
    let working = other_working_sessions(&setup).await;
    let (live, mut events) = broadcast::channel(64);

    // An equally old call waiting for a person or missing from this host never fires.
    let waiting = hex_id();
    for id in [&waiting, &hex_id()] {
        setup
            .tool_call(
                &ToolCall::bash(id, &hex_id(), start() - TimeDelta::hours(7)),
                None,
            )
            .await;
    }
    let mut states: Vec<_> = working
        .iter()
        .chain([&stuck, &overnight, &exact])
        .map(|id| {
            (
                id.as_str(),
                SessionState::Working {
                    since: start(),
                    can_see_approvals: true,
                },
            )
        })
        .collect();
    states.push((
        waiting.as_str(),
        SessionState::NeedsApproval {
            since: start(),
            in_subagent: None,
        },
    ));
    set_states(&mut setup.app, &states);

    // At 31 minutes the run's range ends at 30, where the call has run 29 and a half: not 30
    // yet, though 30 minute boundaries have passed. Only the overnight call matches.
    setup.run(&live, minutes(31)).await;
    let firing = |group: &Value| (json!("firing"), group.clone());
    let overnight_firing = firing(&group(&[
        ("session_id", &overnight),
        ("tool_call_id", &overnight_call),
    ]));
    assert_eq!(
        changes_of(&mut events, STUCK),
        std::slice::from_ref(&overnight_firing)
    );

    // Five minutes on it has, and the call from minute 5 has run exactly 30; each matches once,
    // across a restart.
    setup.run(&live, minutes(36)).await;
    let matched = group(&[("session_id", &stuck), ("tool_call_id", &hung)]);
    let both = sorted(vec![
        firing(&matched),
        firing(&group(&[
            ("session_id", &exact),
            ("tool_call_id", &exact_call),
        ])),
    ]);
    assert_eq!(sorted(changes_of(&mut events, STUCK)), both);
    let mut restarted = setup.restarted().await;
    set_states(&mut restarted, &states);
    run_pass(&restarted, &live, minutes(41))
        .await
        .expect("runs");
    assert_eq!(changes_of(&mut events, STUCK), []);
    let mut all = both.clone();
    all.push(overnight_firing);
    assert_eq!(sorted(alerts_of(&restarted, STUCK).await), sorted(all));

    // Its result arrives, and the match ends.
    setup
        .tool_call_end(CLAUDE, &stuck, &hung, minutes(42), "ok")
        .await;
    run_pass(&restarted, &live, minutes(46))
        .await
        .expect("runs");
    assert_eq!(
        changes_of(&mut events, STUCK),
        [(json!("resolved"), matched)]
    );
    set_states(&mut restarted, &[]);
    run_pass(&restarted, &live, minutes(51))
        .await
        .expect("runs");
    let resolved = changes_of(&mut events, STUCK);
    assert_eq!(resolved.len(), 2);
    assert!(resolved.iter().all(|(kind, _)| kind == "resolved"));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_cache_miss_monitor_matches_a_session_idle_past_its_cache_lifetime_once() {
    let setup = Setup::seeded().await;
    // It is a template, off until a person turns it on.
    execute_as_owner(
        &setup.app.stores.postgres,
        &format!("UPDATE monitors SET is_enabled = true WHERE monitor_id = '{CACHE_MISS}'"),
    )
    .await;
    // Five gaps of about seven minutes after calls that wrote only the five-minute cache are five
    // misses; four aren't enough. Gaps of a minute aren't misses, nor are gaps of seven minutes
    // after calls that wrote the one-hour cache, as usage-cost's idle-past-TTL predicate tells
    // them.
    let (missed, missed_four, busy, hour_cache) = (hex_id(), hex_id(), hex_id(), hex_id());
    for n in 0..6 {
        let at = minutes(7 * n);
        let ended = at + TimeDelta::seconds(10);
        setup.llm_call(&missed, at, ended, 0).await;
        setup.llm_call(&hour_cache, at, ended, 1_000).await;
        setup
            .llm_call(&busy, minutes(n), minutes(n) + TimeDelta::seconds(10), 0)
            .await;
        if n < 5 {
            setup.llm_call(&missed_four, at, ended, 0).await;
        }
    }
    let (live, mut events) = broadcast::channel(64);

    setup.run(&live, minutes(37)).await;
    let firing = (json!("firing"), group(&[("session_id", &missed)]));
    assert_eq!(
        changes_of(&mut events, CACHE_MISS),
        std::slice::from_ref(&firing)
    );
    // A new server reads the alert back, and its next run sends nothing.
    let restarted = setup.restarted().await;
    run_pass(&restarted, &live, minutes(42))
        .await
        .expect("runs");
    assert_eq!(changes_of(&mut events, CACHE_MISS), []);
    assert_eq!(alerts_of(&restarted, CACHE_MISS).await, [firing]);
}

/// The monitor match runs `GET /monitors/{monitor_id}/matches` lists of `monitor_id`.
async fn matches_of(app: &Arc<App>, monitor_id: &str) -> Value {
    let uri = format!("/api/v0/monitors/{monitor_id}/matches");
    let (status, _, body) = send(app, Method::GET, &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// What `GET /monitors/{monitor_id}/matches` lists of `setup`'s monitor `monitor_id` as of `now`,
/// as the handler answers with its clock at `now`.
async fn matches_at(setup: &Setup, monitor_id: &str, now: DateTime<Utc>) -> Value {
    let page = PageParams {
        page_token: None,
        limit: None,
    };
    let monitor_id = monitor_id.parse().expect("a monitor id");
    let history = read_match_history(&setup.app, setup.tenant, monitor_id, &page, || now)
        .await
        .expect("lists the runs");
    serde_json::to_value(history).expect("serializes")
}

/// Records in `app`'s run log `tenant`'s run of the loop due and run at `at`, ended as `status`
/// says, with `groups_returned` groups.
async fn record_loop_run(
    app: &App,
    tenant: TenantId,
    at: DateTime<Utc>,
    status: &str,
    groups_returned: u32,
) {
    let run = MonitorRunRow {
        tenant_id: tenant,
        run_id: Uuid::from_u128(random()),
        monitor_id: LOOP.parse().expect("a UUID"),
        scheduled_at: at,
        ran_at: at,
        range_start: at - TimeDelta::hours(1),
        range_end: at,
        status: status.to_owned(),
        groups_returned,
        crossing: "[]".to_owned(),
        alert_ids: Vec::new(),
        read: None,
        error: String::new(),
    };
    let clickhouse = &app.stores.clickhouse;
    assert!(clickhouse.insert_monitor_run(&run).await.expect("inserts"));
}

/// The SHA-256 of a view's definition as ClickHouse keeps it in `database`, the database's name
/// taken out.
async fn view_sha256(database: &DatabaseName, view: &str) -> String {
    let definition: String = client_on(database)
        .query(
            "SELECT as_select FROM system.tables WHERE database = currentDatabase() AND name = ?",
        )
        .bind(view)
        .fetch_one()
        .await
        .expect("reads the view's definition");
    Sha256Hash::of(definition.replace(&format!("{database}."), "").as_bytes()).to_string()
}

// Each certificate names the SQL the migrations seed, the views as the migrations define them,
// and the columns the SQL returns; a person's monitor running the same SQL has none.
#[tokio::test]
#[ignore = "needs the services"]
async fn every_certified_plan_pins_its_seeded_sql_its_views_and_its_columns() {
    let setup = Setup::seeded().await;
    let monitors: Vec<StoredMonitor> = setup
        .app
        .stores
        .postgres
        .fetch(setup.tenant, &monitors_query())
        .await
        .expect("reads the monitors");
    let range = run_range(3600, 0, minutes(60)).expect("a valid range");
    for certificate in &CERTIFICATES {
        let StoredMonitor { monitor, .. } = monitors
            .iter()
            .find(|stored| {
                sql_sha256_of(&stored.monitor).as_deref() == Some(certificate.sql_sha256)
            })
            .unwrap_or_else(|| panic!("a seeded monitor runs {}", certificate.sql_sha256))
            .clone()
            .applied();
        assert!(Certificate::of(&monitor).is_some(), "{}", monitor.name);
        for &(view, pinned) in certificate.views {
            assert_eq!(
                view_sha256(&setup.database, view).await,
                pinned,
                "{view} changed: check {} again, and the purge's monitor-match input tables",
                monitor.name
            );
        }
        let MonitorQuery::Sql { sql, parameters } = &monitor.query else {
            panic!("{} runs SQL", monitor.name);
        };
        let answer = query_answer(
            &setup.app,
            &Source::Sql { sql, parameters },
            setup.tenant,
            range,
            PREVIEW_LIMITS,
        )
        .await
        .expect("runs");
        let columns: Vec<(&str, &str)> = answer
            .columns
            .iter()
            .map(String::as_str)
            .zip(answer.column_types.iter().map(|r#type| &**r#type))
            .collect();
        assert_eq!(columns, certificate.columns, "{}", monitor.name);

        // A person's monitor of the same SQL keeps no rows.
        let custom = Monitor {
            origin: MonitorOrigin::Custom,
            ..monitor.clone()
        };
        assert!(Certificate::of(&custom).is_none());
    }
}

/// The SHA-256 of `monitor`'s SQL; `None` for a metric monitor.
fn sql_sha256_of(monitor: &Monitor) -> Option<String> {
    match &monitor.query {
        MonitorQuery::Sql { sql, .. } => Some(Sha256Hash::of(sql.as_bytes()).to_string()),
        MonitorQuery::Metric { .. } => None,
    }
}

// A loop's run keeps every row its query returned, each with its own cells: two harnesses' rows
// of one turn share the alert's key, so both point at the one alert. A person's own SQL monitor
// keeps none, and another tenant reads none of these.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_loops_run_keeps_each_row_it_returned_with_its_cells_and_its_alert() {
    let setup = Setup::seeded().await;
    let (session, turn) = (hex_id(), hex_id());
    for stream in [CLAUDE, CODEX] {
        let call = ToolCall {
            stream,
            ..ToolCall::bash(&session, &turn, start())
        };
        for _ in 0..3 {
            setup.tool_call(&call, Some(minutes(1))).await;
        }
    }
    let mut own_loop = with_sql(
        calls_monitor("Own loop", &setup.model),
        "SELECT lower(hex(session_id)) AS session_id FROM tool_calls GROUP BY session_id",
    );
    own_loop["condition"] = json!({ "kind": "match", "severity": "warning" });
    own_loop["group_by"] = json!(["session_id"]);
    let custom = create(&setup.app, own_loop).await;
    setup.date_changes().await;
    let (live, _events) = broadcast::channel(64);
    setup.run(&live, minutes(2)).await;

    let kept = matches_of(&setup.app, LOOP).await;
    assert_eq!(kept["certification"]["kind"], "certified", "{kept}");
    assert_eq!(kept["certification"]["days_kept"], 7);
    assert_eq!(kept["certification"]["rows_kept_max"], 100);
    let [run] = kept["runs"].as_array().expect("a list").as_slice() else {
        panic!("one kept run: {kept}");
    };
    let retention = &run["retention"];
    assert_eq!(retention["kind"], "kept", "{run}");
    assert_eq!(retention["rows_kept"], 2);
    assert_eq!(retention["row_count"], 2);
    assert_eq!(
        retention["columns"][1],
        json!({ "name": "turn_id", "type": "String" })
    );
    let alert = alert_id(&setup.app, LOOP).await;
    let rows = retention["rows"].as_array().expect("a list");
    let mut harnesses: Vec<&str> = rows
        .iter()
        .map(|row| {
            assert_eq!(row["alert_id"], alert, "{row}");
            assert_eq!(row["cells"][0], session.as_str());
            assert_eq!(row["cells"][6], 3, "three failed calls: {row}");
            row["cells"][2].as_str().expect("a harness")
        })
        .collect();
    harnesses.sort_unstable();
    assert_eq!(harnesses, ["claude-code", "codex"]);
    let ordinals: Vec<&Value> = rows.iter().map(|row| &row["ordinal"]).collect();
    assert_eq!(ordinals, [&json!(0), &json!(1)]);

    // Even a run the store kept of it, as a certified plan's, isn't listed.
    let postgres = &setup.app.stores.postgres;
    let generation = postgres
        .take_fence_generation()
        .await
        .expect("takes a generation");
    let [looping, ..] = &CERTIFICATES;
    let custom_id: Uuid = custom.parse().expect("a monitor id");
    let run = match_run(
        setup.tenant,
        custom_id,
        looping.sql_sha256,
        minutes(2),
        generation,
        &[session.parse().expect("a session id")],
    );
    postgres.keep_match_run(&run).await.expect("writes");
    let own = matches_of(&setup.app, &custom).await;
    assert_eq!(
        own,
        json!({ "certification": { "kind": "uncertified" }, "runs": [], "next_page_token": null })
    );

    let other = TenantId::from_uuid(Uuid::from_u128(random()));
    // Its readers read its rows alone, as each tenant's do.
    let other_app = app_reading((*setup.database).clone(), other).await;
    // Its insert seeds its own copy of each built-in monitor.
    add_tenant(&other_app.stores.postgres, other).await;
    assert_eq!(matches_of(&other_app, LOOP).await["runs"], json!([]));
    // Its run of the loop due when this tenant's was, which shares the key of this tenant's
    // record, finds none.
    let due: DateTime<Utc> = kept["runs"][0]["scheduled_at"]
        .as_str()
        .expect("a time")
        .parse()
        .expect("RFC 3339");
    record_loop_run(&other_app, other, due, "ok", 1).await;
    let others = matches_of(&other_app, LOOP).await;
    assert_eq!(
        others["runs"][0]["retention"]["kind"], "not_kept",
        "{others}"
    );
}

// Two sessions loop at once: each kept row points at its own session's alert.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_loops_run_keeps_each_row_with_its_own_groups_alert() {
    let setup = Setup::seeded().await;
    let sessions = [hex_id(), hex_id()];
    for session in &sessions {
        let turn = hex_id();
        let call = ToolCall::bash(session, &turn, start());
        for _ in 0..3 {
            setup.tool_call(&call, Some(minutes(1))).await;
        }
    }
    let (live, _events) = broadcast::channel(64);
    setup.run(&live, minutes(2)).await;

    let (_, _, alerts) = send(&setup.app, Method::GET, "/api/v0/alerts", None).await;
    let alert_of: BTreeMap<String, Value> = alerts["alerts"]
        .as_array()
        .expect("a list")
        .iter()
        .filter(|alert| alert["monitor_id"] == LOOP)
        .map(|alert| {
            let state = &alert["state"];
            let session = state["target"]["group"][0]["value"]
                .as_str()
                .expect("a session")
                .to_owned();
            (session, state["alert_id"].clone())
        })
        .collect();
    assert_eq!(alert_of.len(), 2, "{alerts}");
    let kept = matches_of(&setup.app, LOOP).await;
    let rows = kept["runs"][0]["retention"]["rows"]
        .as_array()
        .expect("a list");
    assert_eq!(rows.len(), 2, "{kept}");
    for row in rows {
        let session = row["cells"][0].as_str().expect("a session");
        assert_eq!(row["alert_id"], alert_of[session], "{row}");
    }
}

// A run that returns more than 100 rows keeps its first 100 and counts every one; it stays for
// the run log's 7 days from when it ran, and goes on the first pass past them.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_run_keeps_its_first_100_rows_and_goes_after_7_days() {
    let setup = Setup::seeded().await;
    // 150 sessions each loop on one turn: three failed calls of one tool and its arguments.
    client_on(&setup.database)
        .query(
            "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, turn_id, \
             start_time, name, kind, category, arguments_digest, status) \
             SELECT {tenant:UUID}, toFixedString(unhex(leftPad(hex(number), 32, '0')), 16), \
                fromUnixTimestamp64Nano({at_ns:Int64}, 'UTC'), {stream:String}, \
                toFixedString(unhex(leftPad(hex(intDiv(number, 3) + 1000), 32, '0')), 16), \
                toFixedString(unhex(leftPad(hex(intDiv(number, 3) + 1000), 32, '0')), 16), \
                fromUnixTimestamp64Nano({at_ns:Int64}, 'UTC'), 'Bash', 'builtin', 'shell', 1, \
                'error' \
             FROM numbers(450)",
        )
        .param("tenant", setup.tenant.to_string())
        .param("at_ns", nanos(start()))
        .param("stream", CLAUDE)
        .execute()
        .await
        .expect("inserts the tool calls");
    let (live, _events) = broadcast::channel(256);
    setup.run(&live, minutes(2)).await;

    let kept = matches_of(&setup.app, LOOP).await;
    let run = &kept["runs"][0];
    assert_eq!(run["retention"]["row_count"], 150, "{run}");
    assert_eq!(run["retention"]["rows_kept"], 100);
    let ordinals: Vec<u64> = run["retention"]["rows"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|row| row["ordinal"].as_u64().expect("an ordinal"))
        .collect();
    assert_eq!(ordinals, (0..100).collect::<Vec<u64>>());

    // Read at each pass's time, past which the run log's TTL would drop the run as it lands.
    let ran = minutes(2) + TimeDelta::days(7);
    let before = ran - TimeDelta::minutes(1);
    setup.run(&live, before).await;
    let kept = matches_at(&setup, LOOP, before).await;
    assert_eq!(kept["runs"], json!([run]), "{kept}");
    let after = ran + TimeDelta::minutes(1);
    setup.run(&live, after).await;
    let expired = matches_at(&setup, LOOP, after).await;
    let [listed] = expired["runs"].as_array().expect("a list").as_slice() else {
        panic!("the run is still listed: {expired}");
    };
    assert_eq!(listed["scheduled_at"], run["scheduled_at"]);
    assert_eq!(listed["retention"], json!({ "kind": "expired" }));
}

// A run due long before it ran, as after the server was down for over a week, stays the run log's
// 7 days from when it ran, not from when it was due.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_run_due_over_7_days_before_it_ran_stays_7_days_from_when_it_ran() {
    let setup = Setup::seeded().await;
    let (session, turn) = (hex_id(), hex_id());
    let call = ToolCall::bash(&session, &turn, start());
    for _ in 0..3 {
        setup.tool_call(&call, Some(minutes(1))).await;
    }
    let due = minutes(2) - TimeDelta::days(8);
    execute_as_owner(
        &setup.app.stores.postgres,
        &format!(
            "INSERT INTO monitor_schedules (tenant_id, monitor_id, next_at) \
             VALUES ('{}', '{LOOP}', '{}')",
            setup.tenant,
            rfc3339(due)
        ),
    )
    .await;
    let (live, _events) = broadcast::channel(64);
    setup.run(&live, minutes(2)).await;

    setup.run(&live, minutes(30)).await;
    let kept = matches_of(&setup.app, LOOP).await;
    let overdue = kept["runs"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|run| {
            run["scheduled_at"]
                .as_str()
                .and_then(|at| at.parse::<DateTime<Utc>>().ok())
                == Some(due)
        })
        .unwrap_or_else(|| panic!("the overdue run stays: {kept}"));
    assert_eq!(
        overdue["retention"]["rows"][0]["cells"][0],
        session.as_str()
    );
}

// A run takes its fence generation before its query, so a purge that ends while the query waits,
// here on a replay's swap, withholds the run's rows; the next run, begun after the end, keeps
// them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn a_loops_run_whose_query_began_before_a_purge_ended_keeps_no_rows() {
    let setup = Arc::new(Setup::seeded().await);
    let (session, turn) = (hex_id(), hex_id());
    let call = ToolCall::bash(&session, &turn, start());
    for _ in 0..3 {
        setup.tool_call(&call, Some(minutes(1))).await;
    }
    let postgres = &setup.app.stores.postgres;
    let harness: HarnessKind = "claude-code".parse().expect("a harness");
    let purged = SessionId::from_bytes(random().to_be_bytes());
    let started = postgres
        .start_session_purge(setup.tenant, &harness, purged, "local")
        .await
        .expect("starts the purge");
    let purge = postgres
        .read_purge(setup.tenant, started.key)
        .await
        .expect("reads the purge")
        .expect("the purge");

    // Only the loop runs, so the run that waits on the swap is its.
    execute_as_owner(
        postgres,
        &format!(
            "INSERT INTO monitor_schedules (tenant_id, monitor_id, next_at) \
             SELECT tenant_id, monitor_id, '2100-01-01' FROM monitors \
             WHERE monitor_id <> '{LOOP}'"
        ),
    )
    .await;
    let (live, _events) = broadcast::channel(64);
    let swap = postgres.exclude_monitor_runs().await.expect("locks");
    let run = {
        let (setup, live) = (Arc::clone(&setup), live.clone());
        tokio::spawn(async move { setup.run(&live, minutes(2)).await })
    };
    wait_for_blocked_advisory_lock(postgres).await;
    postgres.end_purge(started.replay).await.expect("ends");
    swap.release().await.expect("releases");
    run.await.expect("the run goes ahead once the swap is done");
    let kept = matches_of(&setup.app, LOOP).await;
    let [run] = kept["runs"].as_array().expect("a list").as_slice() else {
        panic!("one kept run: {kept}");
    };
    assert_eq!(run["retention"]["kind"], "withheld", "{run}");
    assert_eq!(run["retention"]["row_count"], 1);
    let since: DateTime<Utc> = run["retention"]["since"]
        .as_str()
        .expect("a time")
        .parse()
        .expect("RFC 3339");
    assert_eq!(since, purge.requested_at);
    assert!(run["retention"].get("rows").is_none(), "{run}");

    setup.run(&live, minutes(30)).await;
    let kept = matches_of(&setup.app, LOOP).await;
    let newest = &kept["runs"][0];
    assert_eq!(newest["retention"]["kind"], "kept", "{kept}");
    assert_eq!(newest["retention"]["rows"][0]["cells"][0], session.as_str());
}

// The list names each run of the run log that returned rows and judged them, a write's failure
// included, newest first, a page at a time; a run that returned none, or whose query failed or
// whose rows didn't fit, isn't listed. With no record, a run reads as expired once it ran before
// the days runs are kept, and as not kept until then.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_matches_list_names_each_judged_run_that_returned_rows_a_page_at_a_time() {
    let setup = Setup::seeded().await;
    for (at, status, groups_returned) in [
        (10, "ok", 2),
        (20, "write_failed", 1),
        (30, "ok", 0),
        (40, "rows_unfit", 3),
        (50, "query_failed", 1),
        (60, "ok", 1),
    ] {
        record_loop_run(
            &setup.app,
            setup.tenant,
            minutes(at),
            status,
            groups_returned,
        )
        .await;
    }
    let listed = [60, 20, 10].map(|at| rfc3339(minutes(at)));

    let all = matches_of(&setup.app, LOOP).await;
    let runs = all["runs"].as_array().expect("a list");
    let due: Vec<&str> = runs
        .iter()
        .map(|run| run["scheduled_at"].as_str().expect("a time"))
        .collect();
    assert_eq!(due, listed, "{all}");
    for run in runs {
        assert_eq!(run["retention"], json!({ "kind": "not_kept" }), "{run}");
    }

    // One run a page: a page past its limit, or a token that doesn't move on, fails here.
    let mut paged = Vec::new();
    let mut next = format!("/api/v0/monitors/{LOOP}/matches?limit=1");
    for _ in 0..=listed.len() {
        let (status, _, page) = send(&setup.app, Method::GET, &next, None).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let [run] = page["runs"].as_array().expect("a list").as_slice() else {
            panic!("one run a page: {page}");
        };
        paged.push(run.clone());
        let Some(token) = page["next_page_token"].as_str() else {
            break;
        };
        next = format!("/api/v0/monitors/{LOOP}/matches?limit=1&page_token={token}");
    }
    assert_eq!(Value::Array(paged), all["runs"]);

    // A microsecond past the oldest run's horizon, it alone has expired.
    let horizon = minutes(10) + TimeDelta::days(7) + TimeDelta::microseconds(1);
    let later = matches_at(&setup, LOOP, horizon).await;
    let retentions: Vec<&Value> = later["runs"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|run| &run["retention"]["kind"])
        .collect();
    assert_eq!(
        retentions,
        [&json!("not_kept"), &json!("not_kept"), &json!("expired")]
    );
}

// The run log keeps a due time's nanoseconds and the store its microseconds, so a run due between
// two microseconds still finds its record.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_run_due_between_two_microseconds_reads_as_kept() {
    let setup = Setup::seeded().await;
    let due = minutes(10) + TimeDelta::nanoseconds(456_999);
    record_loop_run(&setup.app, setup.tenant, due, "ok", 1).await;
    let postgres = &setup.app.stores.postgres;
    let generation = postgres
        .take_fence_generation()
        .await
        .expect("takes a generation");
    let [looping, ..] = &CERTIFICATES;
    let session: SessionId = hex_id().parse().expect("a session id");
    let run = match_run(
        setup.tenant,
        looping.monitor_id,
        looping.sql_sha256,
        due,
        generation,
        &[session],
    );
    postgres.keep_match_run(&run).await.expect("writes");

    let kept = matches_of(&setup.app, LOOP).await;
    assert_eq!(kept["runs"][0]["retention"]["kind"], "kept", "{kept}");
}

// A run whose record a runner pass deletes while the list reads it reads as expired, not as not
// kept: the list takes its horizon once it has read the records, at or after the pass's time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn a_run_whose_record_expires_during_the_read_reads_as_expired() {
    let setup = Arc::new(Setup::seeded().await);
    let due = minutes(10);
    record_loop_run(&setup.app, setup.tenant, due, "ok", 1).await;
    let postgres = &setup.app.stores.postgres;
    let generation = postgres
        .take_fence_generation()
        .await
        .expect("takes a generation");
    let [looping, ..] = &CERTIFICATES;
    let session: SessionId = hex_id().parse().expect("a session id");
    let run = match_run(
        setup.tenant,
        looping.monitor_id,
        looping.sql_sha256,
        due,
        generation,
        &[session],
    );
    postgres.keep_match_run(&run).await.expect("writes");

    // The list's clock reads a day after the run until a pass a week later deletes its record
    // while the list waits to read it.
    let clock = Arc::new(Mutex::new(due + TimeDelta::days(1)));
    let mut held = HeldTable::take(postgres, "monitor_match_runs").await;
    let read = {
        let (setup, clock) = (Arc::clone(&setup), Arc::clone(&clock));
        tokio::spawn(async move {
            let page = PageParams {
                page_token: None,
                limit: None,
            };
            let monitor_id = LOOP.parse().expect("a monitor id");
            let now = || *clock.lock().expect("an unpoisoned clock");
            read_match_history(&setup.app, setup.tenant, monitor_id, &page, now).await
        })
    };
    wait_for_blocked_table_lock(postgres).await;
    *clock.lock().expect("an unpoisoned clock") = due + TimeDelta::days(8);
    held.execute("DELETE FROM monitor_match_runs").await;
    held.commit().await;

    let history = read.await.expect("joins").expect("lists the runs");
    let listed = serde_json::to_value(history).expect("serializes");
    assert_eq!(
        listed["runs"][0]["retention"],
        json!({ "kind": "expired" }),
        "{listed}"
    );
}

// A run whose rows failed to write is listed as not kept between the runs before and after it,
// each with its own kept rows, and a later run that returned no row is neither listed nor kept.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_loops_run_whose_rows_failed_to_write_is_listed_as_not_kept() {
    let setup = Setup::seeded().await;
    let (session, turn) = (hex_id(), hex_id());
    let call = ToolCall::bash(&session, &turn, start());
    for _ in 0..3 {
        setup.tool_call(&call, Some(minutes(1))).await;
    }
    // Only the run at minute 30 fails to write its record.
    execute_as_owner(
        &setup.app.stores.postgres,
        &format!(
            "ALTER TABLE monitor_match_runs ADD CONSTRAINT refuse \
             CHECK (ran_at <> '{}') NOT VALID",
            rfc3339(minutes(30))
        ),
    )
    .await;
    let (live, _events) = broadcast::channel(64);
    for at in [2, 30, 45, 200] {
        setup.run(&live, minutes(at)).await;
    }

    let (_, _, ran) = send(
        &setup.app,
        Method::GET,
        &format!("/api/v0/monitors/{LOOP}/runs"),
        None,
    )
    .await;
    let groups: Vec<&Value> = ran["runs"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|run| &run["groups_returned"])
        .collect();
    assert_eq!(
        groups,
        [&json!(0), &json!(1), &json!(1), &json!(1)],
        "{ran}"
    );
    let kept = matches_of(&setup.app, LOOP).await;
    let [newest, failed, oldest] = kept["runs"].as_array().expect("a list").as_slice() else {
        panic!("the three runs that returned rows: {kept}");
    };
    assert_eq!(failed["ran_at"], rfc3339(minutes(30)));
    assert_eq!(failed["retention"], json!({ "kind": "not_kept" }));
    for (run, at) in [(newest, 45), (oldest, 2)] {
        assert_eq!(run["ran_at"], rfc3339(minutes(at)));
        assert_eq!(run["retention"]["kind"], "kept", "{run}");
        let [row] = run["retention"]["rows"]
            .as_array()
            .expect("rows")
            .as_slice()
        else {
            panic!("the session's row: {run}");
        };
        assert!(
            row["cells"]
                .as_array()
                .expect("cells")
                .contains(&json!(session)),
            "{row}"
        );
    }

    // The tenant's only records are the loop's kept runs': no run that returned no row keeps one,
    // the loop's at minute 200 or the other built-in monitors' at each pass.
    let records: CompiledQuery<Value> = CompiledQuery::new(
        "SELECT ran_at FROM monitor_match_runs ORDER BY ran_at",
        Vec::new(),
    );
    let ran_at: Vec<DateTime<Utc>> = setup
        .app
        .stores
        .postgres
        .fetch(setup.tenant, &records)
        .await
        .expect("reads the records")
        .iter()
        .map(|record| {
            record["ran_at"]
                .as_str()
                .expect("a time")
                .parse()
                .expect("RFC 3339")
        })
        .collect();
    assert_eq!(ran_at, [minutes(2), minutes(45)]);
}

// A run keeps its rows before the run log records it, so a run the list names has finished its
// capture: while its write waits on a purge's end, the run log doesn't list it yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn the_run_log_lists_a_loops_run_once_it_has_kept_its_rows() {
    let setup = Arc::new(Setup::seeded().await);
    let (session, turn) = (hex_id(), hex_id());
    let call = ToolCall::bash(&session, &turn, start());
    for _ in 0..3 {
        setup.tool_call(&call, Some(minutes(1))).await;
    }
    let postgres = &setup.app.stores.postgres;
    let held = HeldMonitorMatches::take(postgres, setup.tenant).await;
    let (live, _events) = broadcast::channel(64);
    let run = {
        let (setup, live) = (Arc::clone(&setup), live.clone());
        tokio::spawn(async move { setup.run(&live, minutes(2)).await })
    };
    wait_for_blocked_advisory_lock(postgres).await;
    let runs_uri = format!("/api/v0/monitors/{LOOP}/runs");
    let (_, _, ran) = send(&setup.app, Method::GET, &runs_uri, None).await;
    assert_eq!(ran["runs"], json!([]), "{ran}");

    held.release().await;
    run.await.expect("the run goes ahead once the lock is free");
    let (_, _, ran) = send(&setup.app, Method::GET, &runs_uri, None).await;
    assert_eq!(ran["runs"].as_array().expect("a list").len(), 1, "{ran}");
    let kept = matches_of(&setup.app, LOOP).await;
    assert_eq!(kept["runs"][0]["retention"]["kind"], "kept", "{kept}");
}
