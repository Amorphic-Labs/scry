//! The hook receiver: a loopback endpoint `scry hook <kind>` posts each hook payload to,
//! answered as soon as the record is in the agent's spool (`crate::spool`), never after
//! forwarding, so a slow or down collector never holds up the harness (`REVIEW_RULES.md` rule
//! 7). Codex reuses it.
//!
//! The request: `POST /v1/hooks/<kind>` with the payload bytes as the body, the id `scry hook`
//! minted for the invocation in the `scry-hook-id` header, and the time it read the payload, in
//! Unix nanoseconds, in the `scry-received-at` header. The record goes on the hook stream the
//! kind's harness declares, with that id as its [`Position::Hook`] and that time as its observed
//! time, so a copy `scry hook` spooled as well is the same record. The answer is `202` once
//! spooled, `503` when the spool refused it (its disk is low or the write failed), `413` for a
//! payload over [`HOOK_PAYLOAD_LIMIT_BYTES`], `400` without a usable id or receive time, `403` for a
//! web page's request and `404` for a kind no harness declares a hook stream for. Each `503` and
//! `413` is counted with its reason.

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware;
use axum::routing::post;
use rustc_hash::FxHashMap;
use scry_pipeline::{Harness, SurfaceSpec};
use scry_schema::{HarnessKind, HookId, StreamName};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::AgentError;
use crate::receive::refuse_web_page;
use crate::report::DropReason;
use crate::spool::Spool;

/// The header carrying the id `scry hook` minted for one invocation.
pub(crate) const HOOK_ID_HEADER: &str = "scry-hook-id";

/// The header carrying the time `scry hook` read the payload, in Unix nanoseconds.
pub(crate) const RECEIVED_AT_HEADER: &str = "scry-received-at";

/// The largest hook payload the agent takes, in bytes.
///
/// The receiver refuses a larger one, and `scry hook`, which reads no config, neither posts nor
/// spools one. A payload above the collector's 8 MiB becomes a placeholder in delivery, as an
/// OTLP record does.
pub const HOOK_PAYLOAD_LIMIT_BYTES: usize = 16 * 1024 * 1024;

/// Serves hook payloads on `listener` until `cancel` fires, writing each into `spool`, which the
/// delivery forwards and acknowledges, and counting each refusal there. `streams` holds each
/// harness kind's declared hook stream.
pub(crate) async fn serve(
    listener: TcpListener,
    streams: FxHashMap<HarnessKind, StreamName>,
    harnesses: Arc<[Arc<dyn Harness>]>,
    states: Arc<crate::SessionStates>,
    spool: Spool,
    cancel: CancellationToken,
) -> Result<(), AgentError> {
    let port = listener.local_addr().map_or(0, |address| address.port());
    axum::serve(
        listener,
        router(Receiver {
            streams: Arc::new(streams),
            harnesses,
            states,
            capacity: Arc::new(Semaphore::new(32)),
            spool,
        }),
    )
    .with_graceful_shutdown(cancel.cancelled_owned())
    .await
    .map_err(|source| AgentError::Serve {
        port,
        source: source.into(),
    })
}

/// Each harness kind's declared hook stream (its [`SurfaceSpec::Hook`]).
pub(crate) fn declared_streams(
    harnesses: &[Arc<dyn Harness>],
) -> FxHashMap<HarnessKind, StreamName> {
    harnesses
        .iter()
        .flat_map(|harness| {
            let kind = &harness.def().kind;
            harness
                .def()
                .surfaces
                .iter()
                .filter_map(move |surface| match surface {
                    SurfaceSpec::Hook(hook) => Some((kind.clone(), hook.stream.clone())),
                    SurfaceSpec::JsonlTail(_) | SurfaceSpec::Otlp(_) => None,
                })
        })
        .collect()
}

#[derive(Clone)]
struct Receiver {
    /// Each harness kind's declared hook stream.
    streams: Arc<FxHashMap<HarnessKind, StreamName>>,
    spool: Spool,
    harnesses: Arc<[Arc<dyn Harness>]>,
    states: Arc<crate::SessionStates>,
    capacity: Arc<Semaphore>,
}

#[cfg(test)]
impl Receiver {
    fn new(streams: FxHashMap<HarnessKind, StreamName>, spool: Spool) -> Self {
        Self {
            streams: Arc::new(streams),
            harnesses: Arc::default(),
            states: Arc::default(),
            capacity: Arc::new(Semaphore::new(32)),
            spool,
        }
    }
}

fn router(receiver: Receiver) -> Router {
    Router::new()
        .route("/v1/hooks/{kind}", post(receive))
        .layer(DefaultBodyLimit::max(HOOK_PAYLOAD_LIMIT_BYTES))
        .layer(middleware::from_fn(refuse_web_page))
        .with_state(receiver)
}

async fn receive(
    State(receiver): State<Receiver>,
    Path(kind): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> StatusCode {
    let Some(kind) = kind
        .parse::<HarnessKind>()
        .ok()
        .filter(|kind| receiver.streams.contains_key(kind))
    else {
        return StatusCode::NOT_FOUND;
    };
    let Some(hook_id) = headers
        .get(HOOK_ID_HEADER)
        .and_then(|value| value.to_str().ok()?.parse::<HookId>().ok())
    else {
        return StatusCode::BAD_REQUEST;
    };
    let Some(received_unix_nanos) = headers
        .get(RECEIVED_AT_HEADER)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
    else {
        return StatusCode::BAD_REQUEST;
    };
    let body = match body {
        Ok(body) => body,
        Err(rejection) => {
            let status = rejection.status();
            // Any other failed read is a payload that never arrived whole: `scry hook` got no
            // answer, so it spools the payload itself.
            if status == StatusCode::PAYLOAD_TOO_LARGE {
                receiver.spool.count_drop(DropReason::TooLarge);
            }
            debug!(%kind, %status, "hook payload refused, it couldn't be read whole");
            return status;
        }
    };
    // A harness may create its file only after the response. Start the relist
    // delay after the disk sync, which can itself outlast that delay.
    let written = receiver
        .spool
        .write_hook(
            kind.clone(),
            hook_id.clone(),
            received_unix_nanos,
            body.clone(),
        )
        .await;
    if let Some(harness) = receiver.harnesses.iter().find(|h| h.def().kind == kind)
        && let Ok(nanos) = i64::try_from(received_unix_nanos)
    {
        // Charge one slot per MiB (at least one). Live evidence is best effort:
        // parsing it must never hold up spooling or the harness's response.
        let slots = u32::try_from(body.len().div_ceil(1024 * 1024).max(1))
            .expect("the hook body limit fits in u32");
        if let Ok(permit) = Arc::clone(&receiver.capacity).try_acquire_many_owned(slots) {
            let states = Arc::clone(&receiver.states);
            let harness = Arc::clone(harness);
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                states.hook(
                    harness.as_ref(),
                    &body,
                    &hook_id,
                    chrono::DateTime::from_timestamp_nanos(nanos),
                );
            });
        } else {
            tracing::warn!(%kind, "live hook capacity exhausted, skipping state update");
        }
    }
    match written {
        Ok(()) => StatusCode::ACCEPTED,
        Err(reason) => {
            debug!(%kind, %reason, "hook payload refused, the spool can't take it");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::net::SocketAddr;
    use std::path::Path;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::Request;
    use scry_pipeline::Position;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::{mpsc, watch};
    use tower::ServiceExt;

    use super::*;
    use crate::deliver::Queued;
    use crate::report::Counts;

    /// The hook streams Claude Code and Codex declare.
    fn streams() -> FxHashMap<HarnessKind, StreamName> {
        [HarnessKind::ClaudeCode, HarnessKind::Codex]
            .into_iter()
            .map(|kind| {
                let stream = format!("{kind}.hook").parse().expect("valid stream");
                (kind, stream)
            })
            .collect()
    }

    /// A receiver for `streams` spooling into `dir`, and the queue a reader of that spool sends
    /// to, until `cancel` fires.
    fn receiver(
        dir: &Path,
        streams: FxHashMap<HarnessKind, StreamName>,
        cancel: &CancellationToken,
    ) -> (Receiver, mpsc::Receiver<Queued>) {
        let spool = Spool::new(dir.to_owned(), None, Arc::default());
        let (sink, queue) = mpsc::channel(4);
        let reader = spool.reader_without_resend(streams.clone(), sink);
        tokio::spawn(reader.run(cancel.clone()));
        (Receiver::new(streams, spool), queue)
    }

    async fn read_spooled(queue: &mut mpsc::Receiver<Queued>) -> Queued {
        tokio::time::timeout(Duration::from_secs(5), queue.recv())
            .await
            .expect("the spool reader delivers the hook in time")
            .expect("the queue stays open")
    }

    /// A receiver for [`streams`] on an ephemeral port, spooling into `dir`.
    async fn start(dir: &Path) -> (SocketAddr, mpsc::Receiver<Queued>, CancellationToken) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let address = listener.local_addr().expect("bound");
        let cancel = CancellationToken::new();
        let spool = Spool::new(dir.to_owned(), None, Arc::default());
        let (sink, queue) = mpsc::channel(4);
        let reader = spool.reader_without_resend(streams(), sink);
        tokio::spawn(reader.run(cancel.clone()));
        tokio::spawn(serve(
            listener,
            streams(),
            Arc::default(),
            Arc::default(),
            spool,
            cancel.clone(),
        ));
        (address, queue, cancel)
    }

    /// The headers `scry hook` sends for a payload it read 7 ns past the epoch, under `hook_id`.
    pub(crate) fn headers(hook_id: &str) -> [(&'static str, &str); 2] {
        [(HOOK_ID_HEADER, hook_id), (RECEIVED_AT_HEADER, "7")]
    }

    /// Posts `body` to `path` with `headers`; the answer's status.
    pub(crate) async fn post(
        address: SocketAddr,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> u16 {
        let mut stream = tokio::net::TcpStream::connect(address)
            .await
            .expect("connects");
        let headers: String = headers
            .iter()
            .map(|(name, value)| [name, ": ", value, "\r\n"].concat())
            .collect();
        let head = format!(
            "POST {path} HTTP/1.1\r\nhost: 127.0.0.1\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.expect("writes");
        stream.write_all(body).await.expect("writes");
        let mut response = String::new();
        stream.read_to_string(&mut response).await.expect("reads");
        response
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .expect("a status line")
    }

    /// How many files `dir` holds; 0 for a missing folder.
    pub(crate) fn file_count(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, Iterator::count)
    }

    #[tokio::test]
    async fn a_payload_is_spooled_unchanged_on_its_kinds_hook_stream_before_the_answer() {
        let spool = tempfile::tempdir().expect("tempdir");
        let (address, mut queue, cancel) = start(spool.path()).await;
        let payload = br#"{"hook_event_name":"Stop","session_id":"s-1"}"#;

        let status = post(address, "/v1/hooks/claude-code", &headers("h-1"), payload).await;

        assert_eq!(status, 202);
        assert_eq!(file_count(spool.path()), 1, "spooled before the answer");
        let queued = read_spooled(&mut queue).await;
        assert_eq!(queued.record.stream.as_str(), "claude-code.hook");
        assert_eq!(&*queued.record.body, payload);
        assert_eq!(
            queued.record.position,
            Position::Hook {
                hook_id: "h-1".parse().expect("valid id")
            }
        );
        assert_eq!(queued.record.attributes, BTreeMap::new());
        assert_eq!(
            queued.observed_unix_nanos, 7,
            "the time `scry hook` read it"
        );
        cancel.cancel();
    }

    #[tokio::test]
    async fn exhausted_state_capacity_still_spools_and_answers() {
        let spool = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let (mut receiver, mut queue) = receiver(spool.path(), streams(), &cancel);
        receiver.harnesses = Arc::new([
            Arc::new(scry_harness_claude_code::ClaudeCode::default()) as Arc<dyn Harness>
        ]);
        receiver.capacity = Arc::new(Semaphore::new(0));
        let wake = receiver.states.relist.subscribe();
        let payload = r#"{"hook_event_name":"Stop","session_id":"one"}"#;
        let request = Request::post("/v1/hooks/claude-code")
            .header(HOOK_ID_HEADER, "h-1")
            .header(RECEIVED_AT_HEADER, "7")
            .body(Body::from(payload))
            .unwrap();
        let response = router(receiver.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert_eq!(
            &*read_spooled(&mut queue).await.record.body,
            payload.as_bytes()
        );
        assert!(!wake.has_changed().unwrap());
        cancel.cancel();
    }

    #[tokio::test]
    async fn a_web_pages_payload_is_refused_and_not_spooled() {
        let spool = tempfile::tempdir().expect("tempdir");
        let (address, _queue, cancel) = start(spool.path()).await;
        let [hook_id, received_at] = headers("h-1");
        let headers = [hook_id, received_at, ("origin", "https://site.example")];

        let status = post(address, "/v1/hooks/claude-code", &headers, b"{}").await;

        assert_eq!(status, 403);
        assert_eq!(file_count(spool.path()), 0);
        cancel.cancel();
    }

    #[tokio::test]
    async fn a_low_state_disk_refuses_at_once_and_counts() {
        let spool = tempfile::tempdir().expect("tempdir");
        let (_reading, free_bytes) = watch::channel(0);
        let counts = Arc::new(Counts::default());
        let receiver = Receiver::new(
            streams(),
            Spool::new(
                spool.path().to_owned(),
                Some(free_bytes),
                Arc::clone(&counts),
            ),
        );
        let request = Request::post("/v1/hooks/codex")
            .header(HOOK_ID_HEADER, "h-1")
            .header(RECEIVED_AT_HEADER, "7")
            .body(Body::from("{}"))
            .expect("a request");

        // One poll rules out an async wait. Time just that poll to catch blocking I/O too.
        let mut answer = std::pin::pin!(router(receiver).oneshot(request));
        #[expect(clippy::disallowed_methods, reason = "times the synchronous refusal")]
        let started = std::time::Instant::now();
        let std::task::Poll::Ready(Ok(answer)) = answer
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        else {
            panic!("the low disk must refuse synchronously");
        };
        assert!(started.elapsed() < Duration::from_millis(100));
        assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(file_count(spool.path()), 0);
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::StateDiskFull, 1)])
        );
    }

    #[tokio::test]
    async fn a_payload_over_the_limit_is_refused_and_counted() {
        let spool = tempfile::tempdir().expect("tempdir");
        let counts = Arc::new(Counts::default());
        let spool_handle = Spool::new(spool.path().to_owned(), None, Arc::clone(&counts));
        let receiver = Receiver::new(streams(), spool_handle);
        let request = Request::post("/v1/hooks/claude-code")
            .header(HOOK_ID_HEADER, "h-1")
            .header(RECEIVED_AT_HEADER, "7")
            .body(Body::from(vec![b'x'; HOOK_PAYLOAD_LIMIT_BYTES + 1]))
            .expect("a request");

        let answer = router(receiver).oneshot(request).await.expect("an answer");

        assert_eq!(answer.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::TooLarge, 1)])
        );
        assert_eq!(file_count(spool.path()), 0);
    }

    #[tokio::test]
    async fn a_payload_of_a_few_mebibytes_is_taken() {
        let spool = tempfile::tempdir().expect("tempdir");
        let cancel = CancellationToken::new();
        let (receiver, mut queue) = receiver(spool.path(), streams(), &cancel);
        let payload = vec![b'x'; 2 * 1024 * 1024];
        let request = Request::post("/v1/hooks/claude-code")
            .header(HOOK_ID_HEADER, "h-1")
            .header(RECEIVED_AT_HEADER, "7")
            .body(Body::from(payload.clone()))
            .expect("a request");

        let answer = router(receiver).oneshot(request).await.expect("an answer");

        assert_eq!(answer.status(), StatusCode::ACCEPTED);
        let queued = read_spooled(&mut queue).await;
        assert_eq!(&*queued.record.body, payload.as_slice());
        cancel.cancel();
    }

    #[tokio::test]
    async fn a_payload_goes_on_the_stream_its_harness_declares() {
        let spool = tempfile::tempdir().expect("tempdir");
        let cancel = CancellationToken::new();
        let stream: StreamName = "codex.hooks".parse().expect("valid stream");
        let streams = std::iter::once((HarnessKind::Codex, stream.clone())).collect();
        let (receiver, mut queue) = receiver(spool.path(), streams, &cancel);
        let request = Request::post("/v1/hooks/codex")
            .header(HOOK_ID_HEADER, "h-1")
            .header(RECEIVED_AT_HEADER, "7")
            .body(Body::from("{}"))
            .expect("a request");

        let answer = router(receiver).oneshot(request).await.expect("an answer");

        assert_eq!(answer.status(), StatusCode::ACCEPTED);
        assert_eq!(read_spooled(&mut queue).await.record.stream, stream);
        cancel.cancel();
    }

    #[tokio::test]
    async fn a_kind_no_harness_declares_a_hook_stream_for_is_not_found() {
        let spool = tempfile::tempdir().expect("tempdir");
        let (address, _queue, cancel) = start(spool.path()).await;
        assert_eq!(
            post(address, "/v1/hooks/foo", &headers("h-1"), b"{}").await,
            404
        );
        assert_eq!(file_count(spool.path()), 0);
        cancel.cancel();
    }

    #[tokio::test]
    async fn a_request_without_an_id_a_receive_time_or_a_harness_kind_is_refused() {
        let spool = tempfile::tempdir().expect("tempdir");
        let (address, _queue, cancel) = start(spool.path()).await;
        let unusable: [&[(&str, &str)]; 6] = [
            &[(RECEIVED_AT_HEADER, "7")],
            &[(HOOK_ID_HEADER, ""), (RECEIVED_AT_HEADER, "7")],
            &[(HOOK_ID_HEADER, "h-1")],
            &[(HOOK_ID_HEADER, "h-1"), (RECEIVED_AT_HEADER, "")],
            &[(HOOK_ID_HEADER, "h-1"), (RECEIVED_AT_HEADER, "-1")],
            &[
                (HOOK_ID_HEADER, "h-1"),
                (RECEIVED_AT_HEADER, "2026-11-05T00:00:00Z"),
            ],
        ];
        for headers in unusable {
            assert_eq!(
                post(address, "/v1/hooks/claude-code", headers, b"{}").await,
                400,
                "{headers:?}"
            );
        }
        assert_eq!(
            post(address, "/v1/hooks/Claude", &headers("h-1"), b"{}").await,
            404
        );
        assert_eq!(post(address, "/v1/logs", &headers("h-1"), b"{}").await, 404);
        assert_eq!(file_count(spool.path()), 0);
        cancel.cancel();
    }
}
