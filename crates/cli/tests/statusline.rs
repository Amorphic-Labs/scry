//! `scry statusline` prints a line in time and exits 0 whatever its config, the server and its
//! input are, hands the quota on its input to the agent, and edits only the settings it is given.

#[path = "support/install.rs"]
mod install;

use std::fs;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use install::Install;

/// Longer than the command waits for a server, and than a loaded machine takes to run it.
const SOON: Duration = Duration::from_secs(5);

const KEYS: &str = "SCRY_CLICKHOUSE_PASSWORD=a\nSCRY_POSTGRES_PASSWORD=a\n\
                    SCRY_CLICKHOUSE_READER_PASSWORD=a\nSCRY_CLICKHOUSE_FEATURE_PASSWORD=a\n\
                    SCRY_POSTGRES_FEATURE_PASSWORD=a\nSCRY_SIGN_IN_KEY=a\n";

/// An install that never started, whose Claude Code folder is its own.
fn install(config: &str) -> Install {
    let install = Install::new("#!/bin/sh\nexit 1\n");
    install.write_config(config);
    let state = install.home.path().join("state/scry");
    fs::create_dir_all(&state).expect("creates the state folder");
    fs::write(state.join("secrets.env"), KEYS).expect("writes the keys");
    fs::create_dir(install.home.path().join("claude")).expect("creates Claude Code's folder");
    install
}

fn statusline(install: &Install, args: &[&str]) -> Command {
    let mut command = install.scry(&[&["statusline"], args].concat());
    command
        .env("HOME", install.home.path())
        .env("CLAUDE_CONFIG_DIR", install.home.path().join("claude"))
        .env_remove("COLUMNS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn run(mut command: Command, input: &str) -> Output {
    #[expect(clippy::disallowed_methods, reason = "times the command")]
    let started = Instant::now();
    let mut child = command.spawn().expect("runs scry");
    let mut stdin = child.stdin.take().expect("piped");
    // A command that reads no input may be gone.
    let _ = stdin.write_all(input.as_bytes());
    drop(stdin);
    let output = child.wait_with_output().expect("ends");
    assert!(started.elapsed() < SOON, "{:?}", started.elapsed());
    output
}

fn printed(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).expect("UTF-8")
}

/// A port's listener and a config that names it as the server's.
fn server() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let port = listener.local_addr().expect("bound").port();
    (listener, format!("[server]\nport = {port}\n"))
}

/// A config that names a port nothing listens on.
fn down() -> String {
    server().1
}

#[test]
fn a_line_comes_without_an_error_whatever_is_broken() {
    let (silent, never_answers) = server();
    for (config, line) in [
        (&*down(), "scry isn't running"),
        ("[server\nport = ", "scry isn't running"),
        // Connections wait in its queue, and none is answered.
        (&*never_answers, "scry isn't ready"),
    ] {
        let install = install(config);
        for (args, input) in [
            (&[][..], ""),
            (&["--format", "claude-code"][..], "not JSON"),
        ] {
            let output = run(statusline(&install, args), input);
            assert!(output.status.success(), "{}", output.status);
            assert_eq!(printed(&output), format!("{line}\n"), "{config}");
            assert!(output.stderr.is_empty(), "{output:?}");
        }
        let output = run(statusline(&install, &["--exit-code"]), "");
        assert_eq!(output.status.code(), Some(3), "{config}");
    }
    drop(silent);
}

// An input nobody ends, as a program that starts the line wrong leaves it, holds nothing up.
#[test]
fn an_open_input_holds_nothing_up() {
    let install = install(&down());
    #[expect(clippy::disallowed_methods, reason = "times the command")]
    let started = Instant::now();
    let mut child = statusline(&install, &["--format", "claude-code"])
        .spawn()
        .expect("runs scry");
    let stdin = child.stdin.take();
    assert!(child.wait().expect("ends").success());
    assert!(started.elapsed() < SOON, "{:?}", started.elapsed());
    drop(stdin);
}

#[test]
fn the_quota_claude_code_hands_over_reaches_the_agent_once_it_is_news() {
    let (answering, server_config) = server();
    let agent = TcpListener::bind("127.0.0.1:0").expect("binds");
    let hook_port = agent.local_addr().expect("bound").port();
    let install = install(&format!(
        "{server_config}[agent]\nhook_port = {hook_port}\n"
    ));
    let account = r#"{"oauthAccount": {"accountUuid": "a-1"}}"#;
    fs::write(install.home.path().join("claude/.claude.json"), account).expect("writes");

    // The server knows 30% of a window that resets in 2100.
    std::thread::spawn(move || {
        for stream in answering.incoming() {
            let mut stream = stream.expect("accepts");
            let mut request = [0; 4_096];
            let length = stream.read(&mut request).expect("reads");
            let request = String::from_utf8_lossy(&request[..length]);
            assert!(request.starts_with("GET /api/v0/status-line?"), "{request}");
            let answer = r#"{"waiting":null,"unseen_approvals":0,"today":null,"quota":[{"harness":"claude-code","account":"a-1","email":null,"window":"five_hour","used_percent":30,"resets_at":"2100-01-01T00:00:00Z","fetched_at":"2026-03-04T19:59:00Z"}]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\n\r\n{answer}").expect("answers");
        }
    });
    let (posted, posts) = mpsc::channel();
    let has_posted = install.home.path().join("posted");
    let told = has_posted.clone();
    std::thread::spawn(move || {
        for stream in agent.incoming() {
            let mut stream = stream.expect("accepts");
            let mut text = String::new();
            while !text.ends_with("}}}") {
                let mut part = [0; 4_096];
                let length = stream.read(&mut part).expect("reads");
                text.push_str(&String::from_utf8_lossy(&part[..length]));
            }
            stream
                .write_all(b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n")
                .expect("answers");
            fs::write(&told, "").expect("writes");
            posted.send(text).expect("the test listens");
        }
    });

    let handed = |used| {
        format!(
            r#"{{"session_id":"s-1","cwd":"/work/demo","rate_limits":{{"five_hour":{{"used_percentage":{used},"resets_at":4102444800}},"seven_day":{{"used_percentage":12,"resets_at":1}}}}}}"#
        )
    };
    // Outside Claude Code's format, the input belongs only to the person's command.
    let plain = run(statusline(&install, &["--after", "cat"]), &handed(80.));
    assert!(printed(&plain).starts_with(&handed(80.)));
    assert!(printed(&plain).contains("5-hour 70% left"), "{plain:?}");

    // The person's own command ends only after the post, so neither waits for the other.
    let after = format!(
        "for i in $(seq 300); do [ -e '{}' ] && echo mine && exit; sleep 0.01; done",
        has_posted.display()
    );
    let line = |used| {
        let mut command = statusline(&install, &["--format", "claude-code"]);
        if used > 40. {
            command.args(["--after", &after]);
        }
        printed(&run(command, &handed(used))).to_owned()
    };
    // The first is no news, so only the second is posted.
    line(30.7);
    let shown = line(41.5);
    let post = posts.recv_timeout(SOON).expect("a post");
    assert!(post.starts_with("POST /v1/hooks/claude-code "), "{post}");
    assert!(
        post.ends_with(
            r#"{"hook_event_name":"StatusLine","session_id":"s-1","account_uuid":"a-1","rate_limits":{"five_hour":{"resets_at":4102444800,"used_percentage":41.5}}}"#
        ),
        "{post}"
    );
    assert!(posts.try_recv().is_err());
    assert!(shown.starts_with("mine\n"), "{shown}");
    assert!(shown.contains("5-hour 59% left\n"), "{shown}");
}

#[test]
fn install_keeps_the_status_line_there_is_and_uninstall_gives_it_back() {
    let install = install(&down());
    let settings = install.home.path().join("claude/settings.json");
    let before = "{\n  \"statusLine\": {\"type\": \"command\", \"command\": \"printf mine\"}\n}";
    fs::write(&settings, before).expect("writes");

    let output = run(statusline(&install, &["install"]), "");
    assert!(output.status.success(), "{output:?}");
    let text = fs::read_to_string(&settings).expect("reads");
    let text: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    let command = text["statusLine"]["command"].as_str().expect("a command");
    let shown = Command::new("sh")
        .args(["-c", command])
        .env("HOME", install.home.path())
        .env("XDG_STATE_HOME", install.home.path().join("state"))
        .env("XDG_CONFIG_HOME", install.home.path().join("config"))
        .env_remove("SCRY_CONFIG")
        .env_remove("SCRY_WORKTREE")
        .stdin(Stdio::null())
        .output()
        .expect("runs");
    assert!(printed(&shown).starts_with("mine\n"), "{shown:?}");

    let output = run(statusline(&install, &["uninstall"]), "");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read_to_string(&settings).expect("reads"), before);
}
