//! The messages' tests against the dev stores, run with `just test-int scry-server`: each saves an
//! address through the API in a database of its own, lets the monitor runner and the open waits
//! make messages, and reads what arrives at a local receiver.
#![expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use chrono::{DateTime, TimeDelta, Utc};
use scry_agent::{LiveSession, StateTable};
use scry_query::{CompiledQuery, Statement};
use scry_schema::{HarnessKind, SessionId};
use scry_store::test_util::{DedicatedDatabase, site_tenant};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::sync::watch;
use tokio_util::task::TaskTracker;
use tower::ServiceExt as _;

use super::now;
use super::outbox::{deliver_next, old_statement, queue_waits};
use super::receiver::Receiver;
use crate::monitors::run_tenant;
use crate::stored_tests::{app_with, stores_on};
use crate::{App, router};

/// The setting's endpoint.
const NOTIFICATIONS: &str = "/api/v0/notifications";

/// Two sessions, as the API spells their ids.
const SESSION: &str = "000000000000000000000000000000a1";
const OTHER_SESSION: &str = "000000000000000000000000000000a2";

/// The message that the test's alert fired, and the one that it resolved, by title.
const FIRED: &str = "🔴 Critical: Test alert";
const RESOLVED: &str = "🟢 Resolved: Test alert";
const WAITING: &str = "Claude Code is waiting for you";

/// One test's server, the receiver its messages go to, and when it began.
struct Setup {
    states: watch::Sender<Arc<StateTable>>,
    database: DedicatedDatabase,
    app: Arc<App>,
    receiver: Receiver,
    started_at: DateTime<Utc>,
}

/// The API's state on `database`, as a server that starts on it holds it.
async fn app_on(database: &DedicatedDatabase) -> Arc<App> {
    let stores = Arc::new(stores_on((**database).clone()).await);
    let registry = crate::features::registry().expect("valid definitions");
    app_with(stores, site_tenant(), registry)
}

/// Sends `method` to `uri` with `body` from the web app's page, returning the status and the body
/// as text.
async fn send(app: &Arc<App>, method: &str, uri: &str, body: &Value) -> (StatusCode, String) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "http://localhost:4320")
        .body(Body::from(body.to_string()))
        .expect("a valid request");
    let response = router(Arc::clone(app))
        .oneshot(request)
        .await
        .expect("the router is infallible");
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("reads the body");
    (status, String::from_utf8(body.to_vec()).expect("UTF-8"))
}

/// Sends the messages of the server `app` that are due at `at`, as its loop does.
async fn deliver(app: &Arc<App>, at: DateTime<Utc>) {
    let attempts = TaskTracker::new();
    for settings in super::fetch_settings(app, site_tenant()).await.unwrap() {
        while deliver_next(app, &attempts, site_tenant(), settings.destination_id, at)
            .await
            .expect("sends")
        {}
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_stale_live_table_cannot_recreate_a_purged_message() {
    let setup = Setup::new().await;
    setup.save("topic", false, true).await;
    setup.wait_at(1, SESSION, now());
    let store = &setup.app.stores.postgres;
    queue_waits(&setup.app, site_tenant(), now()).await.unwrap();
    assert_eq!(setup.kept().await, ["wait"]);
    let purge = store
        .start_session_purge(
            site_tenant(),
            &HarnessKind::ClaudeCode,
            SESSION.parse().unwrap(),
            "local",
        )
        .await
        .unwrap();
    store.end_purge(purge.replay).await.unwrap();
    assert_eq!(setup.waits_arrived(1).await, []);
    assert_eq!(setup.kept().await, Vec::<String>::new());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_claim_rechecks_the_question_switch_and_a_snooze_after_reading() {
    use super::outbox::{claim_statement, due_query};
    let setup = Setup::new().await;
    setup.save("topic", false, true).await;
    setup.wait_at(1, SESSION, now());
    let tenant = site_tenant();
    let pg = &setup.app.stores.postgres;
    queue_waits(&setup.app, tenant, now()).await.unwrap();
    let uri = setup.destination().await;
    let id = uri.rsplit('/').next().unwrap().parse().unwrap();
    let at = setup.at(1);
    let settings = |include| json!({"address":null,"format":"ntfy","name":"","alerts":"none","sends_waits":true,"include_question":include});
    assert_eq!(
        send(&setup.app, "PUT", &uri, &settings(true)).await.0,
        StatusCode::OK
    );
    for (method, path, body) in [
        ("PUT", uri.as_str(), settings(false)),
        (
            "POST",
            "/api/v0/notifications/snooze",
            json!({"id":format!("{:032x}",1),"hours":1}),
        ),
    ] {
        let due = pg
            .fetch(
                tenant,
                &due_query(id, at, &super::outbox::current_waits(&setup.app, tenant)),
            )
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert!(send(&setup.app, method, path, &body).await.0.is_success());
        assert_eq!(
            pg.execute(tenant, &claim_statement(&due, at))
                .await
                .unwrap(),
            0,
            "{path}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_crash_after_claiming_delays_a_retry_and_replacing_the_address_drops_it() {
    use super::outbox::{claim_statement, current_waits, due_query};
    let setup = Setup::new().await;
    setup.save("original", false, true).await;
    setup.wait_at(1, SESSION, now());
    let tenant = site_tenant();
    let at = setup.at(1);
    queue_waits(&setup.app, tenant, at).await.unwrap();
    let uri = setup.destination().await;
    let id = uri.rsplit('/').next().unwrap().parse().unwrap();
    let pg = &setup.app.stores.postgres;
    let due = pg
        .fetch(
            tenant,
            &due_query(id, at, &current_waits(&setup.app, tenant)),
        )
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(
        pg.execute(tenant, &claim_statement(&due, at))
            .await
            .unwrap(),
        1
    );
    // No result was recorded. Even a clock that moved backwards cannot claim the same attempt.
    deliver(&setup.app, at - TimeDelta::seconds(1)).await;
    deliver(&setup.app, at + TimeDelta::seconds(29)).await;
    assert_eq!(setup.receiver.drain(), []);
    setup.receiver.answer(StatusCode::SERVICE_UNAVAILABLE);
    deliver(&setup.app, at + TimeDelta::seconds(30)).await;
    assert_eq!(setup.titles(), [at_path("original", WAITING)]);
    let replacement = json!({"address":format!("{}/replacement",setup.receiver.url),"name":"","alerts":"none","sends_waits":true,"format":"ntfy"});
    assert_eq!(
        send(&setup.app, "PUT", &uri, &replacement).await.0,
        StatusCode::OK
    );
    assert_eq!(setup.waits_arrived(3).await, []);
    assert_eq!(setup.kept().await, Vec::<String>::new());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn missing_evidence_on_one_pass_does_not_lose_a_live_prompt() {
    let setup = Setup::new().await;
    setup.save("topic", false, true).await;
    let since = now();
    setup.wait_at(1, SESSION, since);
    queue_waits(&setup.app, site_tenant(), since).await.unwrap();
    setup.answered(SESSION);
    queue_waits(&setup.app, site_tenant(), since).await.unwrap();
    setup.wait_at(1, SESSION, since);
    assert_eq!(setup.waits_arrived(1).await, [at_path("topic", WAITING)]);
    assert_eq!(setup.waits_arrived(2).await, []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_second_start_keeps_saved_destinations_and_a_second_tab_keeps_its_lease() {
    let setup = Setup::new().await;
    // Restore the schema of a populated install from before notifications. A later monitor
    // migration may already be present, so this exercises inserting the missing file in order.
    let pg = &setup.app.stores.postgres;
    for statement in [
        "DROP VIEW notification_purges",
        "DROP TABLE notifications, notification_pages, notification_settings",
        "DELETE FROM _sqlx_migrations WHERE version=20261230221328",
    ] {
        scry_store::test_util::execute_as_owner(pg, statement).await;
    }
    pg.migrate().await.unwrap();
    setup.save("topic", false, true).await;
    setup.app.stores.postgres.migrate().await.unwrap();
    setup.wait_at(1, SESSION, now());
    for (tab, revision, session) in [
        (1, 1, Some(SESSION)),
        (2, 1, Some(SESSION)),
        (1, 2, None),
        (1, 1, Some(SESSION)),
    ] {
        let body = json!({"tab_id":format!("{tab:032x}"),"revision":revision,"session_id":session});
        assert_eq!(
            send(&setup.app, "PUT", "/api/v0/notifications/page", &body)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
    }
    queue_waits(&setup.app, site_tenant(), now()).await.unwrap();
    deliver(&setup.app, now() + TimeDelta::seconds(5)).await;
    assert_eq!(setup.receiver.drain(), []);
    deliver(&setup.app, now() + TimeDelta::seconds(10)).await;
    assert_eq!(setup.titles(), [at_path("topic", WAITING)]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn sending_a_test_needs_a_signed_in_caller_and_the_apps_origin() {
    let setup = Setup::new().await;
    let api = crate::sign_in::api_behind_sign_in(
        router(Arc::clone(&setup.app)),
        &crate::SignInKey::new("synthetic"),
    );
    let post = |uri: &str| {
        Request::post(uri)
            .header(header::HOST, "localhost:4320")
            .header(header::CONTENT_TYPE, "application/json")
    };
    let login = post("/api/v0/sign-in")
        .body(Body::from(r#"{"key":"synthetic"}"#))
        .unwrap();
    let response = api.clone().oneshot(login).await.unwrap();
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    for (origin, credentials, expected) in [
        ("http://localhost:4320", "", StatusCode::UNAUTHORIZED),
        ("http://localhost:4321", cookie, StatusCode::FORBIDDEN),
        ("http://localhost:4320", cookie, StatusCode::OK),
    ] {
        let body = json!({"address":format!("{}/topic",setup.receiver.url),"format":"json"});
        let request = post("/api/v0/notifications/test")
            .header(header::ORIGIN, origin)
            .header(header::COOKIE, credentials)
            .body(Body::from(body.to_string()))
            .unwrap();
        assert_eq!(
            api.clone().oneshot(request).await.unwrap().status(),
            expected
        );
        assert_eq!(
            setup.receiver.drain().len(),
            usize::from(expected.is_success())
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn fifty_live_questions_queue_once_and_only_for_a_saved_destination() {
    let setup = Setup::new().await;
    for id in 1..=50 {
        setup.wait(id, &format!("{id:032x}"), 1);
    }
    for expected in [0, 50] {
        queue_waits(&setup.app, site_tenant(), setup.at(2))
            .await
            .unwrap();
        #[expect(
            clippy::disallowed_methods,
            reason = "measure the cost of queuing a snapshot"
        )]
        let start = tokio::time::Instant::now();
        for _ in 0..10 {
            queue_waits(&setup.app, site_tenant(), setup.at(2))
                .await
                .unwrap();
        }
        #[expect(clippy::print_stderr, reason = "report the cost of queuing a snapshot")]
        {
            eprintln!("{expected} rows, 10 snapshots: {:?}", start.elapsed());
        }
        assert_eq!(setup.kept().await.len(), expected);
        if expected == 0 {
            setup.save("topic", false, true).await;
        }
    }
}

impl Setup {
    /// A server with no address saved.
    async fn new() -> Self {
        let database = DedicatedDatabase::new("notifications");
        let mut app = app_on(&database).await;
        let states = watch::Sender::new(Arc::new(StateTable::default()));
        Arc::get_mut(&mut app).unwrap().states.tables = states.subscribe();
        Self {
            states,
            database,
            app,
            receiver: Receiver::start().await,
            started_at: now(),
        }
    }

    /// `minutes` after the test began.
    fn at(&self, minutes: i64) -> DateTime<Utc> {
        self.started_at + TimeDelta::minutes(minutes)
    }

    /// Saves `path` at the receiver as the address of the messages `sends_alerts` and `sends_waits`
    /// name.
    async fn save(&self, path: &str, sends_alerts: bool, sends_waits: bool) {
        let body = json!({
            "address": format!("{}/{path}", self.receiver.url),
            "format": "ntfy",
            "alerts": if sends_alerts{"all"}else{"none"},"name":"",
            "sends_waits": sends_waits,
        });
        let (status, answer) = send(&self.app, "POST", NOTIFICATIONS, &body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }

    /// Creates a monitor whose alert fires on each run that ends before `minutes` and resolves on
    /// the first one after.
    async fn monitor(&self, minutes: i64) -> String {
        self.custom_monitor(minutes, |_| {}).await
    }

    async fn custom_monitor(&self, minutes: i64, configure: impl FnOnce(&mut Value)) -> String {
        let until = self.at(minutes).timestamp_nanos_opt().expect("in range");
        let mut monitor = json!({
            "name": "Test alert",
            "condition": {
                "kind": "threshold",
                "comparison": "at_least",
                "thresholds": { "critical": { "value": 3.0, "resolve_at": null }, "warning": null },
                "min_count": 0,
            },
            "query": {
                "source": "sql",
                "sql": "SELECT 'codex' AS harness, 'private-command' AS command, \
                    if(toInt64(getSetting('SQL_scry_to')) < {until:Int64}, 5, 0) AS value",
                "parameters": [{
                    "name": "until",
                    "type": "Int64",
                    "value": until.to_string(),
                    "default": "0",
                }],
            },
            "group_by": ["harness", "command"],
            "range_seconds": 60,
            "every_seconds": 60,
            "delay_seconds": 0,
            "trigger_after_runs": 1,
            "trigger_from_runs": 1,
            "on_no_data": "keep",
            "is_per_group": true,
            "disabled_until": null,
            "category": "behaviour",
            "setting_key": null,
            "description": "",
            "is_enabled": true,
        });
        configure(&mut monitor);
        let (status, answer) = send(&self.app, "POST", "/api/v0/monitors", &monitor).await;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
        let created: Value = serde_json::from_str(&answer).unwrap();
        format!("/api/v0/monitors/{}", created["id"].as_str().unwrap())
    }

    /// Runs the monitor on the server `app` at `minutes`.
    async fn run(&self, app: &App, minutes: i64) {
        let live = broadcast::Sender::new(16);
        run_tenant(app, &live, site_tenant(), self.at(minutes))
            .await
            .expect("runs");
    }

    /// The titles of the messages that arrive at `minutes`, each with where it went.
    async fn arrived(&self, minutes: i64) -> Vec<(String, String)> {
        deliver(&self.app, self.at(minutes)).await;
        self.titles()
    }

    /// The titles of the messages that arrived since the last look, each with where it went.
    fn titles(&self) -> Vec<(String, String)> {
        self.receiver
            .drain()
            .into_iter()
            .filter(|received| received.method == axum::http::Method::POST)
            .map(|received| (received.path, received.headers["title"].clone()))
            .collect()
    }

    fn update(&self, change: impl FnOnce(&mut StateTable)) {
        self.states.send_modify(|previous| {
            let mut table = StateTable {
                number: previous.number + 1,
                sessions: previous.sessions.clone(),
            };
            change(&mut table);
            *previous = Arc::new(table);
        });
    }
    fn wait(&self, wait: u128, session: &str, minutes: i64) {
        self.wait_at(wait, session, self.at(minutes));
    }

    fn wait_at(&self, wait: u128, session: &str, since: DateTime<Utc>) {
        let id = session.parse().unwrap();
        self.update(|table| {
            table.sessions.insert(
                id,
                LiveSession {
                    wait_id: Some(format!("{wait:032x}").parse().unwrap()),
                    wait_detail: None,
                    harness: HarnessKind::ClaudeCode,
                    native_id: "session".parse().unwrap(),
                    root: id,
                    state: scry_schema::SessionState::NeedsApproval {
                        since,
                        in_subagent: None,
                    },
                },
            );
        });
    }

    fn tool(&self, session: &str, tool: &str) {
        self.update(|table| {
            table
                .sessions
                .get_mut(&session.parse::<SessionId>().unwrap())
                .unwrap()
                .wait_detail = Some(tool.into());
        });
    }

    fn answered(&self, session: &str) {
        self.update(|table| {
            table
                .sessions
                .remove(&session.parse::<SessionId>().unwrap());
        });
    }

    async fn waits_arrived(&self, minutes: i64) -> Vec<(String, String)> {
        queue_waits(&self.app, site_tenant(), self.at(minutes))
            .await
            .expect("queues");
        self.arrived(minutes).await
    }

    /// Mutes the subject of `kind` whose id is `id`.
    async fn mute(&self, kind: &str, id: &str) {
        let mute = json!({ "subject": { "kind": kind, "id": id }, "muted_until": null });
        let (status, answer) = send(&self.app, "POST", "/api/v0/attention/mutes", &mute).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    }

    /// The kinds of the messages kept, by when each was queued.
    async fn kept(&self) -> Vec<String> {
        let query = CompiledQuery::<Value>::new(
            "SELECT kind FROM notifications ORDER BY created_at",
            vec![],
        );
        self.app
            .stores
            .postgres
            .fetch(site_tenant(), &query)
            .await
            .expect("reads")
            .into_iter()
            .map(|row| row["kind"].as_str().expect("text").to_owned())
            .collect()
    }

    async fn destination(&self) -> String {
        let (_, body) = send(&self.app, "GET", NOTIFICATIONS, &Value::Null).await;
        let list: Value = serde_json::from_str(&body).unwrap();
        format!(
            "{NOTIFICATIONS}/{}",
            list["destinations"][0]["destination_id"].as_str().unwrap()
        )
    }

    /// What Settings reads of the last attempt.
    async fn last_delivery(&self) -> Value {
        let (_, answer) = send(&self.app, "GET", NOTIFICATIONS, &Value::Null).await;
        let answer: Value = serde_json::from_str(&answer).expect("JSON");
        answer["destinations"][0]["last_delivery"].clone()
    }
}

/// `title` as it arrives at `path`.
fn at_path(path: &str, title: &str) -> (String, String) {
    (format!("/{path}"), title.to_owned())
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_alert_is_sent_once_across_a_restart_and_once_more_when_it_resolves() {
    let mut setup = Setup::new().await;
    let origin = ["https://workstation", "example-tailnet", "ts", "net"].join(".");
    let serve = super::Serve::new(Some(4320));
    *serve.cache.lock().await = Some(super::Lookup {
        origin: Some(origin.clone()),
        until: now() + TimeDelta::minutes(1),
    });
    Arc::get_mut(&mut setup.app).unwrap().serve = serve;
    setup.save("topic", true, true).await;
    setup.monitor(10).await;

    setup.run(&setup.app, 1).await;
    deliver(&setup.app, setup.at(1)).await;
    let mut received = setup.receiver.drain();
    assert_eq!(received.len(), 1);
    let received = received.pop().expect("one");
    assert_eq!(received.headers["title"], FIRED);
    let click = &received.headers["click"];
    assert!(click.starts_with(&format!("{origin}/monitors/")), "{click}");
    // The command it fired for isn't a name, so the message leaves it out.
    assert!(
        received
            .body
            .starts_with("command: open scry to see it, Codex: 5, threshold 3\nFired just now"),
        "{}",
        received.body
    );

    // The alert still fires on a server that starts anew, which sends nothing again.
    let restarted = app_on(&setup.database).await;
    setup.run(&restarted, 2).await;
    deliver(&restarted, setup.at(60)).await;
    assert_eq!(setup.titles(), []);

    setup.run(&restarted, 11).await;
    for minutes in [61, 120] {
        deliver(&restarted, setup.at(minutes)).await;
    }
    assert_eq!(setup.titles(), [at_path("topic", RESOLVED)]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn two_servers_send_a_message_once() {
    let setup = Setup::new().await;
    setup.save("topic", true, false).await;
    setup.monitor(10).await;
    let other = app_on(&setup.database).await;
    let at = setup.at(1);
    tokio::join!(setup.run(&setup.app, 1), setup.run(&other, 1));
    tokio::join!(
        deliver(&setup.app, at),
        deliver(&other, at),
        deliver(&setup.app, at),
        deliver(&other, at),
    );
    assert_eq!(setup.titles(), [at_path("topic", FIRED)]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_send_is_retried_until_it_arrives() {
    let setup = Setup::new().await;
    setup.save("topic", true, false).await;
    setup.monitor(10).await;
    setup.receiver.answer(StatusCode::SERVICE_UNAVAILABLE);
    setup.run(&setup.app, 1).await;

    let failed_at = setup.at(1);
    deliver(&setup.app, failed_at).await;
    assert_eq!(setup.titles(), [at_path("topic", FIRED)]);
    let last = setup.last_delivery().await;
    assert_eq!(
        last["error"],
        "The service failed (status 503). Try again in a few minutes."
    );

    // It resolves meanwhile, which waits for the message that it fired.
    setup.run(&setup.app, 11).await;
    deliver(&setup.app, failed_at + TimeDelta::seconds(29)).await;
    assert_eq!(setup.titles(), []);
    setup.receiver.answer(StatusCode::OK);
    deliver(&setup.app, setup.at(12)).await;
    assert_eq!(
        setup.titles(),
        [at_path("topic", FIRED), at_path("topic", RESOLVED)]
    );
    assert_eq!(setup.last_delivery().await["error"], Value::Null);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_message_is_given_up_a_day_after_its_event_and_no_resolution_follows_it() {
    let setup = Setup::new().await;
    setup.save("topic", true, false).await;
    setup.monitor(10).await;
    setup.receiver.answer(StatusCode::SERVICE_UNAVAILABLE);
    setup.run(&setup.app, 1).await;
    for minutes in 1..24 * 60 {
        deliver(&setup.app, setup.at(minutes)).await;
    }
    // 1, 1.5, 2.5, 4.5, … minutes in: 7 attempts in the first hour, then one an hour.
    let attempts = setup.titles();
    assert!((25..=31).contains(&attempts.len()), "{}", attempts.len());

    setup.run(&setup.app, 24 * 60 - 1).await;
    setup.receiver.answer(StatusCode::OK);
    for minutes in [24 * 60 + 1, 25 * 60, 47 * 60] {
        assert_eq!(setup.arrived(minutes).await, []);
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn nothing_from_before_the_address_was_saved_is_sent() {
    let setup = Setup::new().await;
    setup.monitor(10).await;
    // The alert fires, and a session waits, with no address; then one is saved.
    run_tenant(
        &setup.app,
        &broadcast::Sender::new(16),
        site_tenant(),
        setup.at(-1),
    )
    .await
    .expect("runs");
    setup.wait(1, SESSION, -1);
    setup.save("first", true, true).await;
    setup.run(&setup.app, 11).await;
    assert_eq!(setup.waits_arrived(12).await, []);

    // An alert sent to one address says nothing to the next, and neither does its resolution.
    let setup = Setup::new().await;
    setup.save("first", true, true).await;
    setup.monitor(10).await;
    setup.run(&setup.app, 1).await;
    assert_eq!(setup.arrived(1).await, [at_path("first", FIRED)]);
    let uri = setup.destination().await;
    let body = json!({"address":format!("{}/second",setup.receiver.url),"name":"","alerts":"all","sends_waits":true,"format":"ntfy"});
    assert_eq!(send(&setup.app, "PUT", &uri, &body).await.0, StatusCode::OK);
    setup.run(&setup.app, 11).await;
    assert_eq!(setup.arrived(12).await, []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_that_waits_two_minutes_is_sent_once_until_it_waits_again() {
    let setup = Setup::new().await;
    let body = json!({"address":format!("{}/topic",setup.receiver.url),"format":"ntfy","name":"","sends_waits":true,"wait_seconds":120,"alerts":"none"});
    assert_eq!(
        send(&setup.app, "POST", NOTIFICATIONS, &body).await.0,
        StatusCode::OK
    );
    let waiting = [at_path("topic", WAITING)];
    setup.wait(1, SESSION, 1);

    assert_eq!(setup.waits_arrived(2).await, []);
    assert_eq!(setup.waits_arrived(3).await, waiting);

    assert_eq!(setup.waits_arrived(10).await, []);
    setup.answered(SESSION);

    // A later wait is another one. A muted session's isn't sent.
    setup.wait(3, SESSION, 12);
    setup.wait(4, OTHER_SESSION, 12);
    setup.mute("session", OTHER_SESSION).await;
    assert_eq!(setup.waits_arrived(14).await, waiting);

    // Alerts are off, so one that fires isn't sent.
    setup.monitor(20).await;
    setup.run(&setup.app, 15).await;
    assert_eq!(setup.arrived(15).await, []);
}

// The link that joins an answer to its prompt comes only once the turn settles.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_prompt_answered_in_time_isnt_sent_while_the_tool_it_allowed_runs() {
    let setup = Setup::new().await;
    setup.save("topic", false, true).await;
    setup.wait(1, SESSION, 1);
    setup.answered(SESSION);
    assert_eq!(setup.waits_arrived(5).await, []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_wait_left_open_holds_back_no_later_one_of_its_session() {
    let setup = Setup::new().await;
    setup.save("topic", false, true).await;
    let waiting = [at_path("topic", WAITING)];
    // One prompt from before the address was saved, and one about a muted tool.
    setup.wait(1, SESSION, -60);
    setup.mute("tool", "claude-code/Muted").await;
    setup.wait(2, SESSION, 1);
    setup.tool(SESSION, "Muted");
    assert_eq!(setup.waits_arrived(4).await, []);
    setup.wait(3, SESSION, 5);
    assert_eq!(setup.waits_arrived(7).await, waiting);
    // Nobody answers it either: its process was killed, and the session resumed later.
    setup.wait(4, SESSION, 60);
    assert_eq!(setup.waits_arrived(62).await, waiting);
}

// Postgres refuses the character in the subject that a mute is looked up by.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_tool_whose_name_holds_a_nul_stops_no_message() {
    let setup = Setup::new().await;
    setup.save("topic", false, true).await;
    setup.wait(1, SESSION, 1);
    setup.tool(SESSION, "x\0y");
    setup.wait(2, OTHER_SESSION, 2);
    assert_eq!(setup.waits_arrived(4).await.len(), 2);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_cannot_hide_an_answer_or_delay_a_live_wait() {
    let setup = Setup::new().await;
    setup.save("topic", false, true).await;
    setup.wait(1, SESSION, 1);
    setup.wait(2, OTHER_SESSION, 1);
    let swap = setup
        .app
        .stores
        .postgres
        .exclude_monitor_runs()
        .await
        .unwrap();
    setup.answered(SESSION);
    assert_eq!(setup.waits_arrived(60).await, [at_path("topic", WAITING)]);
    swap.release().await.unwrap();
}

// The removal's transaction holds the setting's row until the monitor's and the attempt's wait on
// it, then deletes the row.
#[tokio::test]
#[ignore = "needs the services"]
async fn removing_the_address_fails_neither_an_alerts_change_nor_an_attempt_under_way() {
    let setup = Setup::new().await;
    setup.save("topic", true, false).await;
    setup.monitor(10).await;
    setup.run(&setup.app, 1).await;
    let removal = [
        "SELECT FROM notification_settings FOR UPDATE",
        "SELECT pg_sleep(2)",
        "DELETE FROM notification_settings",
    ]
    .map(|sql| Statement::new(sql, vec![]));
    let postgres = &setup.app.stores.postgres;
    let (removed, ()) = tokio::join!(postgres.execute_all(site_tenant(), &removal), async {
        // test-wait: start delivery half a second into the two-second Postgres lock interval.
        tokio::time::sleep(Duration::from_millis(500)).await;
        tokio::join!(deliver(&setup.app, setup.at(1)), setup.run(&setup.app, 11));
    });
    removed.expect("removes");
    let (_, answer) = send(&setup.app, "GET", "/api/v0/alerts", &Value::Null).await;
    let answer: Value = serde_json::from_str(&answer).expect("JSON");
    assert_eq!(answer["alerts"][0]["state"]["kind"], "resolved", "{answer}");
    assert_eq!(setup.kept().await, Vec::<String>::new());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn old_messages_and_a_purged_sessions_are_deleted_and_a_firing_alerts_stays() {
    let setup = Setup::new().await;
    let postgres = &setup.app.stores.postgres;
    setup.save("topic", true, true).await;
    setup.monitor(9 * 24 * 60).await;
    setup.run(&setup.app, 1).await;
    setup.wait(1, SESSION, 2);
    setup.wait(2, OTHER_SESSION, 3);
    assert_eq!(setup.waits_arrived(5).await.len(), 3);
    assert_eq!(setup.kept().await, ["alert_fired", "wait", "wait"]);

    let harness: HarnessKind = "claude-code".parse().expect("a harness");
    let session: SessionId = SESSION.parse().expect("an id");
    let purge = postgres
        .start_session_purge(site_tenant(), &harness, session, "local")
        .await
        .expect("starts");
    postgres.end_purge(purge.replay).await.expect("ends");
    assert_eq!(setup.kept().await, ["alert_fired", "wait"]);

    let clean = async |minutes: i64| {
        postgres
            .execute(site_tenant(), &old_statement(setup.at(minutes)))
            .await
            .expect("deletes");
        setup.kept().await
    };
    assert_eq!(clean(7 * 24 * 60).await, ["alert_fired", "wait"]);
    assert_eq!(clean(8 * 24 * 60).await, ["alert_fired"]);

    // The alert resolves after 9 days, which is still sent.
    setup.run(&setup.app, 9 * 24 * 60 + 1).await;
    assert_eq!(
        setup.arrived(9 * 24 * 60 + 1).await,
        [at_path("topic", RESOLVED)]
    );
    assert_eq!(clean(17 * 24 * 60).await, Vec::<String>::new());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn no_answer_holds_the_address_and_removing_it_ends_the_messages() {
    let setup = Setup::new().await;
    let address = format!("{}/secret-topic", setup.receiver.url);
    let new = |address: Value| {
        json!({
            "address": address,
            "format": "slack",
            "name":"","alerts":"all",
            "sends_waits": false,
        })
    };
    let test = json!({ "address": null, "format": "slack" });
    let test_uri = format!("{NOTIFICATIONS}/test");

    // With none saved, there is none to keep or to test, and text that is no address is refused
    // without repeating it.
    for (method, uri, body) in [
        ("POST", NOTIFICATIONS, new(Value::Null)),
        ("POST", &*test_uri, test.clone()),
        ("POST", NOTIFICATIONS, new(json!("ntfy.sh/secret-topic"))),
    ] {
        let (status, answer) = send(&setup.app, method, uri, &body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
        assert!(answer.contains("/address"), "{answer}");
        assert!(!answer.contains("secret"), "{answer}");
    }
    // A test needs no saved address, and leaves none.
    let given = json!({ "address": address, "format": "slack" });
    let (status, answer) = send(&setup.app, "POST", &test_uri, &given).await;
    assert_eq!(status, StatusCode::OK);
    assert!(answer.contains(r#""error":null"#), "{answer}");
    let [test]: [super::receiver::Received; 1] = setup.receiver.drain().try_into().unwrap();
    assert!(test.body.contains("No link is included"));
    assert!(!test.body.contains("localhost"));
    assert_eq!(
        send(&setup.app, "GET", NOTIFICATIONS, &Value::Null).await,
        (StatusCode::OK, r#"{"destinations":[]}"#.to_owned())
    );

    let mut answers = vec![send(&setup.app, "POST", NOTIFICATIONS, &new(json!(address))).await];
    let uri = setup.destination().await;
    let test = json!({"destination_id":uri.rsplit('/').next(),"format":"slack","address":null});
    setup.receiver.answer(StatusCode::FORBIDDEN);
    answers.push(send(&setup.app, "POST", &test_uri, &test).await);
    answers.push(send(&setup.app, "PUT", &uri, &new(Value::Null)).await);
    answers.push(send(&setup.app, "GET", NOTIFICATIONS, &Value::Null).await);
    for (status, answer) in &answers {
        assert_eq!(*status, StatusCode::OK, "{answer}");
        assert!(!answer.contains("secret"), "{answer}");
    }
    let (_, last) = answers.pop().expect("the setting");
    assert!(last.contains(r#""host":"127.0.0.1""#), "{last}");
    assert!(last.contains("status 403"), "{last}");

    setup.monitor(10).await;
    setup.run(&setup.app, 1).await;
    assert_eq!(setup.kept().await, ["alert_fired"]);
    let (status, _) = send(&setup.app, "DELETE", &uri, &Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(setup.kept().await, Vec::<String>::new());
    setup.receiver.drain();
    deliver(&setup.app, setup.at(2)).await;
    assert_eq!(setup.receiver.drain(), []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_permanent_refusal_does_not_block_another_destination_or_retry() {
    let setup = Setup::new().await;
    setup.save("ok", true, false).await;
    let failing = Receiver::start().await;
    failing.answer(StatusCode::NOT_FOUND);
    let body = json!({"address":format!("{}/secret",failing.url),"format":"json","name":"other","alerts":"all","sends_waits":false});
    assert_eq!(
        send(&setup.app, "POST", NOTIFICATIONS, &body).await.0,
        StatusCode::OK
    );
    setup.monitor(10).await;
    setup.run(&setup.app, 1).await;
    assert_eq!(setup.arrived(1).await, [at_path("ok", FIRED)]);
    assert_eq!(failing.drain().len(), 1);
    setup.run(&setup.app, 11).await;
    assert_eq!(setup.arrived(11).await, [at_path("ok", RESOLVED)]);
    assert_eq!(failing.drain(), []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_answer_cancels_the_retry_of_that_occurrence() {
    let setup = Setup::new().await;
    setup.save("topic", false, true).await;
    setup.wait(1, SESSION, 1);
    setup.receiver.answer(StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(setup.waits_arrived(3).await, [at_path("topic", WAITING)]);
    setup.answered(SESSION);
    assert_eq!(setup.waits_arrived(4).await, []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn only_a_recovery_reports_a_resolution() {
    for (method, patch) in [
        ("PATCH", json!({"is_enabled":false})),
        ("PATCH", json!({"disabled_until":"2999-01-01T00:00:00Z"})),
        ("DELETE", Value::Null),
    ] {
        let setup = Setup::new().await;
        setup.save("topic", true, false).await;
        let uri = setup.monitor(10).await;
        setup.run(&setup.app, 1).await;
        assert_eq!(setup.arrived(1).await, [at_path("topic", FIRED)]);
        let (status, response) = send(&setup.app, method, &uri, &patch).await;
        assert!(status.is_success(), "{response}");
        setup.run(&setup.app, 2).await;
        assert_eq!(setup.arrived(3).await, []);
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn twelve_groups_escalate_once_and_resolve_as_one_run() {
    let setup = Setup::new().await;
    let body = json!({"address":format!("{}/topic",setup.receiver.url),"format":"json","name":"","alerts":"critical","sends_waits":false});
    assert_eq!(
        send(&setup.app, "POST", NOTIFICATIONS, &body).await.0,
        StatusCode::OK
    );
    setup.custom_monitor(10,|monitor|{
    monitor["condition"]["thresholds"]["warning"]=json!({"value":1.0,"resolve_at":null});
    monitor["query"]["sql"]=json!("SELECT toString(number) AS harness, 'private-command' AS command, multiIf(toInt64(getSetting('SQL_scry_to')) < {until:Int64}-480000000000, 2, toInt64(getSetting('SQL_scry_to')) < {until:Int64}, 5, 0) AS value FROM numbers(12)");
 }).await;
    setup.run(&setup.app, 1).await;
    assert_eq!(setup.arrived(1).await, []);
    let mut ids = Vec::new();
    for (minute, event) in [(3, "alert_fired"), (11, "alert_resolved")] {
        setup.run(&setup.app, minute).await;
        deliver(&setup.app, setup.at(minute)).await;
        let messages = setup.receiver.drain();
        assert_eq!(messages.len(), 1);
        assert!(!messages[0].body.contains("private-command"));
        let message: Value = serde_json::from_str(&messages[0].body).unwrap();
        assert_eq!(message["event"], event);
        assert!(message["text"].as_str().unwrap().contains("and 2 more"));
        let alerts = message["alerts"].as_array().unwrap();
        assert_eq!(alerts.len(), 12);
        ids.push(alerts.iter().map(|a| a["id"].clone()).collect::<Vec<_>>());
    }
    assert_eq!(ids[0], ids[1]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_live_prompt_reaches_the_receiver_within_ten_seconds() {
    let setup = Setup::new().await;
    setup.save("topic", false, true).await;
    let cancel = tokio_util::sync::CancellationToken::new();
    let tracker = TaskTracker::new();
    super::spawn(&setup.app, &tracker, &cancel);
    let mut times = Vec::new();
    for id in 1..=20 {
        #[expect(
            clippy::disallowed_methods,
            reason = "measure real time to the local HTTP receiver"
        )]
        let start = tokio::time::Instant::now();
        setup.wait_at(id, SESSION, now());
        let key = format!("{id:032x}");
        loop {
            // test-wait: poll for the notification within the eleven-second deadline.
            tokio::time::sleep(Duration::from_millis(10)).await;
            if setup.receiver.drain().iter().any(|r| {
                r.method == axum::http::Method::POST && r.headers["idempotency-key"] == key
            }) || start.elapsed() > Duration::from_secs(11)
            {
                break;
            }
        }
        times.push(start.elapsed().as_millis());
    }
    cancel.cancel();
    tracker.close();
    tracker.wait().await;
    #[expect(
        clippy::print_stderr,
        reason = "report the measured time of each prompt in the integration test"
    )]
    {
        eprintln!("live prompt to local receiver in ms: {times:?}");
    }
    assert!(times.iter().all(|&ms| ms >= 3000), "{times:?}");
    assert!(
        times.iter().filter(|&&ms| ms <= 10000).count() >= 19,
        "{times:?}"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_hour_of_ordinary_work_sends_nothing() {
    let setup = Setup::new().await;
    setup.save("topic", true, true).await;
    for minute in 1..=60 {
        let since = setup.at(minute);
        setup.update(|table| {
            let id = SESSION.parse().unwrap();
            table.sessions.insert(
                id,
                LiveSession {
                    wait_id: None,
                    wait_detail: None,
                    harness: HarnessKind::ClaudeCode,
                    native_id: "session".parse().unwrap(),
                    root: id,
                    state: scry_schema::SessionState::Working {
                        since,
                        can_see_approvals: true,
                    },
                },
            );
        });
        queue_waits(&setup.app, site_tenant(), since).await.unwrap();
        deliver(&setup.app, since).await;
    }
    assert_eq!(setup.receiver.drain(), []);
    assert_eq!(setup.kept().await, Vec::<String>::new());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn leaving_a_page_or_losing_its_lease_releases_the_wait_and_answering_clears_it() {
    let setup = Setup::new().await;
    setup.save("topic", false, true).await;
    let page = async |revision: u32, session: Option<&str>| {
        let body = json!({"tab_id":"00000000-0000-4000-8000-000000000007","revision":revision,"session_id":session});
        assert_eq!(
            send(&setup.app, "PUT", "/api/v0/notifications/page", &body)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
    };
    let since = now();
    setup.wait_at(1, SESSION, since);
    page(1, Some(SESSION)).await;
    queue_waits(&setup.app, site_tenant(), since).await.unwrap();
    deliver(&setup.app, since + TimeDelta::seconds(4)).await;
    assert_eq!(setup.receiver.drain(), []);
    page(3, Some(OTHER_SESSION)).await;
    page(2, Some(SESSION)).await;
    deliver(&setup.app, since + TimeDelta::seconds(5)).await;
    let [post]: [super::receiver::Received; 1] = setup.receiver.drain().try_into().unwrap();
    let key = format!("{:032x}", 1);
    assert_eq!(post.headers["x-sequence-id"], key);
    assert!(post.body.contains("permission"));
    setup.answered(SESSION);
    queue_waits(&setup.app, site_tenant(), setup.at(1))
        .await
        .unwrap();
    deliver(&setup.app, setup.at(1)).await;
    let [clear]: [super::receiver::Received; 1] = setup.receiver.drain().try_into().unwrap();
    assert_eq!(clear.method, axum::http::Method::PUT);
    assert_eq!(clear.path, format!("/topic/{key}/clear"));
    setup.wait_at(2, OTHER_SESSION, now());
    queue_waits(&setup.app, site_tenant(), now()).await.unwrap();
    deliver(&setup.app, now() + TimeDelta::seconds(4)).await;
    assert_eq!(setup.receiver.drain(), []);
    deliver(&setup.app, now() + TimeDelta::seconds(10)).await;
    assert_eq!(setup.titles(), [at_path("topic", WAITING)]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn snooze_holds_only_this_prompt_and_retries_keep_its_id() {
    for hours in [1, 24] {
        let setup = Setup::new().await;
        setup.save("topic", false, true).await;
        setup.wait_at(1, SESSION, now());
        let key = format!("{:032x}", 1);
        let body = json!({"id":key,"hours":hours});
        assert_eq!(
            send(&setup.app, "POST", "/api/v0/notifications/snooze", &body)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        let due = now() + TimeDelta::hours(hours);
        deliver(&setup.app, due - TimeDelta::minutes(1)).await;
        assert_eq!(setup.receiver.drain(), []);
        setup.receiver.answer(StatusCode::SERVICE_UNAVAILABLE);
        deliver(&setup.app, due).await;
        setup.receiver.answer(StatusCode::OK);
        deliver(&setup.app, due + TimeDelta::minutes(1)).await;
        let sent = setup.receiver.drain();
        assert_eq!(sent.len(), 2);
        for attempt in sent {
            assert_eq!(attempt.headers["idempotency-key"], key);
        }
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn only_the_destination_that_opted_in_gets_the_masked_question() {
    let setup = Setup::new().await;
    setup.save("private", false, true).await;
    let body = json!({"address":format!("{}/opted-in",setup.receiver.url),"format":"json","name":"","sends_waits":true,"include_question":true,"alerts":"none"});
    assert_eq!(
        send(&setup.app, "POST", NOTIFICATIONS, &body).await.0,
        StatusCode::OK
    );
    let token = format!("ghp_{}", "AbcD12Ef9".repeat(4));
    for (minute, question, expected) in [
        (1, "Which color?", "Which color?"),
        (2, token.as_str(), "[redacted]"),
    ] {
        setup.wait(u128::try_from(minute).unwrap(), SESSION, minute);
        setup.update(|table| {
            let session = table.sessions.get_mut(&SESSION.parse().unwrap()).unwrap();
            session.state = scry_schema::SessionState::AskedQuestion {
                since: setup.at(minute),
                in_subagent: None,
            };
            session.wait_detail = Some(question.into());
        });
        let at = setup.at(minute) + TimeDelta::seconds(4);
        queue_waits(&setup.app, site_tenant(), at).await.unwrap();
        deliver(&setup.app, at).await;
        let requests = setup.receiver.drain();
        let posts: Vec<_> = requests
            .iter()
            .filter(|r| r.method == axum::http::Method::POST)
            .collect();
        assert_eq!(posts.len(), 2);
        for request in posts {
            assert!(request.body.contains("an answer"));
            assert!(!request.body.contains(&token));
            assert_eq!(request.body.contains(expected), request.path == "/opted-in");
        }
        let rows = setup
            .app
            .stores
            .postgres
            .fetch(
                site_tenant(),
                &CompiledQuery::<Value>::new("SELECT message FROM notifications", vec![]),
            )
            .await
            .unwrap();
        assert!(!json!(rows).to_string().contains(question));
    }
}
