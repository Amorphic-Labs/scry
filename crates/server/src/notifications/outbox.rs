use super::message::Message;
use super::{Address, Format};
use crate::curl::SendError;
use chrono::{DateTime, Utc};
use scry_query::{Param, ParamValue, Statement};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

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

#[cfg(test)]
mod tests {
    use crate::notifications::now;
    use axum::http::StatusCode;
    use std::error::Error;
    use std::sync::Mutex;
    use tracing::debug;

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
}
