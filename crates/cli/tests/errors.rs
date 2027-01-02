//! How every command reports a mistake, what it writes when nobody reads to the end, and where the
//! log of the `scry` that runs goes.

use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Child, Command, Output, Stdio};

#[path = "support/install.rs"]
mod install;
#[path = "support/process.rs"]
mod process;

use install::Install;
use process::{kill, wait_until};

/// A daemon that never answers, so `scry up` keeps waiting for it.
const SILENT_DOCKER: &str = r#"#!/bin/sh
echo "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?" >&2
exit 1
"#;

/// A `secrets.env` as `scry up` writes one.
const SECRETS: &str = "SCRY_CLICKHOUSE_PASSWORD=x\nSCRY_POSTGRES_PASSWORD=x\n\
    SCRY_CLICKHOUSE_READER_PASSWORD=x\nSCRY_CLICKHOUSE_FEATURE_PASSWORD=x\n\
    SCRY_POSTGRES_FEATURE_PASSWORD=x\nSCRY_SIGN_IN_KEY=x\n";

/// An install whose five own ports were free a moment ago.
fn install_on_free_ports() -> Install {
    let install = Install::new(SILENT_DOCKER);
    // Held together, so no two are the same.
    let held: [TcpListener; 5] =
        std::array::from_fn(|_| TcpListener::bind("127.0.0.1:0").expect("binds a loopback port"));
    let [grpc, http, hook, server, admin] =
        held.map(|listener| listener.local_addr().expect("has an address").port());
    install.write_config(&format!(
        "[agent]\notlp_grpc_port = {grpc}\notlp_http_port = {http}\nhook_port = {hook}\n\
         [server]\nport = {server}\nadmin_port = {admin}\n"
    ));
    install
}

/// The hook port [`install_on_free_ports`] gave `install`, by which `scry logs scry` finds the scry
/// that runs.
fn hook_port(install: &Install) -> u16 {
    let config = fs::read_to_string(install.home.path().join("config/scry/config.toml"))
        .expect("reads the config");
    config
        .lines()
        .find_map(|line| line.strip_prefix("hook_port = ")?.parse().ok())
        .expect("a hook port")
}

/// A `scry up` that waits for Docker, its log in the install's `up.log`, killed on drop.
struct Running(Child);

impl Running {
    /// A `scry up` whose standard error is `log`.
    fn logging_to(install: &Install, log: Stdio) -> Self {
        let up = install
            .scry(&["up"])
            .env_remove("RUST_LOG")
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("starts scry up");
        Self(up)
    }

    fn start(install: &Install) -> Self {
        let log_path = install.home.path().join("up.log");
        let log = File::create(&log_path).expect("creates the log");
        let running = Self::logging_to(install, log.into());
        wait_until("scry up waits for Docker", || {
            fs::read_to_string(&log_path).is_ok_and(|log| log.contains("waiting for docker"))
        });
        running
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        kill(&self.0.id().to_string());
        drop(self.0.wait());
    }
}

/// Runs `command` with an empty standard input and checks that it fails as every command does: on
/// standard error alone, with what went wrong, then what to do next, and no colour or backtrace.
fn assert_reported(mut command: Command, what: &str, next: &str) {
    let Output {
        status,
        stdout,
        stderr,
    } = command.stdin(Stdio::null()).output().expect("runs scry");
    let stderr = String::from_utf8(stderr).expect("text");
    assert!(!status.success(), "{command:?}: {stderr}");
    assert_eq!(String::from_utf8_lossy(&stdout), "", "{command:?}");
    let first = stderr.lines().next().unwrap_or_default();
    assert!(
        first.starts_with("error: ") && first.contains(what),
        "{command:?}: {stderr}"
    );
    let last = stderr.lines().last().unwrap_or_default();
    assert!(last.contains(next), "{command:?}: {stderr}");
    let typed = last.split('`').nth(1).expect("a command to type");
    if let Some(named) = typed.strip_prefix("scry ") {
        // Its subcommands alone, as its options and what it names may not exist here.
        let names = named
            .split(' ')
            .take_while(|word| !word.starts_with(['-', '<']));
        let help = Command::new(env!("CARGO_BIN_EXE_scry"))
            .args(names)
            .arg("--help")
            .output()
            .expect("runs scry");
        assert!(help.status.success(), "{typed}: {stderr}");
    }
    for never in ["\u{1b}", "panicked", "RUST_BACKTRACE"] {
        assert!(!stderr.contains(never), "{command:?}: {stderr}");
    }
}

#[test]
fn a_common_mistake_says_what_went_wrong_and_what_to_do_next() {
    let new = install_on_free_ports();
    for (args, what, next) in [
        (&["status", "--server-link"][..], "--server-link", "--help"),
        (&["stat"], "stat", "--help"),
        (&["open"], "cannot read the sign-in key", "`scry up`"),
        (&["backup"], "scry never started here", "`scry up`"),
        (
            &["restore", "20261109030836"],
            "holds no whole backup",
            "lists the backups",
        ),
        (
            &["down", "--delete-data"],
            "deletes",
            "`scry down --delete-data --yes`",
        ),
        (&["fingerprint"], "standard input was empty", "that way"),
        (
            &["--config", "/", "status"],
            "cannot read /",
            "`--config <file>`",
        ),
    ] {
        assert_reported(new.scry(args), what, next);
    }

    let misspelled = Install::new(SILENT_DOCKER);
    misspelled.write_config("[server]\nports = 4320\n");
    assert_reported(
        misspelled.scry(&["status"]),
        "cannot parse",
        "correct the file",
    );

    // Started once, and stopped since.
    let stopped = install_on_free_ports();
    fs::create_dir_all(stopped.state_dir()).expect("creates the state folder");
    fs::write(stopped.state_dir().join("secrets.env"), SECRETS).expect("writes secrets.env");
    let session = "0123456789abcdef0123456789abcdef";
    for args in [
        &["open"][..],
        &["harnesses"],
        &["purge", "session", session],
        &["replay", "--session", session],
    ] {
        assert_reported(
            stopped.scry(args),
            "cannot reach the server's port",
            "`scry up`",
        );
    }
}

#[test]
fn a_command_line_that_does_not_parse_is_reported_in_three_lines() {
    let install = Install::new(SILENT_DOCKER);
    for (args, report) in [
        (
            &["--config", "up", "status", "--server-link"][..],
            "error: unexpected argument '--server-link' found\n\
             why:   a similar argument exists: '--server-url'\n\
             next:  `scry status --help` shows how to run it\n",
        ),
        (
            &["status", "--server-link"][..],
            "error: unexpected argument '--server-link' found\n\
             why:   a similar argument exists: '--server-url'\n\
             next:  `scry status --help` shows how to run it\n",
        ),
        (
            &["stats"],
            "error: unrecognized subcommand 'stats'\n\
             why:   a similar subcommand exists: 'status'\n\
             next:  `scry --help` shows how to run it\n",
        ),
        (
            &["purge", "session"],
            "error: the following required arguments were not provided: <ID>\n\
             next:  `scry purge session --help` shows how to run it\n",
        ),
        (
            &["down", "--yes"],
            "error: the following required arguments were not provided: --delete-data\n\
             next:  `scry down --help` shows how to run it\n",
        ),
    ] {
        let output = install.scry(args).output().expect("runs scry");
        assert_eq!(String::from_utf8_lossy(&output.stderr), report, "{args:?}");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    // Help that was asked for stays Clap's own.
    let help = install.scry(&["status", "--help"]).output().expect("runs");
    assert!(help.status.success() && help.stderr.is_empty());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: scry status"));
}

#[test]
fn a_taken_port_names_its_number_and_the_next_command() {
    let install = install_on_free_ports();
    let port = hook_port(&install);
    let _held = TcpListener::bind(("127.0.0.1", port)).expect("holds the hook port");
    assert_reported(
        install.scry(&["up"]),
        &format!("port {port}, "),
        "run `scry up` again",
    );
}

#[test]
fn a_folder_this_user_may_not_enter_is_named_with_the_command_that_shows_why() {
    let install = install_on_free_ports();
    let state = install.state_dir();
    let config = install.home.path().join("config/scry");
    fs::create_dir_all(&state).expect("creates the state folder");
    fs::write(state.join("secrets.env"), SECRETS).expect("writes secrets.env");
    for (folder, args, what) in [
        (&state, &["open"][..], "cannot read the sign-in key"),
        (&state, &["up"], "cannot read "),
        (&config, &["status"], "cannot read "),
    ] {
        let mode = |mode| {
            fs::set_permissions(folder, fs::Permissions::from_mode(mode)).expect("sets the mode");
        };
        mode(0o000);
        let refused = fs::read_dir(folder).is_err();
        let next = format!("`ls -ld {}` shows who may use it", folder.display());
        let reported =
            std::panic::catch_unwind(|| assert_reported(install.scry(args), what, &next));
        // Before the test can fail, so that the temporary folder can be removed.
        mode(0o700);
        assert!(refused, "root enters every folder: run the tests as a user");
        reported.expect("the report names the folder");
    }
}

/// Answers every request on `listener` with the status line and problem `answer` gives its path.
fn refuse_everything(listener: TcpListener, answer: fn(&str) -> (&'static str, &'static str)) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.expect("accepts");
            let mut request = [0; 4096];
            let length = stream.read(&mut request).expect("reads the request");
            let request = String::from_utf8_lossy(&request[..length]);
            let (status, problem) = answer(request.split(' ').nth(1).unwrap_or_default());
            write!(stream, "HTTP/1.1 {status}\r\n\r\n{problem}").expect("answers");
        }
    });
}

#[test]
fn a_refusal_says_what_to_do_about_what_was_asked() {
    let install = Install::new(SILENT_DOCKER);
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds a loopback port");
    let port = listener.local_addr().expect("has an address").port();
    install.write_config(&format!("[server]\nport = {port}\nadmin_port = {port}\n"));
    fs::create_dir_all(install.state_dir()).expect("creates the state folder");
    fs::write(install.state_dir().join("secrets.env"), SECRETS).expect("writes secrets.env");
    refuse_everything(listener, |path| match path {
        "/api/v0/harnesses" => ("401 Unauthorized", r#"{"title":"Signed out"}"#),
        _ => (
            "404 Not Found",
            r#"{"title":"Not found","detail":"the session index holds no record of it"}"#,
        ),
    });
    let session = "0123456789abcdef0123456789abcdef";
    for (args, what, next) in [
        (
            &["purge", "session", session][..],
            "the session index holds no record of it",
            "copy the session's id",
        ),
        (
            &["replay", "--session", session],
            "the session index holds no record of it",
            "copy the session's id",
        ),
        (
            &["replay", "--owner", "codexx"],
            "refused the replay",
            "`scry harnesses`",
        ),
        (&["harnesses"], "Signed out", "`--config`"),
        (
            &["purge", "session", "0197"],
            "the session index holds no record of it",
            "copy the session's id",
        ),
        (
            &["replay", "--session", "0197"],
            "the session index holds no record of it",
            "copy the session's id",
        ),
    ] {
        assert_reported(install.scry(args), what, next);
    }
}

#[test]
fn output_a_full_disk_refuses_is_the_commands_failure() {
    let install = Install::new(SILENT_DOCKER);
    let full = File::options()
        .write(true)
        .open("/dev/full")
        .expect("Linux's full device");
    let mut command = install.scry(&["status", "--server-url"]);
    command.stdout(full);
    assert_reported(
        command,
        "cannot write to standard output",
        "free some space",
    );
}

#[test]
fn a_full_disk_also_stops_a_local_report_or_comparison() {
    let install = Install::new(SILENT_DOCKER);
    for args in [&["report", "--json"][..], &["verify", "--files"]] {
        let mut command = install.scry(args);
        command
            .env_clear()
            .env("HOME", install.home.path())
            .env("TZ", "UTC");
        command.stdout(File::options().write(true).open("/dev/full").unwrap());
        let output = command.output().expect("runs scry");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(
            stderr
                .lines()
                .any(|line| line == "error: cannot write to standard output"),
            "{stderr}"
        );
        assert!(
            stderr
                .lines()
                .last()
                .unwrap()
                .starts_with("next:  free some space"),
            "{stderr}"
        );
    }
}

#[test]
fn the_logs_command_says_where_a_log_it_cannot_show_goes() {
    for (log, goes) in [
        (Stdio::piped(), "into a pipe"),
        (Stdio::null(), "to `/dev/null`"),
    ] {
        let install = install_on_free_ports();
        let _running = Running::logging_to(&install, log);
        let port = hook_port(&install);
        wait_until("scry holds its hook port", || {
            TcpStream::connect(("127.0.0.1", port)).is_ok()
        });
        assert_reported(
            install.scry(&["logs", "scry"]),
            goes,
            "`scry service install`",
        );
    }
}

#[test]
fn a_second_copy_names_the_first_and_the_logs_command_shows_the_first_ones_log() {
    let install = install_on_free_ports();
    let _running = Running::start(&install);

    assert_reported(
        install.scry(&["up"]),
        "scry already runs",
        "`scry down` stops it",
    );

    let logs = install
        .scry(&["logs", "scry"])
        .output()
        .expect("runs scry logs");
    let logged = String::from_utf8(logs.stdout).expect("text");
    assert!(logs.status.success(), "{logged}");
    assert!(logged.contains("waiting for docker"), "{logged}");
    assert!(
        !logged.contains('\u{1b}'),
        "a file holds no colour: {logged}"
    );
    assert!(!logged.contains("DEBUG"), "{logged}");
}

#[test]
fn output_nobody_reads_to_its_end_is_no_failure() {
    let install = install_on_free_ports();
    let _running = Running::start(&install);
    for args in [&["status", "--server-url"][..], &["logs", "scry"]] {
        // The pipe's reader is gone before the command starts.
        let (reader, writer) = std::io::pipe().expect("a pipe");
        drop(reader);
        let output = install
            .scry(args)
            .stdout(writer)
            .stderr(Stdio::piped())
            .output()
            .expect("runs scry");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "", "{args:?}");
        assert!(output.status.success(), "{args:?}: {}", output.status);
    }
}
