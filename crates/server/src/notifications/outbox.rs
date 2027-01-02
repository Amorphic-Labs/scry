//! The messages on their way: queued in Postgres as their events happen, then sent until each
//! arrives or is a day old.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use crate::curl::SendError;
#[cfg(test)]
use crate::curl::TIMEOUT as ATTEMPT_TIMEOUT;
#[cfg(test)]
use axum::http::StatusCode;
use chrono::{DateTime, TimeDelta, Utc};
use scry_query::{CompiledQuery, Param, ParamValue, Statement};
use scry_schema::{InboxItem, TenantId};
use scry_store::PostgresQueryError;
use scry_store::server::monitors::FetchTenantsError;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{Instrument as _, debug, info_span};
use uuid::Uuid;

use super::message::Message;
use super::{Address, Format, fetch_settings, now};
use crate::App;
use crate::monitors::{Alert, Monitor};
use crate::repeat::{IdleWait, Progress, repeat};

/// How often the loop retries messages and checks for monitor alerts.
const TICK: Duration = Duration::from_secs(30);

/// The delay before the first retry; each later one doubles it, up to [`RETRY_DELAY_MAX`].
const RETRY_DELAY: TimeDelta = TimeDelta::seconds(30);

/// The longest delay between two attempts.
const RETRY_DELAY_MAX: TimeDelta = TimeDelta::hours(1);

/// How long after its event a message is still sent.
const GIVE_UP_AFTER: TimeDelta = TimeDelta::hours(24);

/// How long a message is kept, and that an alert fired until this long after it resolves.
const KEEP: TimeDelta = TimeDelta::days(7);

/// Posts one message without exposing its address.
pub(super) async fn send(
    cancel: &CancellationToken,
    message: &Message,
    address: &Address,
    format: Format,
    app_url: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(), SendError> {
    message
        .request(address, format, app_url, now)
        .send(cancel)
        .await
}

/// Release this run's groups. If the server died mid-run, their original deadline still sends them.
pub(crate) fn finish_run(monitor_id: Uuid, now: DateTime<Utc>) -> Statement {
    Statement::new(
        "UPDATE notifications SET next_attempt_at=$2 WHERE monitor_id=$1::uuid AND created_at=$2 AND attempt_count=0",
        vec![
            super::text("monitor_id", &monitor_id.to_string()),
            Param::new("now", ParamValue::Instant(now)),
        ],
    )
}

/// The insert of the message about `alert`, `monitor`'s, which the change that fired or resolved it
/// runs in its transaction; `None` for an alert that neither fired nor resolved. The insert writes
/// nothing when that change didn't, when the tenant sends no alerts, or when a person muted the
/// alert.
pub(crate) fn alert_statement(
    tenant: TenantId,
    monitor: &Monitor,
    alert: &Alert,
    run_at: DateTime<Utc>,
) -> Option<Statement> {
    let message = Message::of_alert(monitor, alert)?;
    let item = alert.to_inbox_item()?;
    let (kind, change) = match item.resolved_at {
        Some(_) => ("alert_resolved", "resolved_at=$6"),
        None if item.opened_at != run_at => (
            "escalated",
            "fired_at IS NOT NULL AND resolved_at IS NULL AND severity='critical'",
        ),
        None => ("alert_fired", "fired_at=$6"),
    };
    Some(Statement::new(
        format!(
            "INSERT INTO notifications (tenant_id,destination_id,kind,event_id,session_id,message,
                 created_at,next_attempt_at,monitor_id,definition_at)
             SELECT $1,destination_id,$2,$3::uuid,decode(NULLIF($4,''),'hex'),$5::jsonb,$6,
                 $6 + interval '2 minutes',$8::uuid,(SELECT updated_at FROM monitors WHERE monitor_id=$8::uuid)
             FROM notification_settings
             WHERE alerts<>'none' AND alerts_since <= $6
               AND ($2='alert_resolved' OR $9 OR (alerts='all' AND warnings_since <= $6))
               AND EXISTS (SELECT FROM alerts WHERE alert_id=$3::uuid AND {change} AND {})
               AND NOT EXISTS (SELECT FROM inbox_mutes
                 WHERE subject = ANY($7) AND (muted_until IS NULL OR muted_until > $6))
             FOR SHARE OF notification_settings ON CONFLICT DO NOTHING",
            crate::monitors::INBOX_ALERT
        ),
        vec![
            Param::new("tenant_id", ParamValue::Tenant(tenant)),
            super::text("kind",kind),
            super::text("event_id",&item.id.to_string()),
            super::text("session_id",&item.session_id.map_or_default(|id|id.to_string())),
            super::text("message",&serde_json::to_string(&message).expect("a message serializes")),
            Param::new("run_at", ParamValue::Instant(run_at)),
            Param::new("subjects",ParamValue::TextList(subjects(&item).into())),
            super::text("monitor_id",&monitor.id.to_string()),
            Param::new("urgent",ParamValue::Bool(item.is_urgent)),
        ],
    ))
}

fn subjects(item: &InboxItem) -> Vec<String> {
    // A tool name can contain a NUL, which neither Postgres nor a mute accepts.
    item.subjects()
        .map(|s| s.to_string())
        .filter(|s| !s.contains('\0'))
        .collect()
}

pub(crate) fn spawn(app: &Arc<App>, tracker: &TaskTracker, cancel: &CancellationToken) {
    let (app, attempts) = (Arc::clone(app), tracker.clone());
    let looped = repeat(
        cancel.clone(),
        TICK,
        IdleWait::Poll,
        move || {
            let (app, attempts) = (Arc::clone(&app), attempts.clone());
            async move {
                for tenant in app.stores.postgres.fetch_tenants().await? {
                    if let Err(err) = run_tenant(&app, &attempts, tenant).await {
                        debug!(%tenant, error = &err as &dyn Error, "tenant's messages not sent");
                    }
                }
                Ok::<_, FetchTenantsError>(Progress::Idle)
            }
        },
        // `repeat` logs a failed pass, and the next retries it.
        |_| {},
    );
    tracker.spawn(looped.instrument(info_span!("notifications")));
}

async fn run_tenant(
    app: &Arc<App>,
    attempts: &TaskTracker,
    tenant: TenantId,
) -> Result<(), PostgresQueryError> {
    app.stores
        .postgres
        .execute_all(tenant, &[old_statement(now())])
        .await?;
    drain(app, attempts, tenant).await
}

async fn drain(
    app: &Arc<App>,
    attempts: &TaskTracker,
    tenant: TenantId,
) -> Result<(), PostgresQueryError> {
    // Each destination drains independently, including while another is timing out.
    let mut deliveries = tokio::task::JoinSet::new();
    for settings in fetch_settings(app, tenant).await? {
        let (app, attempts) = (Arc::clone(app), attempts.clone());
        deliveries.spawn(async move {
            while deliver_next(&app, &attempts, tenant, settings.destination_id, now()).await? {}
            Ok::<_, PostgresQueryError>(())
        });
    }
    while let Some(result) = deliveries.join_next().await {
        result.expect("delivery task runs to completion")?;
    }
    Ok(())
}

/// A message due to be sent, and where to.
#[derive(Deserialize)]
pub(super) struct DueMessage {
    destination_id: Uuid,
    keys: Vec<String>,
    messages: Vec<Message>,
    next_attempt_at: DateTime<Utc>,
    attempt_count: i32,
    settings_version: String,
    address: Address,
    format: Format,
    app_url: Option<String>,
    saved_at: DateTime<Utc>,
}

/// Claim and send a batch. Each attempt finishes recording its outcome even during shutdown.
pub(super) async fn deliver_next(
    app: &Arc<App>,
    attempts: &TaskTracker,
    tenant: TenantId,
    destination_id: Uuid,
    now: DateTime<Utc>,
) -> Result<bool, PostgresQueryError> {
    let postgres = &app.stores.postgres;
    if app.shutdown.is_cancelled() {
        return Ok(false);
    }
    let mut due_messages = postgres
        .fetch(tenant, &due_query(destination_id, now))
        .await?;
    let Some(mut due) = due_messages.pop() else {
        return Ok(false);
    };
    due.app_url = app.serve.origin().await.or(due.app_url);
    let message = Message::merged(std::mem::take(&mut due.messages));
    let claimed = postgres
        .execute(tenant, &claim_statement(&due, now))
        .await?;
    if claimed != due.keys.len() as u64 {
        return Ok(true);
    }
    let app = Arc::clone(app);
    let attempt = async move {
        let sent = send(
            &app.shutdown,
            &message,
            &due.address,
            due.format,
            due.app_url.as_deref(),
            now,
        )
        .await;
        let permanent = matches!(&sent,Err(SendError::Refused(status)) if status.is_client_error() && !matches!(status.as_u16(),408|429));
        let success = sent.is_ok();
        let outcome = outcome_statement(due.destination_id, due.saved_at, sent.err().as_ref(), now);
        let postgres = &app.stores.postgres;
        if permanent || success {
            // Lock the setting first, in the same order as removal.
            postgres
                .execute_all(tenant, &[outcome, end_statement(&due, success, now)])
                .await?;
        } else {
            postgres.execute(tenant, &outcome).await?;
        }
        Ok(true)
    };
    attempts
        .spawn(attempt.in_current_span())
        .await
        .expect("an attempt neither panics nor is aborted")
}

/// How long after an attempt the next one comes, once `attempt_count` came before it.
fn retry_delay(attempt_count: i32) -> TimeDelta {
    // Past 7 doublings the longest delay holds.
    let doublings = attempt_count.clamp(0, 7);
    (RETRY_DELAY * (1 << doublings)).min(RETRY_DELAY_MAX)
}

/// The oldest message due at `now`. That an alert resolved waits until the message that it fired
/// arrived, and is never sent when that one was given up or there was none.
pub(super) fn due_query(destination_id: Uuid, now: DateTime<Utc>) -> CompiledQuery<DueMessage> {
    CompiledQuery::new(
        "SELECT n.destination_id,array_agg(n.event_id::text||n.kind ORDER BY n.event_id) AS keys,
            jsonb_agg(n.message ORDER BY n.event_id) AS messages,n.next_attempt_at,n.attempt_count,
            s.address,s.format,s.app_url,s.saved_at,s.xmin::text AS settings_version
         FROM notifications n JOIN notification_settings s USING (tenant_id,destination_id)
         WHERE n.destination_id=$3::uuid AND n.delivered_at IS NULL AND n.stopped_at IS NULL AND n.next_attempt_at<=$1 AND n.created_at>$2
           AND CASE WHEN n.kind='alert_resolved' THEN s.alerts<>'none' AND EXISTS (
                        SELECT FROM notifications f WHERE f.event_id=n.event_id AND f.destination_id=n.destination_id
                        AND f.definition_at=n.definition_at AND f.kind IN ('alert_fired','escalated') AND f.delivered_at IS NOT NULL AND f.created_at>=s.alerts_since)
                    WHEN n.message#>>'{alerts,0,severity}'='critical' THEN s.alerts<>'none' AND n.created_at>=s.alerts_since
                    ELSE s.alerts='all' AND n.created_at>=s.warnings_since END
         GROUP BY n.destination_id,s.tenant_id,s.destination_id,n.next_attempt_at,n.attempt_count,n.created_at,
              COALESCE(n.monitor_id,n.event_id), (n.kind='alert_resolved')
         ORDER BY n.created_at,n.destination_id,min(n.event_id::text),min(n.kind) LIMIT 1",
         vec![Param::new("now",ParamValue::Instant(now)),Param::new("since",ParamValue::Instant(now-GIVE_UP_AFTER)),super::text("destination",&destination_id.to_string())])
}

fn keys(due: &DueMessage) -> Vec<Param> {
    vec![
        super::text("destination_id", &due.destination_id.to_string()),
        Param::new("keys", ParamValue::TextList(due.keys.clone().into())),
    ]
}

/// Move the whole batch's deadline before sending so an overlapping server can't take it.
pub(super) fn claim_statement(due: &DueMessage, now: DateTime<Utc>) -> Statement {
    let mut params = keys(due);
    params.extend([
        Param::new(
            "retry_at",
            ParamValue::Instant(now + retry_delay(due.attempt_count)),
        ),
        Param::new("deadline", ParamValue::Instant(due.next_attempt_at)),
        super::text("version", &due.settings_version),
    ]);
    Statement::new("UPDATE notifications n SET next_attempt_at=$3,attempt_count=attempt_count+1
        WHERE destination_id=$1::uuid AND (event_id::text||kind)=ANY($2) AND next_attempt_at=$4
            AND delivered_at IS NULL AND stopped_at IS NULL
            AND EXISTS(SELECT FROM notification_settings WHERE destination_id=$1::uuid AND xmin::text=$5)",params)
}

fn end_statement(due: &DueMessage, success: bool, now: DateTime<Utc>) -> Statement {
    let mut params = keys(due);
    params.push(Param::new("now", ParamValue::Instant(now)));
    params.push(Param::new(
        "attempt",
        ParamValue::Int64(i64::from(due.attempt_count) + 1),
    ));
    let column = if success {
        "delivered_at"
    } else {
        "stopped_at"
    };
    Statement::new(
        format!(
            "UPDATE notifications SET {column}=$3 WHERE attempt_count=$4 AND destination_id=$1::uuid AND (event_id::text||kind)=ANY($2)"
        ),
        params,
    )
}

/// The record of an attempt at `now` as the last one, `failure` saying why it failed, unless the
/// address saved at `saved_at` has been replaced since.
pub(super) fn outcome_statement(
    id: Uuid,
    saved_at: DateTime<Utc>,
    failure: Option<&SendError>,
    now: DateTime<Utc>,
) -> Statement {
    Statement::new(
        "UPDATE notification_settings SET last_attempted_at = $1, last_error = NULLIF($2, '') \
         WHERE saved_at = $3 AND destination_id=$4::uuid AND (last_attempted_at IS NULL OR last_attempted_at<=$1)",
        vec![
            Param::new("attempted_at", ParamValue::Instant(now)),
            Param::new(
                "error",
                ParamValue::Text(failure.map_or_default(ToString::to_string)),
            ),
            Param::new("saved_at", ParamValue::Instant(saved_at)),
            super::text("destination_id", &id.to_string()),
        ],
    )
}

/// The delete of the messages queued more than [`KEEP`] before `now`. That an alert fired stays
/// while the alert is open, so a message follows once it resolves.
pub(super) fn old_statement(now: DateTime<Utc>) -> Statement {
    Statement::new(
        "DELETE FROM notifications WHERE created_at < $1 AND NOT EXISTS (SELECT FROM alerts \
             WHERE alert_id = event_id AND (resolved_at IS NULL OR resolved_at >= $1))",
        vec![Param::new("before", ParamValue::Instant(now - KEEP))],
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::notifications::receiver::Receiver;

    /// Sends the test message to `path` under `url`.
    async fn send_test(url: &str, path: &str) -> Result<(), SendError> {
        let address = Address::try_from(format!("{url}/{path}")).expect("an address");
        send(
            &CancellationToken::new(),
            &Message::test(),
            &address,
            Format::Json,
            None,
            now(),
        )
        .await
    }

    #[tokio::test]
    async fn a_refusal_says_what_to_do_and_a_redirect_isnt_followed() {
        let receiver = Receiver::start().await;
        receiver.answer(StatusCode::NO_CONTENT);
        send_test(&receiver.url, "topic").await.expect("arrives");
        receiver.drain();
        let refusals = [
            (
                302,
                "It redirects to another address (status 302), which scry doesn't follow. Save that address instead.",
            ),
            (
                403,
                "It refused access (status 403). Check the address and any token in it.",
            ),
            (
                404,
                "It has nothing at this address (status 404). Copy the address again from the service.",
            ),
            (
                400,
                "It refused the message (status 400). Check the address and the service.",
            ),
            (
                429,
                "It takes no more messages for now (status 429). Try again in a few minutes.",
            ),
            (
                503,
                "The service failed (status 503). Try again in a few minutes.",
            ),
        ];
        for (status, words) in refusals {
            receiver.answer(StatusCode::from_u16(status).expect("a status"));
            let err = send_test(&receiver.url, "topic").await.expect_err(words);
            assert_eq!(err.to_string(), words);
            assert_eq!(receiver.drain().len(), 1, "a retry or a followed redirect");
        }
    }

    // The clock runs ahead while the attempt waits on an answer that never comes.
    #[tokio::test(start_paused = true)]
    async fn an_attempt_gives_up_on_a_service_that_never_answers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("binds");
        let url = format!("http://{}", listener.local_addr().expect("an address"));
        let err = send_test(&url, "topic").await.expect_err("no answer");
        assert_eq!(
            err.to_string(),
            "It didn't answer within 10 seconds. Check that the service runs."
        );
    }

    // Where the certificates are is read from two variables, which only a new process can be given,
    // so the test runs itself again.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_machine_without_certificates_sends_over_http_and_says_what_https_needs() {
        const VARIABLES: [(&str, &str); 2] = [
            ("SSL_CERT_FILE", "/nonexistent"),
            ("SSL_CERT_DIR", "/nonexistent"),
        ];
        let [(file, nowhere), _] = VARIABLES;
        if std::env::var_os(file).is_none_or(|path| path != nowhere) {
            let test = "notifications::outbox::tests::a_machine_without_certificates_sends_over_http_and_says_what_https_needs";
            let run = std::process::Command::new(std::env::current_exe().expect("this binary"))
                .args(["--exact", test])
                .envs(VARIABLES)
                .output()
                .expect("runs");
            let said = String::from_utf8_lossy(&run.stdout);
            assert!(run.status.success() && said.contains("1 passed"), "{said}");
            return;
        }
        let receiver = Receiver::start().await;
        send_test(&receiver.url, "topic").await.expect("arrives");
        let https = receiver.url.replace("http:", "https:");
        let err = send_test(&https, "topic")
            .await
            .expect_err("no certificates");
        assert!(matches!(err, SendError::NoCertificates), "{err}");
    }

    #[tokio::test]
    async fn neither_an_error_nor_any_log_line_holds_the_address() {
        let log = tempfile::NamedTempFile::new().expect("a log file");
        // Every level of every crate, the HTTP client's own lines among them.
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(Mutex::new(log.reopen().expect("reopens")))
            .init();
        let receiver = Receiver::start().await;
        send_test(&receiver.url, "secret-topic")
            .await
            .expect("arrives");
        receiver.answer(StatusCode::NOT_FOUND);
        // The port of a listener that has closed refuses a connection.
        let closed = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("binds");
            format!("http://{}", listener.local_addr().expect("an address"))
        };
        for url in [&receiver.url, &closed] {
            let err = send_test(url, "secret-topic").await.expect_err("fails");
            debug!(error = &err as &dyn Error, "message not sent");
            assert!(!format!("{err} {err:?}").contains("secret"), "{err:?}");
        }
        let log = std::fs::read_to_string(log.path()).expect("reads");
        assert!(log.contains("message not sent"), "{log}");
        assert!(
            log.contains("curl finished"),
            "the client's lines are missing"
        );
        assert!(!log.contains("secret"), "{log}");
    }

    #[tokio::test]
    async fn hostile_text_stays_in_one_request() {
        let receiver = Receiver::start().await;
        let controls: String = ('\0'..='\u{9f}').filter(|c| c.is_control()).collect();
        let attack = format!(
            "@a-file\\\"\r\nurl = \"{}/extra\"\n{controls}end",
            receiver.url
        );
        let url = format!("{}/[1-3]?a={{a,b}}", receiver.url)
            .parse()
            .expect("URL");
        crate::curl::Request::post(&url, &attack)
            .header("Title", &attack)
            .send(&CancellationToken::new())
            .await
            .expect("arrives");
        let requests = receiver.drain();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/[1-3]?a={a,b}");
        assert_eq!(requests[0].body, attack.replace('\0', "\u{fffd}"));
        assert_eq!(
            requests[0].headers["title"],
            attack.replace(char::is_control, "")
        );
    }

    #[tokio::test]
    async fn shutdown_closes_the_connection_before_the_sender_returns() {
        use tokio::io::AsyncReadExt as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("binds");
        let url = format!("http://{}", listener.local_addr().expect("address"))
            .parse()
            .expect("URL");
        let cancel = CancellationToken::new();
        let (result, mut socket) = tokio::join!(
            crate::curl::Request::post(&url, "test").send(&cancel),
            async {
                let (mut stream, _) = listener.accept().await.expect("connects");
                let mut first = [0];
                stream.read_exact(&mut first).await.expect("request begins");
                cancel.cancel();
                stream
            }
        );
        assert!(matches!(result, Err(SendError::Shutdown)));
        socket.read_to_end(&mut Vec::new()).await.expect("closed");
    }

    #[tokio::test]
    async fn a_missing_curl_explains_how_to_send() {
        if std::env::var_os("PATH").is_some() {
            let run = std::process::Command::new(std::env::current_exe().expect("this binary"))
                .args([
                    "--exact",
                    "notifications::outbox::tests::a_missing_curl_explains_how_to_send",
                ])
                .env_remove("PATH")
                .output()
                .expect("runs");
            let said = String::from_utf8_lossy(&run.stdout);
            assert!(run.status.success() && said.contains("1 passed"), "{said}");
            return;
        }
        let err = send_test("http://localhost", "topic")
            .await
            .expect_err("missing");
        assert!(err.to_string().contains("install curl"));
    }

    #[test]
    fn each_retry_waits_twice_as_long_up_to_an_hour() {
        let delays: Vec<i64> = (0..10)
            .map(|count| retry_delay(count).num_seconds())
            .collect();
        assert_eq!(delays, [30, 60, 120, 240, 480, 960, 1920, 3600, 3600, 3600]);
        assert!(
            RETRY_DELAY.to_std().expect("positive") > ATTEMPT_TIMEOUT,
            "a retry can start while the attempt before it runs"
        );
    }
}
