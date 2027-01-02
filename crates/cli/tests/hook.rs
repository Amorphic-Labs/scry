//! `scry hook` exits 0 whatever it is given, so a hook never blocks or fails the harness, posts
//! its payload to the port it is given, and spools it for that port's agent when nothing answers.
//! Each run gets a temporary state folder, so no test writes into a real agent's spool.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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

#[test]
fn a_hook_posts_its_payload_to_the_port_it_is_given() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let port = listener.local_addr().expect("bound").port();
    let receiver = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accepts");
        let mut reader = BufReader::new(stream.try_clone().expect("clones"));
        let mut request_line = String::new();
        reader.read_line(&mut request_line).expect("reads");
        let mut length = 0;
        let mut received_at = None;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).expect("reads");
            if let Some(value) = line.strip_prefix("content-length: ") {
                length = value.trim().parse().expect("a length");
            }
            if let Some(value) = line.strip_prefix("scry-received-at: ") {
                received_at = value.trim().parse::<u64>().ok();
            }
            if line == "\r\n" {
                break;
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).expect("reads the body");
        let mut stream = stream;
        stream
            .write_all(b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n")
            .expect("answers");
        (request_line, received_at, body)
    });

    let state = tempfile::tempdir().expect("tempdir");
    let mut hook = scry_hook(
        &["hook", "claude-code", "--port", &port.to_string()],
        state.path(),
    )
    .env_remove("SCRY_WORKTREE")
    .stdin(Stdio::piped())
    .spawn()
    .expect("runs scry hook");
    hook.stdin
        .take()
        .expect("stdin is piped")
        .write_all(br#"{"hook_event_name":"Stop"}"#)
        .expect("writes the payload");
    let status = hook.wait().expect("scry hook ends");

    let (request_line, received_at, body) = receiver.join().expect("no panic");
    assert!(status.success(), "{status}");
    assert_eq!(request_line, "POST /v1/hooks/claude-code HTTP/1.1\r\n");
    assert!(received_at.is_some(), "a receive time in Unix nanoseconds");
    assert_eq!(body, br#"{"hook_event_name":"Stop"}"#);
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
