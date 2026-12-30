//! `scry hook` exits 0 whatever it is given, so a hook never blocks or fails the harness, posts
//! its payload to the port it is given, and spools it for that port's agent when nothing answers.
//! Each run gets a temporary state folder, so no test writes into a real agent's spool.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};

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
