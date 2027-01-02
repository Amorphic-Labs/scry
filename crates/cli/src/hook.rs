//! `scry hook <kind>`: reads a hook payload on stdin, mints `scry.hook_id` and the receive time
//! once, posts it to the agent's hook receiver, and always exits 0, so it never fails the harness
//! (`REVIEW_RULES.md` rule 7).
//!
//! A harness waits for its hooks, so once the payload is read nothing scry does holds it up for
//! 50 ms: the agent has [`ANSWER_WITHIN`] to answer, and the spool write that follows when it
//! doesn't waits for no disk. The payload is read to its end first, however slowly it comes,
//! because a harness that runs on Node or Bun drops what it hasn't written when the hook ends.
//!
//! It retries, with the same id, only when the agent took the connection but no answer came
//! back, so the payload may have arrived; a refused connection (the agent is down) and any
//! answer, a refusal from a full spool included, end it at once. A payload the agent never
//! answered for, or couldn't be reached for, goes into the agent's spool, which the agent sends
//! once it is back; one that did arrive as well shares its hook id and receive time with the
//! copy. A payload over [`HOOK_PAYLOAD_LIMIT_BYTES`] is neither posted nor spooled: it leaves a
//! marker the agent counts. An empty stdin carries no payload, so nothing is posted.

use std::ffi::OsStr;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use scry_agent::HOOK_PAYLOAD_LIMIT_BYTES;
use scry_schema::{HarnessKind, HookId};
use uuid::Uuid;

/// How long the harness has to write the payload; one that never closes the hook's stdin is given
/// up then.
const DEADLINE: Duration = Duration::from_secs(2);

/// How long the agent has to answer once the payload is read. With the process's own start and a
/// spool write, the hook stays well under the 50 ms it may take. A late answer loses nothing: the
/// agent's copy and the spooled one are one file.
const ANSWER_WITHIN: Duration = Duration::from_millis(10);

/// The part of the budget the post leaves for a spool write.
const SPOOL_RESERVE: Duration = Duration::from_millis(300);

/// The most times one payload is posted.
const ATTEMPTS_MAX: usize = 3;

/// Hands the payload of `kind`'s hook to the agent's hook receiver on 127.0.0.1:`port`, or to
/// that agent's spool under `scry_state_dir`, scry's state folder, when the agent can't take it;
/// succeeds whatever happens, an unknown `kind` included.
pub(crate) fn hook(kind: &OsStr, port: u16, scry_state_dir: Option<&Path>) -> ExitCode {
    let Some(kind) = kind
        .to_str()
        .and_then(|kind| kind.parse::<HarnessKind>().ok())
    else {
        return ExitCode::SUCCESS;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "the harness's time to write runs from the hook's start"
    )]
    let read_by = Instant::now() + DEADLINE;
    let Some(payload) = read_payload(io::stdin(), read_by) else {
        return ExitCode::SUCCESS;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "the harness waits for scry from here on"
    )]
    let deadline = Instant::now() + ANSWER_WITHIN + SPOOL_RESERVE;
    let agent = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    // Without a state folder there is no spool, and the payload is lost uncounted.
    let spool_dir = scry_state_dir.map(|dir| scry_agent::spool_dir(dir, port));
    hand_over(kind, agent, spool_dir, payload, deadline);
    ExitCode::SUCCESS
}

/// Posts `payload` to the hook receiver at `agent` under one newly minted id, spooling it into
/// `spool_dir` when the agent didn't answer, or leaves a marker there instead when it is over the
/// limit, all by `deadline`; how that ended, or `None` when the payload was empty, so nothing was
/// posted.
fn hand_over(
    kind: HarnessKind,
    agent: SocketAddr,
    spool_dir: Option<PathBuf>,
    payload: Payload,
    deadline: Instant,
) -> Option<HandOff> {
    let payload = match payload {
        Payload::Within(payload) if payload.is_empty() => return None,
        Payload::Within(payload) => payload,
        Payload::OverLimit { mut rest } => {
            if let Some(spool_dir) = spool_dir {
                run_until(move || scry_agent::mark_too_large(&spool_dir), deadline);
            }
            // The rest is read and dropped so the harness's write ends; a read still going at the
            // deadline is abandoned.
            run_until(move || io::copy(&mut rest, &mut io::sink()), deadline);
            return Some(HandOff::OverLimit);
        }
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "a hook id is random per invocation; the payload carries nothing unique"
    )]
    let uuid = Uuid::new_v4();
    let hook_id: HookId = uuid
        .to_string()
        .parse()
        .expect("a UUID's text is a non-empty id");
    #[expect(
        clippy::disallowed_methods,
        reason = "a hook payload's observed time is when it was received"
    )]
    // One number for the posted copy and the spooled one, so both carry the same observed time.
    let received_unix_nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
        });

    let post = Post {
        agent,
        kind: &kind,
        hook_id: &hook_id,
        received_unix_nanos,
        payload: &payload,
    };
    let delivery = post.send(deadline.checked_sub(SPOOL_RESERVE).unwrap_or(deadline));
    match (&delivery, spool_dir) {
        (Delivery::Unreachable | Delivery::Unanswered, Some(spool_dir)) => {
            let spooled = move || {
                scry_agent::spool_hook(&spool_dir, kind, hook_id, received_unix_nanos, &payload);
            };
            // If the deadline interrupts the write, the agent later recovers or counts the file.
            run_until(spooled, deadline);
        }
        (Delivery::Answered, _) | (_, None) => {}
    }
    Some(HandOff::Posted(delivery))
}

/// How handing a payload over ended.
#[derive(Debug, PartialEq, Eq)]
enum HandOff {
    /// The payload was posted and, when the agent didn't answer, spooled, provided scry's state
    /// folder is known and the write ends by the deadline.
    Posted(Delivery),
    /// The payload is over [`HOOK_PAYLOAD_LIMIT_BYTES`], so it was neither posted nor spooled
    /// and left a marker instead.
    OverLimit,
}

/// A hook payload as `scry hook` reads it.
enum Payload {
    /// The whole payload, at most [`HOOK_PAYLOAD_LIMIT_BYTES`].
    Within(Vec<u8>),
    /// A payload over the limit, known once one byte past it is read; `rest` is the input after
    /// that byte.
    OverLimit { rest: Box<dyn Read + Send> },
}

/// `input` to its end, or to one byte over [`HOOK_PAYLOAD_LIMIT_BYTES`], which decides a
/// payload over the limit without waiting for the rest; `None` when neither comes by `deadline`
/// or it can't be read.
fn read_payload(mut input: impl Read + Send + 'static, deadline: Instant) -> Option<Payload> {
    run_until(
        move || {
            let mut payload = Vec::new();
            let limit = u64::try_from(HOOK_PAYLOAD_LIMIT_BYTES + 1).expect("the limit fits in u64");
            input.by_ref().take(limit).read_to_end(&mut payload)?;
            Ok::<_, io::Error>(if payload.len() > HOOK_PAYLOAD_LIMIT_BYTES {
                Payload::OverLimit {
                    rest: Box::new(input),
                }
            } else {
                Payload::Within(payload)
            })
        },
        deadline,
    )?
    .ok()
}

/// What `work` returns, or `None` when it doesn't return by `deadline`. It runs on a thread of
/// its own, so a harness that never closes stdin or a stalled disk can't hold the hook; the
/// process exits with the thread when the hook gives up waiting.
fn run_until<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    deadline: Instant,
) -> Option<T> {
    let (sender, receiver) = mpsc::sync_channel(1);
    // A thread the system can't create leaves the work undone, as an unreadable stdin does.
    std::thread::Builder::new()
        .spawn(move || {
            // The hook may have given up waiting.
            let _ = sender.send(work());
        })
        .ok()?;
    receiver.recv_timeout(remaining(deadline)?).ok()
}

/// One hook payload on its way to the agent.
struct Post<'a> {
    agent: SocketAddr,
    kind: &'a HarnessKind,
    hook_id: &'a HookId,
    /// When the payload was read, which the agent spools as its observed time.
    received_unix_nanos: u64,
    payload: &'a [u8],
}

/// How a post ended.
#[derive(Debug, PartialEq, Eq)]
enum Delivery {
    /// The agent answered; a refusal counts, since the agent counted it and a retry can't pass
    /// a full disk in time.
    Answered,
    /// Nothing listens on the port, or the deadline passed before a connection.
    Unreachable,
    /// The agent took the payload each time, as far as is known, and never answered.
    Unanswered,
}

impl Post<'_> {
    /// Posts the payload, retrying with the same id while connections are taken but not
    /// answered, until `deadline`. The hook runs on the main thread of a process that does
    /// nothing else, so blocking I/O with timeouts holds no other task up.
    fn send(&self, deadline: Instant) -> Delivery {
        let request = self.request();
        let mut delivery = Delivery::Unreachable;
        for _ in 0..ATTEMPTS_MAX {
            let Some(left) = remaining(deadline) else {
                break;
            };
            let Ok(mut stream) = TcpStream::connect_timeout(&self.agent, left) else {
                return delivery;
            };
            delivery = Delivery::Unanswered;
            if exchange(&mut stream, &request, deadline) {
                return Delivery::Answered;
            }
        }
        delivery
    }

    /// The HTTP request for the receiver's contract (`crates/agent/src/hook.rs`); a test posts
    /// it to the real receiver.
    fn request(&self) -> Vec<u8> {
        let head = format!(
            "POST /v1/hooks/{kind} HTTP/1.1\r\nhost: {agent}\r\nscry-hook-id: {hook_id}\r\nscry-received-at: {received_unix_nanos}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n",
            kind = self.kind,
            received_unix_nanos = self.received_unix_nanos,
            agent = self.agent,
            hook_id = self.hook_id,
            length = self.payload.len(),
        );
        let mut request = head.into_bytes();
        request.extend_from_slice(self.payload);
        request
    }
}

/// Writes `request` to `stream` and waits for the first byte of an answer, both before
/// `deadline`; whether one came. The answer's content doesn't change what the hook does next.
fn exchange(stream: &mut TcpStream, request: &[u8], deadline: Instant) -> bool {
    // Each write gets only the time left: a write timeout restarts on every partial write, so
    // one set before `write_all` would let a slow reader hold the hook past the deadline.
    let mut unsent = request;
    while !unsent.is_empty() {
        let Some(left) = remaining(deadline) else {
            return false;
        };
        if stream.set_write_timeout(Some(left)).is_err() {
            return false;
        }
        match stream.write(unsent) {
            Ok(0) => return false,
            Ok(written) => unsent = &unsent[written..],
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    let Some(left) = remaining(deadline) else {
        return false;
    };
    let mut first = [0_u8; 1];
    stream.set_read_timeout(Some(left)).is_ok() && stream.read(&mut first).is_ok_and(|n| n > 0)
}

/// The time left until `deadline`; `None` once it has passed.
fn remaining(deadline: Instant) -> Option<Duration> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the hook's deadline is wall time"
    )]
    let now = Instant::now();
    deadline
        .checked_duration_since(now)
        .filter(|left| !left.is_zero())
}

#[cfg(test)]
mod tests {
    use std::io::BufRead;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use scry_agent::{AgentConfig, AgentError, Listeners, Runtime};
    use scry_harness_claude_code::ClaudeCode;
    use scry_pipeline::Roots;
    use scry_sanitizer::Policy;
    use tokio::task::JoinHandle;
    use tokio_util::sync::CancellationToken;

    use super::*;

    /// Reads `input` and hands it over as the hook does, both by `deadline`.
    fn hand_off(
        kind: HarnessKind,
        agent: SocketAddr,
        spool_dir: Option<PathBuf>,
        input: impl Read + Send + 'static,
        deadline: Instant,
    ) -> Option<HandOff> {
        let payload = read_payload(input, deadline)?;
        hand_over(kind, agent, spool_dir, payload, deadline)
    }

    fn id(text: &str) -> HookId {
        text.parse().expect("a valid id")
    }

    /// A post of `payload` read 7 ns past the epoch.
    fn post<'a>(
        agent: SocketAddr,
        kind: &'a HarnessKind,
        hook_id: &'a HookId,
        payload: &'a [u8],
    ) -> Post<'a> {
        Post {
            agent,
            kind,
            hook_id,
            received_unix_nanos: 7,
            payload,
        }
    }

    /// What a fake receiver does with a connection it doesn't answer.
    #[derive(Clone, Copy)]
    enum Silence {
        /// Closes it, as an agent that stopped mid-request does.
        Close,
        /// Keeps it open, as an agent that hangs does.
        Hold,
    }

    /// One request a fake receiver read.
    struct Request {
        head: String,
        body: Vec<u8>,
    }

    impl Request {
        /// The value of the header `name`.
        fn header(&self, name: &str) -> Option<&str> {
            self.head.lines().find_map(|line| {
                let (key, value) = line.split_once(": ")?;
                (key == name).then_some(value)
            })
        }
    }

    /// A fake receiver that reads each request, leaves the first `unanswered` without a word,
    /// as `silence` says, then answers `202`. It records each request's head and body.
    fn fake_agent(unanswered: usize, silence: Silence) -> (SocketAddr, Arc<Mutex<Vec<Request>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let address = listener.local_addr().expect("bound");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        std::thread::spawn(move || {
            #[expect(
                clippy::collection_is_never_read,
                reason = "keeps the held connections open"
            )]
            let mut held = Vec::new();
            for (index, stream) in listener.incoming().enumerate() {
                let mut stream = stream.expect("accepts");
                let mut reader = io::BufReader::new(stream.try_clone().expect("clones"));
                let mut head = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).expect("reads");
                    if let Some(value) = line.strip_prefix("content-length: ") {
                        length = value.trim().parse().expect("a length");
                    }
                    if line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).expect("reads the body");
                seen.lock()
                    .expect("unpoisoned")
                    .push(Request { head, body });
                if index >= unanswered {
                    stream
                        .write_all(b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n")
                        .expect("answers");
                } else if matches!(silence, Silence::Hold) {
                    held.push(stream);
                }
            }
        });
        (address, requests)
    }

    #[expect(clippy::disallowed_methods, reason = "a test deadline")]
    fn deadline_from_now() -> Instant {
        Instant::now() + DEADLINE
    }

    #[expect(clippy::disallowed_methods, reason = "times the hook")]
    fn clock() -> Instant {
        Instant::now()
    }

    /// How late past its deadline a post may return: a scheduling margin, far below a retry.
    const LATE_MAX: Duration = Duration::from_millis(100);

    #[test]
    fn a_retry_after_a_lost_answer_resends_the_same_id_and_payload() {
        let (agent, requests) = fake_agent(1, Silence::Close);
        let kind = HarnessKind::ClaudeCode;
        let hook_id = id("h-1");

        let delivery = post(agent, &kind, &hook_id, b"{\"a\":1}").send(deadline_from_now());

        assert_eq!(delivery, Delivery::Answered);
        let requests = requests.lock().expect("unpoisoned");
        assert_eq!(requests.len(), 2);
        for request in requests.iter() {
            assert!(
                request
                    .head
                    .starts_with("POST /v1/hooks/claude-code HTTP/1.1\r\n"),
                "{}",
                request.head
            );
            assert_eq!(request.header("scry-hook-id"), Some("h-1"));
            assert_eq!(request.header("scry-received-at"), Some("7"));
            assert_eq!(request.body, b"{\"a\":1}");
        }
    }

    #[test]
    fn an_answer_ends_the_post_at_once() {
        let (agent, requests) = fake_agent(0, Silence::Close);
        let kind = HarnessKind::Codex;
        let hook_id = id("h-1");
        assert_eq!(
            post(agent, &kind, &hook_id, b"{}").send(deadline_from_now()),
            Delivery::Answered
        );
        assert_eq!(requests.lock().expect("unpoisoned").len(), 1);
    }

    #[test]
    fn with_the_agent_down_the_hook_returns_within_100_ms() {
        // A port that was just free: bind, read the address, close.
        let agent = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a free port");
        let kind = HarnessKind::ClaudeCode;
        let hook_id = id("h-1");
        let started = clock();

        let delivery = post(agent, &kind, &hook_id, b"{}").send(deadline_from_now());

        assert_eq!(delivery, Delivery::Unreachable);
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn an_agent_that_never_answers_is_given_up_at_the_deadline() {
        let (agent, requests) = fake_agent(usize::MAX, Silence::Hold);
        let kind = HarnessKind::ClaudeCode;
        let hook_id = id("h-1");
        let started = clock();
        let deadline = started + Duration::from_millis(300);

        let delivery = post(agent, &kind, &hook_id, b"{}").send(deadline);

        assert_eq!(delivery, Delivery::Unanswered);
        assert!(remaining(deadline).is_none());
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(300) + LATE_MAX,
            "{elapsed:?}"
        );
        assert!(requests.lock().expect("unpoisoned").len() <= ATTEMPTS_MAX);
    }

    #[test]
    fn a_connection_closed_mid_write_ends_its_attempt_at_once() {
        // An agent that closes each connection unread: a large payload's write then fails.
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let agent = listener.local_addr().expect("bound");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                drop(stream);
            }
        });
        let kind = HarnessKind::ClaudeCode;
        let hook_id = id("h-1");
        let payload = vec![b'x'; 8 * 1024 * 1024];
        let started = clock();

        let delivery = post(agent, &kind, &hook_id, &payload).send(deadline_from_now());

        assert_eq!(delivery, Delivery::Unanswered);
        let elapsed = started.elapsed();
        assert!(elapsed < DEADLINE / 2, "{elapsed:?}");
    }

    #[test]
    fn a_payload_larger_than_the_socket_buffers_is_given_up_at_the_deadline() {
        // A listener that never accepts: the kernel takes the connection, nobody reads it.
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let agent = listener.local_addr().expect("bound");
        let kind = HarnessKind::ClaudeCode;
        let hook_id = id("h-1");
        let payload = vec![b'x'; 8 * 1024 * 1024];
        let started = clock();
        let deadline = started + Duration::from_millis(300);

        let delivery = post(agent, &kind, &hook_id, &payload).send(deadline);

        assert_eq!(delivery, Delivery::Unanswered);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(300) + LATE_MAX,
            "{elapsed:?}"
        );
        drop(listener);
    }

    #[test]
    fn a_hand_off_posts_the_whole_input_under_one_minted_id() {
        let (agent, requests) = fake_agent(1, Silence::Close);
        let payload = br#"{"hook_event_name":"Stop","session_id":"s-1"}"#;

        let delivery = hand_off(
            HarnessKind::ClaudeCode,
            agent,
            None,
            io::Cursor::new(payload.to_vec()),
            deadline_from_now(),
        );

        assert_eq!(delivery, Some(HandOff::Posted(Delivery::Answered)));
        let requests = std::mem::take(&mut *requests.lock().expect("unpoisoned"));
        let [first, retry] = &requests[..] else {
            panic!("an attempt and its retry");
        };
        assert_eq!(
            (&first.body[..], &retry.body[..]),
            (&payload[..], &payload[..])
        );
        let hook_id = first.header("scry-hook-id").expect("an id");
        assert!(hook_id.parse::<Uuid>().is_ok(), "{hook_id}");
        for header in ["scry-hook-id", "scry-received-at"] {
            assert_eq!(first.header(header), retry.header(header), "{header}");
        }
    }

    /// Every file in `dir`, sorted: records and markers.
    fn spooled(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(dir).map_or_else(
            |_| Vec::new(),
            |entries| {
                entries
                    .map(|entry| entry.expect("an entry").path())
                    .collect()
            },
        );
        files.sort();
        files
    }

    /// The header line of the spooled record file at `path`.
    fn header(path: &std::path::Path) -> serde_json::Value {
        let file = std::fs::read(path).expect("reads");
        let line = file.split(|byte| *byte == b'\n').next().expect("a line");
        serde_json::from_slice(line).expect("a JSON header")
    }

    fn unix_nanos(time: SystemTime) -> u64 {
        let elapsed = time
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("after 1970");
        u64::try_from(elapsed.as_nanos()).expect("fits")
    }

    #[test]
    fn a_payload_the_agent_never_took_is_spooled_and_one_it_answered_is_not() {
        let spool = tempfile::tempdir().expect("tempdir");
        let down = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a free port");
        let (silent, silent_requests) = fake_agent(usize::MAX, Silence::Hold);
        let (answering, _) = fake_agent(0, Silence::Close);
        let hand_off_to = |agent, deadline| {
            hand_off(
                HarnessKind::ClaudeCode,
                agent,
                Some(spool.path().to_owned()),
                io::Cursor::new(b"{}".to_vec()),
                deadline,
            )
        };

        assert_eq!(
            hand_off_to(down, deadline_from_now()),
            Some(HandOff::Posted(Delivery::Unreachable))
        );
        assert_eq!(spooled(spool.path()).len(), 1);

        // The post ends early enough for the spool write to end by the deadline, and the
        // spooled copy keeps the posted id and receive time, the time the payload was read.
        #[expect(clippy::disallowed_methods, reason = "brackets the receive time")]
        let before = SystemTime::now();
        let started = clock();
        let deadline = started + SPOOL_RESERVE + Duration::from_millis(300);
        assert_eq!(
            hand_off_to(silent, deadline),
            Some(HandOff::Posted(Delivery::Unanswered))
        );
        assert!(remaining(deadline).is_some(), "{:?}", started.elapsed());
        let files = spooled(spool.path());
        let [_, file] = files.as_slice() else {
            panic!("two spooled files: {files:?}");
        };
        let header = header(file);
        let observed = header["observed_unix_nanos"].as_u64().expect("a time");
        let requests = std::mem::take(&mut *silent_requests.lock().expect("unpoisoned"));
        assert!(!requests.is_empty());
        for request in &requests {
            assert_eq!(
                header["origin"]["hook"]["hook_id"].as_str(),
                request.header("scry-hook-id")
            );
            assert_eq!(
                request.header("scry-received-at"),
                Some(observed.to_string().as_str())
            );
        }
        let read_by = unix_nanos(before) + 100_000_000;
        assert!(
            (unix_nanos(before)..read_by).contains(&observed),
            "observed {observed}, read from {} on",
            unix_nanos(before)
        );

        assert_eq!(
            hand_off_to(answering, deadline_from_now()),
            Some(HandOff::Posted(Delivery::Answered))
        );
        assert_eq!(spooled(spool.path()).len(), 2);
    }

    #[test]
    fn a_payload_over_the_limit_is_neither_posted_nor_spooled_but_leaves_one_marker() {
        let spool = tempfile::tempdir().expect("tempdir");
        let (agent, requests) = fake_agent(0, Silence::Close);
        let hand_off_of = |size| {
            hand_off(
                HarnessKind::ClaudeCode,
                agent,
                Some(spool.path().to_owned()),
                io::Cursor::new(vec![b'x'; size]),
                deadline_from_now(),
            )
        };

        // Over the limit by a byte and by many times the socket buffers alike.
        for size in [HOOK_PAYLOAD_LIMIT_BYTES + 1, 4 * HOOK_PAYLOAD_LIMIT_BYTES] {
            assert_eq!(hand_off_of(size), Some(HandOff::OverLimit));
            let files = spooled(spool.path());
            let [marker] = files.as_slice() else {
                panic!("one marker: {files:?}");
            };
            let name = marker.file_name().and_then(OsStr::to_str).expect("a name");
            assert!(name.ends_with(".too_large.dropped"), "{name}");
            std::fs::remove_file(marker).expect("deleted, as the agent does once it counts it");
        }
        assert!(requests.lock().expect("unpoisoned").is_empty());

        // A payload at the limit is posted.
        assert_eq!(
            hand_off_of(HOOK_PAYLOAD_LIMIT_BYTES),
            Some(HandOff::Posted(Delivery::Answered))
        );
        assert_eq!(spooled(spool.path()), Vec::<std::path::PathBuf>::new());
        let requests = std::mem::take(&mut *requests.lock().expect("unpoisoned"));
        let [request] = requests.as_slice() else {
            panic!("one request");
        };
        assert_eq!(request.body.len(), HOOK_PAYLOAD_LIMIT_BYTES);
    }

    #[test]
    fn a_payload_over_the_limit_whose_input_stays_open_leaves_one_marker_by_the_deadline() {
        let spool = tempfile::tempdir().expect("tempdir");
        let (agent, requests) = fake_agent(0, Silence::Close);
        let (input, mut writer) = io::pipe().expect("a pipe");
        // The harness writes past the limit and keeps its end open past the deadline.
        std::thread::spawn(move || {
            let _ = writer.write_all(&vec![b'x'; HOOK_PAYLOAD_LIMIT_BYTES + 1024 * 1024]);
            // test-wait: keep the pipe open past the hook deadline.
            std::thread::sleep(Duration::from_secs(3));
        });
        let started = clock();
        let deadline = started + Duration::from_millis(500);

        let handed_off = hand_off(
            HarnessKind::ClaudeCode,
            agent,
            Some(spool.path().to_owned()),
            input,
            deadline,
        );

        assert_eq!(handed_off, Some(HandOff::OverLimit));
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(500) + LATE_MAX,
            "{elapsed:?}"
        );
        let files = spooled(spool.path());
        let [marker] = files.as_slice() else {
            panic!("one marker: {files:?}");
        };
        let name = marker.file_name().and_then(OsStr::to_str).expect("a name");
        assert!(name.ends_with(".too_large.dropped"), "{name}");
        assert!(requests.lock().expect("unpoisoned").is_empty());
    }

    #[test]
    fn an_empty_input_posts_nothing() {
        let (agent, requests) = fake_agent(0, Silence::Close);

        let delivery = hand_off(
            HarnessKind::ClaudeCode,
            agent,
            None,
            io::empty(),
            deadline_from_now(),
        );

        assert_eq!(delivery, None);
        assert!(requests.lock().expect("unpoisoned").is_empty());
    }

    #[test]
    fn an_input_that_never_ends_is_given_up_at_the_deadline() {
        let (agent, requests) = fake_agent(0, Silence::Close);
        // The writer stays open, as a harness that never closes the hook's stdin.
        let (input, _writer) = io::pipe().expect("a pipe");
        let started = clock();
        let deadline = started + Duration::from_millis(300);

        let delivery = hand_off(HarnessKind::ClaudeCode, agent, None, input, deadline);

        assert_eq!(delivery, None);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(300) + LATE_MAX,
            "{elapsed:?}"
        );
        assert!(requests.lock().expect("unpoisoned").is_empty());
    }

    /// The agent, started on loopback ports the system picks with one harness, Claude Code, so
    /// the receiver takes its hooks, and the agent's hook address. Its collector address is free
    /// too: a hook is answered once queued, before any forward.
    async fn start_agent(
        state_dir: &std::path::Path,
    ) -> (
        SocketAddr,
        CancellationToken,
        JoinHandle<Result<(), AgentError>>,
    ) {
        // Held until the agent's listeners are bound, so none of them takes the collector's port.
        let reserved = TcpListener::bind("127.0.0.1:0").expect("binds");
        let collector = reserved.local_addr().expect("bound");
        let bind = || tokio::net::TcpListener::bind("127.0.0.1:0");
        let listeners = Listeners {
            grpc: bind().await.expect("binds"),
            http: bind().await.expect("binds"),
            hook: bind().await.expect("binds"),
        };
        drop(reserved);
        let address = listeners.hook.local_addr().expect("bound");
        let runtime = Runtime {
            collector,
            state_dir: state_dir.to_owned(),
            scry_state_dir: state_dir.to_owned(),
            harnesses: vec![Arc::new(ClaudeCode::default())],
            connectors: Vec::new(),
            roots: Roots::new(state_dir.to_owned(), |_| None, None),
            receive_limit_bytes: AgentConfig::default().receive_limit_bytes,
            expiry: None,
            deleted_sessions: Arc::default(),
            state_disk: None,
            build: None,
            host_name: None,
        };
        let cancel = CancellationToken::new();
        let receiving = scry_agent::start(runtime, listeners, &cancel)
            .await
            .expect("the agent starts");
        let tenant = "0b1d6f5e-3c2a-4f7b-9e8d-1a2b3c4d5e6f"
            .parse()
            .expect("a valid tenant");
        let token = scry_agent::CollectorToken::new("test-token").expect("a valid token");
        (
            address,
            cancel,
            tokio::spawn(receiving.run(tenant, token, Arc::new(Policy::local()), None)),
        )
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_agents_receiver_spools_the_request_at_the_time_the_hook_read_it() {
        let state = tempfile::tempdir().expect("tempdir");
        let (agent, cancel, task) = start_agent(state.path()).await;

        let answer = tokio::task::spawn_blocking(move || {
            let kind = HarnessKind::ClaudeCode;
            let hook_id = id(&Uuid::nil().to_string());
            let request = post(agent, &kind, &hook_id, b"{}").request();
            let mut stream =
                TcpStream::connect_timeout(&agent, Duration::from_secs(5)).expect("connects");
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .expect("sets a timeout");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("sets a timeout");
            stream.write_all(&request).expect("writes");
            let mut answer = String::new();
            stream.read_to_string(&mut answer).expect("reads");
            answer
        })
        .await
        .expect("no panic");

        cancel.cancel();
        task.await
            .expect("no panic")
            .expect("the agent stops cleanly");
        assert!(answer.starts_with("HTTP/1.1 202 "), "{answer}");
        // The collector is down, so the agent's copy stays in its spool.
        let files = spooled(&scry_agent::spool_dir(state.path(), agent.port()));
        let [file] = files.as_slice() else {
            panic!("one spooled file: {files:?}");
        };
        assert_eq!(header(file)["observed_unix_nanos"].as_u64(), Some(7));
    }
}
