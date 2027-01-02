//! `scry replay`: asks the running server to re-normalize one session, one harness's or
//! connector's records, or every record, from raw, through `POST /api/v0/admin/replay` on its
//! admin port.

use std::fmt;
use std::time::Duration;

use anyhow::Context as _;
use scry_server::{Replay, ReplayRequest, SignInKey};

use crate::loopback::{FIND_THE_SESSION, exchange, read_answer, refusal, unreachable};
use crate::print;
use crate::terminal::{Failure, Next};

/// How long the server may take to start a replay: it finds a session in the session index and
/// writes the run in Postgres, then answers before the run's first step replays.
const REPLAY_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
#[error("the server didn't start the replay within {} s", REPLAY_TIMEOUT.as_secs())]
struct NotStartedError;

/// Starts `request`'s replay on the server whose admin listener is on `admin_port` and prints
/// the run. Fails when the server doesn't answer, doesn't know the session, the harness or the
/// connector, or fails to start the run, naming the server's reason.
pub(crate) async fn replay(
    admin_port: u16,
    key: &SignInKey,
    request: &ReplayRequest,
) -> anyhow::Result<()> {
    let response =
        tokio::time::timeout(REPLAY_TIMEOUT, exchange(admin_port, &request.to_http(key)))
            .await
            .with_context(|| Failure::of(NotStartedError, Next::look_at_scry()))?
            .with_context(|| unreachable(admin_port))?;
    let (status, body) = read_answer(&response)?;
    if status != 202 {
        let next = match request {
            ReplayRequest::Session { .. } => FIND_THE_SESSION,
            ReplayRequest::Owner { .. } => {
                Next::run("", "scry harnesses", " lists each harness by its name")
            }
            ReplayRequest::All {} => Next::run("", "scry replay --help", " shows how to run it"),
        };
        return Err(refusal("replay", status, body, next));
    }
    let started = serde_json::from_str(body).context("the server's replay doesn't parse")?;
    print(started_note(&started))
}

/// The line `scry replay` prints for `started`, a run the server started.
fn started_note(started: &Replay) -> impl fmt::Display + '_ {
    fmt::from_fn(move |f| {
        let Replay { id, steps_total } = started;
        match steps_total {
            Some(steps) => writeln!(
                f,
                "Replay {id} started: {steps} to re-normalize from raw in the background, while \
                 every other session stays live."
            ),
            // A harness's run lists sessions and blocks, a connector's blocks alone.
            None => writeln!(
                f,
                "Replay {id} started: it lists its steps, then re-normalizes them from raw in the \
                 background while the rest stay live."
            ),
        }
    })
}

#[cfg(test)]
mod tests {
    use scry_store::server::replay::ReplayKey;
    use serde_json::json;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use uuid::Uuid;

    use super::*;

    /// What `replay` returns when the admin port answers `response`, once the request it sent
    /// is checked to be the one the server's admin route takes.
    async fn replay_answered_with(response: String) -> anyhow::Result<()> {
        let key = SignInKey::new("synthetic-key");
        let sent = ReplayRequest::All {}.to_http(&key);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("binds");
        let admin_port = listener.local_addr().expect("a bound address").port();
        let length = sent.len();
        let server = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.expect("accepts");
            let mut request = vec![0; length];
            connection
                .read_exact(&mut request)
                .await
                .expect("reads the request");
            connection
                .write_all(response.as_bytes())
                .await
                .expect("answers");
            request
        });
        let replayed = replay(admin_port, &key, &ReplayRequest::All {}).await;
        let request = tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .expect("`replay` sends its request within the deadline")
            .expect("the server task ends");
        assert_eq!(request, sent);
        replayed
    }

    // A run listed later may be a connector's, which has neither sessions nor a session index.
    #[test]
    fn a_run_listed_later_is_announced_without_sessions() {
        let id = ReplayKey(Uuid::from_u128(3));
        let note = started_note(&Replay {
            id,
            steps_total: None,
        })
        .to_string();
        assert!(
            note.starts_with(&format!("Replay {id} started: ")),
            "{note}"
        );
        assert!(!note.contains("session"), "{note}");

        let listed = started_note(&Replay {
            id,
            steps_total: Some(5),
        })
        .to_string();
        assert!(
            listed.starts_with(&format!("Replay {id} started: 5 ")),
            "{listed}"
        );
    }

    fn answer(status_line: &str, body: &str) -> String {
        format!("HTTP/1.1 {status_line}\r\ncontent-type: application/json\r\n\r\n{body}")
    }

    #[tokio::test]
    async fn replay_succeeds_only_when_the_server_starts_it() {
        let started = Replay {
            id: ReplayKey(Uuid::from_u128(3)),
            steps_total: None,
        };
        let started = serde_json::to_string(&started).expect("a replay serializes");
        replay_answered_with(answer("202 Accepted", &started))
            .await
            .expect("a started replay is a success");

        let unknown = json!({
            "type": "/problems/not-found",
            "title": "Not found",
            "status": 404,
            "detail": "the session index holds no record of session 0123",
        });
        let refused = replay_answered_with(answer("404 Not Found", &unknown.to_string()))
            .await
            .expect_err("a refusal is an error");
        assert!(refused.to_string().contains("refused"), "{refused:#}");

        let failed_step = json!({
            "type": "/problems/internal",
            "title": "Internal error",
            "status": 500,
            "detail": "cannot begin the next step",
        });
        let failed = replay_answered_with(answer(
            "500 Internal Server Error",
            &failed_step.to_string(),
        ))
        .await
        .expect_err("a failed step is an error");
        assert!(failed.to_string().contains("failed"), "{failed:#}");
    }
}
