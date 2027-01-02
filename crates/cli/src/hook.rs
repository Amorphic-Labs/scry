//! `scry hook <kind>`: reads a hook payload on stdin, mints `scry.hook_id` and the receive time,
//! writes them to a file of its own in the spool of the agent on `--port`, and always exits 0 without
//! a word, so it never fails the harness (`REVIEW_RULES.md` rule 7).
//!
//! A harness waits for its hooks, so this opens no connection and waits for no agent and no other
//! hook: it writes the same file whether scry runs, is stopped or hangs, and the agent takes it when
//! it looks. The payload is read to its end first, however slowly it comes, because a harness that
//! runs on Node or Bun drops what it hasn't written when the hook ends.
//!
//! A payload over [`HOOK_PAYLOAD_LIMIT_BYTES`], or one the spool or the disk has no room for, is
//! tallied for the agent to count. An empty stdin carries no payload, so nothing is written.

use std::ffi::OsStr;
use std::io::{self, Read};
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

/// How long the write may take once the payload is read, which only a disk that hangs uses up.
const WRITE_WITHIN: Duration = Duration::from_millis(300);

/// Writes the payload of `kind`'s hook to the spool of the agent whose hook port is `port`, under
/// `scry_state_dir`, scry's state folder; succeeds whatever happens, an unknown `kind` included.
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
    let deadline = Instant::now() + WRITE_WITHIN;
    // Without a state folder there is no spool, and the payload is lost uncounted.
    if let Some(dir) = scry_state_dir {
        write(kind, scry_agent::spool_dir(dir, port), payload, deadline);
    }
    ExitCode::SUCCESS
}

/// Writes `payload` to `spool_dir` under a newly minted id, or adds to the tally of drops there when
/// it is over the limit, by `deadline`.
fn write(kind: HarnessKind, spool_dir: PathBuf, payload: Payload, deadline: Instant) {
    let payload = match payload {
        Payload::Within(payload) if payload.is_empty() => return,
        Payload::Within(payload) => payload,
        Payload::OverLimit { mut rest } => {
            run_until(move || scry_agent::mark_too_large(&spool_dir), deadline);
            // The rest is read and dropped so the harness's write ends; a read still going at the
            // deadline is abandoned.
            run_until(move || io::copy(&mut rest, &mut io::sink()), deadline);
            return;
        }
    };
    let (hook_id, received_unix_nanos) = stamp();
    // The agent counts a file the deadline cuts short.
    run_until(
        move || scry_agent::spool_hook(&spool_dir, kind, hook_id, received_unix_nanos, &payload),
        deadline,
    );
}

/// A new hook id, and now in nanoseconds since the Unix epoch.
pub(crate) fn stamp() -> (HookId, u64) {
    #[expect(
        clippy::disallowed_methods,
        reason = "a hook id is random per invocation; the payload carries nothing unique"
    )]
    let uuid = Uuid::new_v4();
    #[expect(
        clippy::disallowed_methods,
        reason = "a hook payload's observed time is when it was received"
    )]
    let now = SystemTime::now();
    let hook_id = uuid.to_string().parse();
    (
        hook_id.expect("a UUID's text is a non-empty id"),
        now.duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
            }),
    )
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
    use std::io::Write as _;

    use super::*;

    /// Reads `input` and writes it as the hook does, both by `deadline`; whether the input ended.
    fn hand_over(spool_dir: &Path, input: impl Read + Send + 'static, deadline: Instant) -> bool {
        let Some(payload) = read_payload(input, deadline) else {
            return false;
        };
        write(
            HarnessKind::ClaudeCode,
            spool_dir.to_owned(),
            payload,
            deadline,
        );
        true
    }

    #[expect(clippy::disallowed_methods, reason = "times the hook")]
    fn clock() -> Instant {
        Instant::now()
    }

    /// How late past its deadline a hook may return: a scheduling margin.
    const LATE_MAX: Duration = Duration::from_millis(100);

    /// The names of the files in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .expect("lists the spool")
            .map(|entry| entry.expect("an entry").file_name().into_string())
            .collect::<Result<_, _>>()
            .expect("UTF-8 names");
        names.sort();
        names
    }

    #[test]
    fn a_payload_over_the_limit_is_tallied_and_one_at_the_limit_is_written() {
        let spool = tempfile::tempdir().expect("tempdir");
        // Over the limit by a byte and by many times the pipe's buffer alike.
        for size in [HOOK_PAYLOAD_LIMIT_BYTES + 1, 4 * HOOK_PAYLOAD_LIMIT_BYTES] {
            let input = io::Cursor::new(vec![b'x'; size]);
            assert!(hand_over(spool.path(), input, clock() + DEADLINE));
        }
        assert_eq!(names(spool.path()), ["hooks.too_large.dropped"]);
        let tally = std::fs::read(spool.path().join("hooks.too_large.dropped")).expect("reads");
        assert_eq!(tally.len(), 2, "one byte for each");

        let input = io::Cursor::new(vec![b'x'; HOOK_PAYLOAD_LIMIT_BYTES]);
        assert!(hand_over(spool.path(), input, clock() + DEADLINE));
        let names = names(spool.path());
        let [record, tally] = &names[..] else {
            panic!("a record and the tally: {names:?}");
        };
        assert_eq!(tally, "hooks.too_large.dropped");
        let record = std::fs::metadata(spool.path().join(record)).expect("the record");
        assert!(record.len() > HOOK_PAYLOAD_LIMIT_BYTES as u64);
    }

    #[test]
    fn a_payload_over_the_limit_whose_input_stays_open_is_tallied_by_the_deadline() {
        let spool = tempfile::tempdir().expect("tempdir");
        let (input, mut writer) = io::pipe().expect("a pipe");
        // The harness writes past the limit and keeps its end open past the deadline.
        std::thread::spawn(move || {
            let _ = writer.write_all(&vec![b'x'; HOOK_PAYLOAD_LIMIT_BYTES + 1024 * 1024]);
            // test-wait: keep the pipe open past the hook deadline.
            std::thread::sleep(Duration::from_secs(3));
        });
        let started = clock();
        let limit = Duration::from_millis(500);

        assert!(hand_over(spool.path(), input, started + limit));

        let elapsed = started.elapsed();
        assert!(elapsed < limit + LATE_MAX, "{elapsed:?}");
        assert_eq!(names(spool.path()), ["hooks.too_large.dropped"]);
    }

    #[test]
    fn an_empty_input_writes_nothing() {
        let spool = tempfile::tempdir().expect("tempdir");
        assert!(hand_over(spool.path(), io::empty(), clock() + DEADLINE));
        assert_eq!(names(spool.path()), Vec::<String>::new());
    }

    #[test]
    fn an_input_that_never_ends_is_given_up_at_the_deadline() {
        let spool = tempfile::tempdir().expect("tempdir");
        // The writer stays open, as a harness that never closes the hook's stdin.
        let (input, _writer) = io::pipe().expect("a pipe");
        let started = clock();
        let limit = Duration::from_millis(300);

        assert!(!hand_over(spool.path(), input, started + limit));

        let elapsed = started.elapsed();
        assert!(elapsed < limit + LATE_MAX, "{elapsed:?}");
        assert_eq!(names(spool.path()), Vec::<String>::new());
    }
}
