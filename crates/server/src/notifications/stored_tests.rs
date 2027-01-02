//! The messages' tests against the dev stores, run with `just test-int scry-server`: each saves an
//! address through the API in a database of its own, lets the monitor runner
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
use scry_query::{CompiledQuery, Statement};
use scry_store::test_util::{DedicatedDatabase, site_tenant};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio_util::task::TaskTracker;
use tower::ServiceExt as _;

use super::now;
use super::outbox::deliver_next;
use super::receiver::Receiver;
use crate::monitors::run_tenant;
use crate::stored_tests::{app_with, stores_on};
use crate::{App, router};

/// The setting's endpoint.
const NOTIFICATIONS: &str = "/api/v0/notifications";

/// The message that the test's alert fired, and the one that it resolved, by title.
const FIRED: &str = "🔴 Critical: Test alert";
const RESOLVED: &str = "🟢 Resolved: Test alert";

/// One test's server, the receiver its messages go to, and when it began.
struct Setup {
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

impl Setup {
    /// A server with no address saved.
    async fn new() -> Self {
        let database = DedicatedDatabase::new("notifications");
        let app = app_on(&database).await;
        Self {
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
