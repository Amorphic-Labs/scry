//! `scry hook` exits 0 without a word whatever it is given, so a hook never blocks or fails the
//! harness, opens no connection, waits for no lock, and leaves its payload in the spool of the agent
//! on the port it is given, which that agent takes whether it ran at the time or not. Each run gets a temporary state
//! folder, so no test writes into a real agent's spool.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{ErrorKind, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use scry_agent::{AgentConfig, Listeners, Runtime, SessionStates};
use scry_harness_claude_code::ClaudeCode;
use scry_harness_codex::Codex;
use scry_pipeline::Roots;
use scry_sanitizer::Policy;
use scry_schema::SessionState;
use tokio_util::sync::CancellationToken;

#[path = "support/install.rs"]
mod install;
#[path = "support/process.rs"]
mod process;

use install::Install;
use process::{kill, wait_until};

/// `scry hook` with `args`, its own state folder and none of the user's scry settings.
fn scry_hook(args: &[&str], state_home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_scry"));
    command
        .args(args)
        .env("XDG_STATE_HOME", state_home)
        .env_remove("SCRY_CONFIG")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[test]
fn a_hook_exits_0_whatever_its_arguments_and_environment() {
    let state = tempfile::tempdir().expect("tempdir");
    let cases: [(&[&str], Option<&str>); 5] = [
        (&["hook", "claude-code"], None),
        (&["hook", "claude-code"], Some("Not A Slug!")),
        (&["hook", "no-such-harness"], None),
        (&["hook"], None),
        (&["--worktree", "Not A Slug!", "hook", "claude-code"], None),
    ];
    for (args, worktree) in cases {
        let mut command = scry_hook(args, state.path());
        command.stdin(Stdio::null());
        match worktree {
            Some(slug) => command.env("SCRY_WORKTREE", slug),
            None => command.env_remove("SCRY_WORKTREE"),
        };
        let status = command.status().expect("runs scry hook");
        assert!(
            status.success(),
            "{args:?} with SCRY_WORKTREE={worktree:?}: {status}"
        );
    }
}

/// Runs `command`, a hook, with `payload`; it must succeed without a word.
fn run_silently(command: &mut Command, payload: &[u8]) {
    let mut hook = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("runs scry hook");
    let mut stdin = hook.stdin.take().expect("stdin is piped");
    stdin.write_all(payload).expect("writes the payload");
    drop(stdin);
    let output = hook.wait_with_output().expect("scry hook ends");
    assert!(output.status.success(), "{}", output.status);
    assert_eq!((&*output.stdout, &*output.stderr), (&b""[..], &b""[..]));
}

/// `scry hook` of `kind` for the agent on `port`.
fn hook_to(kind: &str, port: u16, state_home: &Path) -> Command {
    scry_hook(&["hook", kind, "--port", &port.to_string()], state_home)
}

/// The agent in this process, with Claude Code and Codex, sessions in `home` and no collector, so
/// every record it takes stays in its spool.
struct Agent {
    port: u16,
    states: Arc<SessionStates>,
    cancel: CancellationToken,
    runtime: tokio::runtime::Runtime,
}

impl Agent {
    fn start(home: &Path, state_home: &Path, port: u16) -> Self {
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        let cancel = CancellationToken::new();
        let state_dir = state_home.join("scry");
        let started = runtime.block_on(async {
            let bind = |port| tokio::net::TcpListener::bind(("127.0.0.1", port));
            let listeners = Listeners {
                grpc: bind(0).await.expect("binds"),
                http: bind(0).await.expect("binds"),
                hook: bind(port).await.expect("binds"),
            };
            let port = listeners.hook.local_addr().expect("bound").port();
            // Nothing listens on the discard port.
            let collector = "127.0.0.1:9".parse().expect("an address");
            let agent = Runtime {
                collector,
                state_dir: state_dir.join("agent"),
                scry_state_dir: state_dir,
                harnesses: vec![Arc::new(ClaudeCode::default()), Arc::new(Codex::default())],
                connectors: Vec::new(),
                roots: Roots::new(home.to_owned(), |_| None, None),
                receive_limit_bytes: AgentConfig::default().receive_limit_bytes,
                expiry: None,
                deleted_sessions: Arc::default(),
                state_disk: None,
                build: None,
                host_name: None,
            };
            let receiving = scry_agent::start(agent, listeners, &cancel)
                .await
                .expect("the agent starts");
            let states = Arc::clone(receiving.states());
            states.seed([]);
            let tenant = "0b1d6f5e-3c2a-4f7b-9e8d-1a2b3c4d5e6f"
                .parse()
                .expect("a valid tenant");
            let token = scry_agent::CollectorToken::new("test-token").expect("a valid token");
            tokio::spawn(receiving.run(tenant, token, Arc::new(Policy::local()), None));
            (port, states)
        });
        let (port, states) = started;
        Self {
            port,
            states,
            cancel,
            runtime,
        }
    }

    fn stop(self) {
        self.cancel.cancel();
        drop(self.runtime);
    }
}

/// A record file's harness kind, receive time and payload.
type Record = (String, u64, Vec<u8>);

/// The hook records in the spool of `port`'s agent.
fn records(state_home: &Path, port: u16) -> Vec<Record> {
    let mut ids = BTreeSet::new();
    std::fs::read_dir(spool_of(state_home, port))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let path = entry.expect("an entry").path();
            // A name that starts with a dot is a record still being written.
            let name = path.file_name()?.to_str()?;
            (name.ends_with(".record") && !name.starts_with('.'))
                .then(|| std::fs::read(&path).ok())?
        })
        .map(|mut record| {
            let line_end = record
                .iter()
                .position(|byte| *byte == b'\n')
                .expect("a header line");
            let payload = record.split_off(line_end + 1);
            let header: serde_json::Value = serde_json::from_slice(&record).expect("JSON");
            let kind = header["origin"]["hook"]["kind"].as_str().expect("a kind");
            // Distinct files with one id would collapse into one event on replay.
            let id = header["origin"]["hook"]["hook_id"].as_str().expect("an id");
            assert!(
                ids.insert(uuid::Uuid::parse_str(id).expect("a UUID")),
                "duplicate hook id {id}"
            );
            let observed = header["observed_unix_nanos"].as_u64().expect("a time");
            (kind.to_owned(), observed, payload)
        })
        .collect()
}

#[expect(clippy::disallowed_methods, reason = "brackets a hook's receive time")]
fn unix_nanos_now() -> u64 {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("after 1970");
    u64::try_from(now.as_nanos()).expect("fits")
}

#[test]
fn a_hook_opens_no_connection_to_the_port_it_is_given() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let port = listener.local_addr().expect("bound").port();
    let state = tempfile::tempdir().expect("tempdir");

    run_silently(&mut hook_to("claude-code", port, state.path()), b"{}");

    // The system would have queued a connection for this listener by now.
    listener
        .set_nonblocking(true)
        .expect("asks without waiting");
    let connected = listener.accept().map_err(|error| error.kind());
    assert!(
        matches!(connected, Err(ErrorKind::WouldBlock)),
        "{connected:?}"
    );
}

#[test]
fn an_agent_takes_hooks_from_before_its_start_and_during_its_run_with_their_receive_times() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let port = free_port();
    let payloads = [
        r#"{"hook_event_name":"Stop","session_id":"before"}"#,
        r#"{"hook_event_name":"Stop","session_id":"during"}"#,
    ];
    let before = unix_nanos_now();
    run_silently(
        &mut hook_to("claude-code", port, state.path()),
        payloads[0].as_bytes(),
    );
    let between = unix_nanos_now();

    let agent = Agent::start(home.path(), state.path(), port);
    run_silently(
        &mut hook_to("codex", port, state.path()),
        payloads[1].as_bytes(),
    );
    wait_until("both hooks are in the agent's spool", || {
        records(state.path(), port).len() == 2
    });
    let after = unix_nanos_now();
    agent.stop();

    let mut records = records(state.path(), port);
    records.sort_by_key(|(_, observed, _)| *observed);
    let [first, second] = records.as_slice() else {
        panic!("two records: {records:?}");
    };
    assert_eq!(
        (first.0.as_str(), &*first.2),
        ("claude-code", payloads[0].as_bytes())
    );
    assert_eq!(
        (second.0.as_str(), &*second.2),
        ("codex", payloads[1].as_bytes())
    );
    assert!((before..between).contains(&first.1));
    assert!((between..after).contains(&second.1));
}

/// The transcript of a session whose prompt has no answer yet.
const PROMPT: &str = r#"{"type":"user","uuid":"u1","sessionId":"one","timestamp":"2026-12-31T10:00:00Z","message":{"role":"user","content":"Work"}}
"#;

/// A session that asks for approval shows half a second later at the earliest, since most requests
/// are answered without a person.
#[test]
fn a_state_appears_within_a_second_of_its_hook() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let sessions = home.path().join(".claude/projects/project");
    std::fs::create_dir_all(&sessions).expect("a folder");
    std::fs::write(sessions.join("one.jsonl"), PROMPT).expect("a transcript");
    let agent = Agent::start(home.path(), state.path(), 0);
    let states = agent.states.subscribe();
    let is_waiting = || {
        let table = Arc::clone(&states.borrow());
        let session = table.sessions.values().next()?;
        Some(matches!(session.state, SessionState::NeedsApproval { .. }))
    };
    wait_until("the session is listed", || is_waiting().is_some());

    let time = |payload: &str, waits: bool| {
        #[expect(clippy::disallowed_methods, reason = "times the state")]
        let started = Instant::now();
        run_silently(
            &mut hook_to("claude-code", agent.port, state.path()),
            payload.as_bytes(),
        );
        while is_waiting() != Some(waits) {
            assert!(started.elapsed() < Duration::from_secs(5), "{payload}");
            // test-wait: measure when the state appears, to the millisecond.
            std::thread::sleep(Duration::from_millis(1));
        }
        started.elapsed()
    };
    let mut asked = Vec::new();
    let mut answered = Vec::new();
    for _ in 0..20 {
        asked.push(time(
            r#"{"hook_event_name":"PermissionRequest","session_id":"one","tool_name":"Bash","tool_input":{}}"#,
            true,
        ));
        answered.push(time(
            r#"{"hook_event_name":"UserPromptSubmit","session_id":"one","prompt":"Go on"}"#,
            false,
        ));
    }
    agent.stop();

    for (what, mut times) in [("asks", asked), ("is answered", answered)] {
        times.sort_unstable();
        assert!(times[19] < Duration::from_secs(1), "{what}: {times:?}");
    }
}

/// The spool folder of `port`'s agent.
fn spool_of(state_home: &Path, port: u16) -> PathBuf {
    scry_agent::spool_dir(&state_home.join("scry"), port)
}

/// The drops tallied for `reason` in `spool`.
fn tally(spool: &Path, reason: &str) -> u64 {
    std::fs::metadata(spool.join(format!("hooks.{reason}.dropped"))).map_or(0, |tally| tally.len())
}

/// Eight agents of two kinds call hooks at once while scry takes them. Payloads go from a few bytes
/// to many times the 4 KiB a pipe writes at once.
#[test]
fn hooks_of_many_agents_at_once_each_arrive_once_and_whole() {
    const AGENTS: usize = 8;
    const HOOKS: usize = 200;
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let agent = Agent::start(home.path(), state.path(), 0);
    let port = agent.port;
    let payload = |from: usize, number: usize| {
        let text = "x".repeat(1 << (2 * (number % 10)));
        format!(
            r#"{{"hook_event_name":"PostToolUse","from":{from},"number":{number},"text":"{text}"}}"#
        )
    };
    let kind = |from: usize| ["claude-code", "codex"][from % 2];
    let payload = &payload;

    std::thread::scope(|threads| {
        for from in 0..AGENTS {
            let state = state.path();
            threads.spawn(move || {
                for number in 0..HOOKS {
                    run_silently(
                        &mut hook_to(kind(from), port, state),
                        payload(from, number).as_bytes(),
                    );
                }
            });
        }
    });
    wait_until("every hook is in the agent's spool", || {
        records(state.path(), port).len() == AGENTS * HOOKS
    });
    agent.stop();

    let arrived: BTreeSet<_> = records(state.path(), port)
        .into_iter()
        .map(|(kind, _, payload)| (kind, String::from_utf8(payload).expect("UTF-8")))
        .collect();
    let sent: BTreeSet<_> = (0..AGENTS)
        .flat_map(|from| (0..HOOKS).map(move |number| (from, number)))
        .map(|(from, number)| (kind(from).to_owned(), payload(from, number)))
        .collect();
    assert!(arrived == sent, "{} of {}", arrived.len(), sent.len());
}

/// A hook is killed at every step: while it starts, reads, writes and ends. The system kills the
/// first one in the middle of its write, which none of the others is sure to be in.
#[test]
fn a_killed_hook_loses_at_most_its_own_event_and_leaves_nothing_of_it() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let port = free_port();
    let spool = spool_of(state.path(), port);
    // All of them together stay under the spool's limit.
    let payload = |number: usize| {
        let text = "x".repeat(2 * 1024 * 1024);
        format!(r#"{{"number":{number},"text":"{text}"}}"#)
    };
    let mut ended = BTreeSet::new();
    let mut hook = hook_with_a_file_limit("ulimit -c 0", 64, port, state.path())
        .stdin(Stdio::piped())
        .spawn()
        .expect("runs scry hook");
    hook.stdin
        .take()
        .expect("stdin is piped")
        .write_all(payload(41).as_bytes())
        .expect("writes");
    let killed = hook.wait().expect("the hook ends");
    assert_eq!(killed.signal(), Some(25), "{killed}: SIGXFSZ");
    let left = unfinished(&spool);
    let [half] = &left[..] else {
        panic!("one file: {left:?}");
    };
    assert_eq!(std::fs::metadata(half).expect("exists").len(), 64 * 1024);
    for number in 0..40 {
        let mut hook = hook_to("claude-code", port, state.path())
            .stdin(Stdio::piped())
            .spawn()
            .expect("runs scry hook");
        let mut stdin = hook.stdin.take().expect("stdin is piped");
        let writing = std::thread::spawn(move || {
            // The pipe breaks when the hook dies while it reads.
            let _ = stdin.write_all(payload(number).as_bytes());
        });
        // test-wait: kill each hook a millisecond later than the one before.
        std::thread::sleep(Duration::from_millis(number as u64));
        hook.kill().expect("kills the hook");
        if hook.wait().expect("the hook ends").success() {
            ended.insert(payload(number));
        }
        writing.join().expect("no panic");
    }
    run_silently(
        &mut hook_to("claude-code", port, state.path()),
        payload(40).as_bytes(),
    );
    ended.insert(payload(40));

    // The agent gives a hook a minute to finish.
    let minute_ago =
        SystemTime::UNIX_EPOCH + Duration::from_nanos(unix_nanos_now()) - Duration::from_secs(61);
    for path in unfinished(&spool) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(minute_ago))
            .expect("ages the file");
    }
    let agent = Agent::start(home.path(), state.path(), port);
    wait_until("the unfinished files are gone", || {
        unfinished(&spool).is_empty()
    });
    agent.stop();

    let all: BTreeSet<_> = (0..=41).map(payload).collect();
    let arrived: BTreeSet<_> = records(state.path(), port)
        .into_iter()
        .map(|(_, _, payload)| String::from_utf8(payload).expect("UTF-8"))
        .collect();
    assert!(arrived.is_subset(&all), "only whole events arrive");
    assert!(ended.is_subset(&arrived), "a hook that ended is kept");
}

/// The files in `spool` that hooks began and didn't finish.
fn unfinished(spool: &Path) -> Vec<PathBuf> {
    files(spool, |name| name.starts_with('.'))
}

/// The files in `spool` whose names `is_wanted`, sorted.
fn files(spool: &Path, is_wanted: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(spool)
        .expect("listed")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| is_wanted(path.file_name().and_then(OsStr::to_str).expect("UTF-8")))
        .collect();
    files.sort();
    files
}

/// `scry hook`, unable to write past the first `kib` KiB of any file, after `before` in its shell.
/// A write past them ends it with a signal, and fails when `before` ignores that.
fn hook_with_a_file_limit(before: &str, kib: u32, port: u16, state_home: &Path) -> Command {
    let mut command = Command::new("bash");
    command
        .arg("-c")
        .arg(format!(
            r#"{before}; ulimit -f "$1"; exec "$2" hook claude-code --port "$3""#
        ))
        .args([
            "-",
            &kib.to_string(),
            env!("CARGO_BIN_EXE_scry"),
            &port.to_string(),
        ])
        .env("XDG_STATE_HOME", state_home);
    command
}

/// `scry hook` with `payload` on a disk with room for the first `kib` KiB of a file.
fn run_on_a_full_disk(kib: u32, port: u16, state_home: &Path, payload: &[u8]) {
    run_silently(
        &mut hook_with_a_file_limit(r#"trap "" XFSZ"#, kib, port, state_home),
        payload,
    );
}

#[test]
fn a_hook_on_a_full_disk_succeeds_and_leaves_no_half_event() {
    let state = tempfile::tempdir().expect("tempdir");
    let port = free_port();
    let spool = spool_of(state.path(), port);
    run_silently(&mut hook_to("claude-code", port, state.path()), b"{}");
    let drops = || files(&spool, |name| name.ends_with(".dropped"));
    let others = || files(&spool, |name| !name.ends_with(".dropped"));
    let record = others();
    assert_eq!(record.len(), 1);

    // Some of the event fits, and the tally does.
    run_on_a_full_disk(1, port, state.path(), &[b'x'; 10_000]);
    assert_eq!(others(), record);
    assert_eq!(tally(&spool, "spool_write_failed"), 1);
    assert_eq!(drops().len(), 1);

    // Nothing fits, so an empty file stands for the drop.
    run_on_a_full_disk(0, port, state.path(), b"{}");
    assert_eq!(others(), record);
    assert_eq!(tally(&spool, "spool_write_failed"), 1);
    assert_eq!(drops().len(), 2, "the tally and the marker");
}

#[test]
fn the_hooks_of_a_stopped_scry_stay_under_100_mb_and_each_drop_is_tallied() {
    const SPOOL_BYTES_MAX: u64 = 100_000_000;
    let state = tempfile::tempdir().expect("tempdir");
    let port = free_port();
    let spool = spool_of(state.path(), port);
    let run = || {
        // Three blocks of the disk with its header.
        let payload = [b'x'; 10_000];
        run_silently(&mut hook_to("claude-code", port, state.path()), &payload);
    };
    run();
    // A large one from before, which leaves room for five and a half more.
    let filled = SPOOL_BYTES_MAX / 4096 * 4096 - 4096 * 3 * 6 - 4096;
    let large = format!(
        "{:020}-00000000-0000-4000-8000-000000000000.{filled}.record",
        1
    );
    std::fs::File::create_new(spool.join(large))
        .and_then(|file| file.set_len(filled))
        .expect("fills the spool");

    for _ in 0..8 {
        run();
    }

    let records = files(&spool, |name| name.ends_with(".record"));
    assert_eq!(records.len(), 2 + 5);
    let on_disk = records.iter().map(|path| {
        let length = std::fs::metadata(path).expect("exists").len();
        length.next_multiple_of(4096)
    });
    assert!(on_disk.sum::<u64>() <= SPOOL_BYTES_MAX);
    assert_eq!(tally(&spool, "hook_spool_full"), 3);
}

/// A process that is stopped keeps the locks it holds. Here another one holds every lock it could.
#[test]
fn a_hook_waits_for_no_lock_and_loses_nothing_to_one() {
    let state = tempfile::tempdir().expect("tempdir");
    let port = free_port();
    let spool = spool_of(state.path(), port);
    let too_large = vec![b'x'; scry_agent::HOOK_PAYLOAD_LIMIT_BYTES + 1];
    let drop_one = || run_silently(&mut hook_to("codex", port, state.path()), &too_large);
    time_hook(port, state.path(), 0);
    drop_one();
    let mut paths = files(&spool, |_| true);
    assert_eq!(paths.len(), 2, "the record and the tally");
    paths.push(spool.clone());
    let _held: Vec<_> = paths
        .iter()
        .map(|path| {
            let file = std::fs::File::open(path).expect("opens");
            file.lock().expect("locks");
            file
        })
        .collect();

    let mut times: Vec<_> = (1..=20)
        .map(|number| time_hook(port, state.path(), number))
        .collect();
    times.sort_unstable();
    assert!(times[9] < HOOK_MAX, "{times:?}");
    assert_eq!(files(&spool, |name| name.ends_with(".record")).len(), 21);
    drop_one();
    assert_eq!(tally(&spool, "too_large"), 1, "locked");
    let drops = files(&spool, |name| name.ends_with(".too_large.dropped"));
    assert_eq!(drops.len(), 2, "the tally and a marker of its own");
}

#[test]
fn only_the_owner_can_read_what_a_hook_wrote() {
    let state = tempfile::tempdir().expect("tempdir");
    let port = free_port();
    let mut command = Command::new("bash");
    command
        .args(["-c", r#"umask 000; exec "$1" hook claude-code --port "$2""#])
        .args(["-", env!("CARGO_BIN_EXE_scry"), &port.to_string()])
        .env("XDG_STATE_HOME", state.path());
    run_silently(&mut command, b"{}");

    let mode = |path: &Path| {
        let permissions = std::fs::metadata(path).expect("exists").permissions();
        permissions.mode() & 0o777
    };
    let spool = spool_of(state.path(), port);
    assert_eq!(mode(&spool), 0o700);
    assert_eq!(mode(spool.parent().expect("a parent")), 0o700);
    let [record] = &files(&spool, |_| true)[..] else {
        panic!("one record");
    };
    assert_eq!(mode(record), 0o600);
}

/// A port nothing listens on now.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port")
        .port()
}

#[test]
fn a_hook_no_agent_takes_waits_in_the_spool_of_its_ports_agent() {
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port")
        .port();
    let state = tempfile::tempdir().expect("tempdir");
    let mut hook = scry_hook(
        &["hook", "claude-code", "--port", &port.to_string()],
        state.path(),
    )
    .stdin(Stdio::piped())
    .spawn()
    .expect("runs scry hook");
    hook.stdin
        .take()
        .expect("stdin is piped")
        .write_all(br#"{"hook_event_name":"Stop"}"#)
        .expect("writes the payload");
    let status = hook.wait().expect("scry hook ends");

    assert!(status.success(), "{status}");
    let spool = scry_agent::spool_dir(&state.path().join("scry"), port);
    let files: Vec<_> = std::fs::read_dir(&spool)
        .expect("the spool exists")
        .map(|entry| entry.expect("an entry").path())
        .collect();
    let [file] = files.as_slice() else {
        panic!("one spooled file: {files:?}");
    };
    let spooled = std::fs::read(file).expect("reads");
    assert!(spooled.ends_with(br#"{"hook_event_name":"Stop"}"#));
}

/// A harness on Node or Bun drops what it hasn't written of the payload once the hook ends.
#[test]
fn a_payload_written_slowly_to_a_hook_arrives_whole() {
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port")
        .port();
    let state = tempfile::tempdir().expect("tempdir");
    let mut hook = scry_hook(
        &["hook", "claude-code", "--port", &port.to_string()],
        state.path(),
    )
    .stdin(Stdio::piped())
    .spawn()
    .expect("runs scry hook");
    let payload = format!(r#"{{"tool_response":"{}"}}"#, "x".repeat(4 * 1024 * 1024));
    let mut stdin = hook.stdin.take().expect("stdin is piped");
    for part in payload.as_bytes().chunks(1024 * 1024) {
        if hook.try_wait().expect("asks for the hook's end").is_some() {
            break;
        }
        stdin.write_all(part).expect("writes a part");
        // test-wait: spread the payload over longer than a hook may wait for scry.
        std::thread::sleep(Duration::from_millis(40));
    }
    drop(stdin);
    let status = hook.wait().expect("scry hook ends");

    assert!(status.success(), "{status}");
    let spool = scry_agent::spool_dir(&state.path().join("scry"), port);
    let files: Vec<_> = std::fs::read_dir(&spool)
        .expect("the spool exists")
        .map(|entry| entry.expect("an entry").path())
        .collect();
    let [file] = files.as_slice() else {
        panic!("one spooled file: {files:?}");
    };
    let spooled = std::fs::read(file).expect("reads");
    assert!(
        spooled.ends_with(payload.as_bytes()),
        "{} of {} bytes",
        spooled.len(),
        payload.len()
    );
}

/// Runs one hook whose payload names `number`, and returns how long the harness would wait for it.
fn time_hook(port: u16, state_home: &std::path::Path, number: usize) -> Duration {
    #[expect(clippy::disallowed_methods, reason = "times the hook")]
    let started = Instant::now();
    let mut hook = scry_hook(
        &["hook", "claude-code", "--port", &port.to_string()],
        state_home,
    )
    .stdin(Stdio::piped())
    .spawn()
    .expect("runs scry hook");
    hook.stdin
        .take()
        .expect("stdin is piped")
        .write_all(format!(r#"{{"hook_event_name":"PostToolUse","number":{number}}}"#).as_bytes())
        .expect("writes the payload");
    let status = hook.wait().expect("scry hook ends");
    let elapsed = started.elapsed();
    assert!(status.success(), "{status}");
    elapsed
}

/// The numbers of the payloads in the spool of `port`'s agent.
fn spooled_numbers(install: &Install, port: u16) -> BTreeSet<usize> {
    std::fs::read_dir(scry_agent::spool_dir(&install.state_dir(), port))
        .into_iter()
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path()).ok())
        .filter_map(|file| {
            let (_, number) = file.rsplit_once(r#""number":"#)?;
            number.trim_end_matches('}').parse().ok()
        })
        .collect()
}

/// The longest a harness may wait for a hook.
const HOOK_MAX: Duration = Duration::from_millis(50);

/// A hundred hooks in each state scry can be in. All but the five slowest are held to the limit,
/// since the machine can pause any program for longer than a hook takes, and a hundred that missed
/// it, as on a busy machine, are timed again, up to twice. The slowest stays far below the 1.7 s a
/// hook once waited for a scry that hung.
#[test]
fn a_hundred_hooks_each_return_at_once_while_scry_runs_is_stopped_or_hangs_and_none_is_lost() {
    const HOOK_COUNT: usize = 100;
    let install = Install::new(SILENT_DOCKER);
    let held: [TcpListener; 5] =
        std::array::from_fn(|_| TcpListener::bind("127.0.0.1:0").expect("binds a loopback port"));
    let [grpc, http, port, server, admin] =
        held.map(|listener| listener.local_addr().expect("has an address").port());
    install.write_config(&format!(
        "[agent]\notlp_grpc_port = {grpc}\notlp_http_port = {http}\nhook_port = {port}\n\
         [server]\nport = {server}\nadmin_port = {admin}\n"
    ));
    let state_home = install.home.path().join("state");
    let sent = Cell::new(0);
    let time_hooks = |state: &str| {
        let mut measured = Vec::new();
        let is_in_time = (0..3).any(|_| {
            let first = sent.replace(sent.get() + HOOK_COUNT);
            let mut times: Vec<Duration> = (first..sent.get())
                .map(|number| time_hook(port, &state_home, number))
                .collect();
            times.sort_unstable();
            let [median, near_slowest, slowest] = [50, 95, 100].map(|rank| times[rank - 1]);
            measured.push(format!(
                "median {median:?}, 95th of 100 {near_slowest:?}, slowest {slowest:?}"
            ));
            near_slowest < HOOK_MAX && slowest < 10 * HOOK_MAX
        });
        assert!(is_in_time, "{state}: {measured:?}");
    };

    time_hooks("stopped");

    // Its agent takes hooks while `scry up` waits for Docker, and keeps them: no collector runs.
    let up = install
        .scry(&["up"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts scry up");
    let up = Running(up);
    wait_until("the agent takes hooks", || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    time_hooks("running");

    // A stopped process still has its connections taken, by the kernel, and never answers one.
    signal("STOP", &up.0);
    time_hooks("hanging");

    let sent: BTreeSet<usize> = (0..sent.get()).collect();
    wait_until("every hook is in the spool", || {
        spooled_numbers(&install, port) == sent
    });
}

/// A daemon that never answers, so `scry up` keeps waiting for it.
const SILENT_DOCKER: &str = r#"#!/bin/sh
echo "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?" >&2
exit 1
"#;

/// A `scry up` that ends when the test does, hanging or not.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        signal("CONT", &self.0);
        kill(&self.0.id().to_string());
        drop(self.0.wait());
    }
}

fn signal(name: &str, process: &Child) {
    let status = Command::new("kill")
        .args(["-s", name, &process.id().to_string()])
        .status()
        .expect("runs kill");
    assert!(status.success(), "kill -s {name}");
}
