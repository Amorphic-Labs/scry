//! The HTTP exchange `scry`'s commands have with the running server on loopback: one HTTP/1.0
//! request, the whole answer, and the problem a refusal carries.

use std::borrow::Cow;
use std::time::Duration;

use anyhow::Context as _;
use scry_server::SignInKey;
use serde::Deserialize;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

use crate::terminal::{Failure, Next};

/// The step past a refusal of a session, which the server doesn't know by the id that was given.
pub(crate) const FIND_THE_SESSION: Next = Next::Run {
    before: "copy the session's id from the address of its page in the web app, which ",
    command: Cow::Borrowed("scry open"),
    after: " opens, or give more of it",
};

/// A problem the server answered with: the RFC 9457 `title` and `detail` every problem body
/// carries.
#[derive(Debug, Deserialize)]
pub(crate) struct Problem {
    pub(crate) title: String,
    pub(crate) detail: Option<String>,
}

/// The whole HTTP/1.0 request that gets `path`, with the sign-in `key` when the server needs it.
pub(crate) fn get(path: &str, key: Option<&SignInKey>) -> String {
    let authorization = key.map_or_else(String::new, |key| {
        format!("Authorization: Bearer {}\r\n", key.expose())
    });
    format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n{authorization}\r\n")
}

/// `text` as one segment of a URL's path.
pub(crate) fn path_segment(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            byte => format!("%{byte:02X}"),
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
#[error("cannot reach the server's port {port}")]
struct UnreachableError {
    port: u16,
}

#[derive(Debug, thiserror::Error)]
#[error("the server didn't answer within {} s", timeout.as_secs())]
struct SilentError {
    timeout: Duration,
}

/// That nothing answers on the server's `port`, as the context of an [`exchange`] that failed.
pub(crate) fn unreachable(port: u16) -> Failure {
    Failure::of(UnreachableError { port }, Next::start_scry())
}

/// Sends `request`, a whole HTTP/1.0 request, to `port` on loopback and reads the whole answer.
pub(crate) async fn exchange(port: u16, request: &[u8]) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
    stream.write_all(request).await?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await?;
    Ok(response)
}

/// The status code and body of `response`, the server's whole answer.
pub(crate) fn read_answer(response: &str) -> Result<(u16, &str), Failure> {
    parse_response(response).ok_or_else(|| {
        Failure::new(
            "the server's answer isn't an HTTP response",
            Next::look_at_scry(),
        )
    })
}

/// The status code and body of an HTTP/1 response; `None` when it has no status line or no
/// blank line before the body.
pub(crate) fn parse_response(response: &str) -> Option<(u16, &str)> {
    let (head, body) = response.split_once("\r\n\r\n")?;
    let status_line = head.lines().next()?;
    let status = status_line
        .strip_prefix("HTTP/1.")?
        .split(' ')
        .nth(1)?
        .parse()
        .ok()?;
    Some((status, body))
}

/// What a non-202 answer to a request starting `work`, such as `replay`, says: starting it
/// failed (500), or the server refused it.
fn failure(work: &str, status: u16, problem: &Problem) -> String {
    let Problem { title, detail } = problem;
    let detail = detail.as_deref().unwrap_or("no detail");
    if status == 500 {
        format!("the {work} failed to start ({status} {title}): {detail}")
    } else {
        format!("the server refused the {work} ({status} {title}): {detail}")
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{}", failure(work, *status, problem))]
struct RefusedError {
    work: &'static str,
    status: u16,
    problem: Problem,
}

/// The error for the server's answer of `status` with the problem `body` to a request for `work`,
/// such as `replay`. `next` is the step that gets past a refusal of what was asked for.
pub(crate) fn refusal(work: &'static str, status: u16, body: &str, next: Next) -> anyhow::Error {
    let problem = match serde_json::from_str(body).context("the server's problem doesn't parse") {
        Ok(problem) => problem,
        Err(error) => return error,
    };
    let next = match status {
        401 => Next::run(
            "the scry on that port has another sign-in key: run the command as the user, and with \
             the ",
            "--config",
            ", that started it",
        ),
        503 => Next::run(
            "run the command again in a few seconds; ",
            "scry status",
            " shows whether the server is ready",
        ),
        400..500 => next,
        _ => Next::look_at_scry(),
    };
    let refused = RefusedError {
        work,
        status,
        problem,
    };
    Failure::of(refused, next).into()
}

/// The body of the running server's answer to `GET path` on loopback `port`, asked with the sign-in
/// `key`. Fails when the server doesn't answer within `timeout`, naming how to start it, or refuses,
/// naming the `work` asked for, why, and the `next` step ([`refusal`]).
pub(crate) async fn fetch(
    port: u16,
    path: &str,
    key: &SignInKey,
    timeout: Duration,
    work: &'static str,
    next: Next,
) -> anyhow::Result<String> {
    let request = get(path, Some(key));
    let response = tokio::time::timeout(timeout, exchange(port, request.as_bytes()))
        .await
        .with_context(|| Failure::of(SilentError { timeout }, Next::look_at_scry()))?
        .with_context(|| unreachable(port))?;
    let (status, body) = read_answer(&response)?;
    if status != 200 {
        return Err(refusal(work, status, body, next));
    }
    Ok(body.to_owned())
}

/// Why a read for a person's prompt or a script has no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unread {
    /// Nothing listens on the server's port.
    Down,
    /// The server is starting, loading, busy or slow.
    NotReady,
}

/// The answer to `GET path` on loopback `port`, asked with the sign-in `key`.
pub(crate) async fn read<T: serde::de::DeserializeOwned>(
    port: u16,
    path: &str,
    key: &SignInKey,
) -> Result<T, Unread> {
    let request = get(path, Some(key));
    let response = exchange(port, request.as_bytes())
        .await
        .map_err(|_| Unread::Down)?;
    parse_response(&response)
        .filter(|(status, _)| *status == 200)
        .and_then(|(_, body)| serde_json::from_str(body).ok())
        .ok_or(Unread::NotReady)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn parse_response_never_panics(response in any::<String>()) {
            let _ = parse_response(&response);
        }
    }

    #[test]
    fn a_failed_start_reads_apart_from_a_refusal() {
        let problem = |title: &str| Problem {
            title: title.to_owned(),
            detail: Some("cannot start the run in database scry: connection reset".into()),
        };
        assert!(
            failure("replay", 500, &problem("Internal error"))
                .starts_with("the replay failed to start (500")
        );
        for (status, title) in [(400, "Invalid request"), (404, "Not found")] {
            let message = failure("purge", status, &problem(title));
            assert!(
                message.starts_with("the server refused the purge"),
                "{message}"
            );
        }
    }

    #[test]
    fn parse_response_reads_the_status_and_body() {
        assert_eq!(
            parse_response("HTTP/1.0 202 Accepted\r\ncontent-length: 2\r\n\r\n{}"),
            Some((202, "{}"))
        );
        assert_eq!(
            parse_response("HTTP/1.1 409 Conflict\r\n\r\n"),
            Some((409, ""))
        );
        for broken in [
            "",
            "HTTP/1.0 202 Accepted",
            "SSH-2.0\r\n\r\n",
            "HTTP/1.0 x\r\n\r\n",
        ] {
            assert_eq!(parse_response(broken), None, "{broken:?}");
        }
    }
}
