//! What `scry up` and `scry status` report against a fake `docker` when something is wrong: a
//! port another process holds, or a Docker daemon that isn't reachable.

use std::fs;
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::process::{Command, Output, Stdio};

#[path = "support/install.rs"]
mod install;
#[path = "support/process.rs"]
#[expect(dead_code, reason = "these tests only need the install's state folder")]
mod process;

use install::Install;

/// A daemon that answers and runs no containers. Any other command fails, so `scry up` must stop
/// at its port check before it starts anything.
const EMPTY_DOCKER: &str = r#"#!/bin/sh
case "$1" in
version) echo 27.0.0 ;;
ps) ;;
*) echo "fake docker: unexpected docker $*" >&2; exit 99 ;;
esac
"#;

/// A daemon that is stopped, as the docker CLI reports it.
const STOPPED_DOCKER: &str = r#"#!/bin/sh
echo "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?" >&2
exit 1
"#;

/// `scry <args>` in an install with `docker` and `config` as its config.toml.
fn run_scry(docker: &str, config: &str, args: &[&str]) -> Output {
    let install = Install::new(docker);
    install.write_config(config);
    install.scry(args).output().expect("runs scry")
}

/// A loopback listener the test holds until it drops, and its port.
fn hold_port() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds a loopback port");
    let port = listener.local_addr().expect("has an address").port();
    (listener, port)
}

#[test]
fn up_names_the_process_that_holds_a_busy_port() {
    // The agent's OTLP/gRPC port is the first `scry up` checks.
    let (_held, port) = hold_port();
    let up = run_scry(
        EMPTY_DOCKER,
        &format!("[agent]\notlp_grpc_port = {port}\n"),
        &["up"],
    );
    let stderr = String::from_utf8_lossy(&up.stderr);
    assert!(!up.status.success(), "{stderr}");
    let comm = fs::read_to_string("/proc/self/comm").expect("reads its own comm");
    let expected = format!(
        "port {port}, the agent's OTLP/gRPC port, is held by {} (pid {}): stop it",
        comm.trim_end(),
        std::process::id()
    );
    assert!(stderr.contains(&expected), "{stderr}");
}

#[test]
fn status_explains_a_stop_for_unknown_deletions_until_confirmation() {
    let install = Install::new(EMPTY_DOCKER);
    let (server, port) = hold_port();
    let (hook, hook_port) = hold_port();
    install.write_config(&format!(
        "server.port = {port}\nagent.hook_port = {hook_port}\n"
    ));
    drop((server, hook));
    let state = install.state_dir();
    fs::create_dir_all(&state).expect("creates the state folder");
    fs::write(
        state.join("unknown-deletions.json"),
        r#"{"restored":null,"answer":"open"}"#,
    )
    .expect("asks");
    let status = || {
        let output = install.scry(&["status"]).output().expect("reads status");
        assert!(!output.status.success());
        String::from_utf8(output.stdout).expect("text")
    };
    let before = status();
    assert!(
        before.contains("deleted-sessions.jsonl") && before.contains("scry purge confirm-list"),
        "{before}"
    );
    let confirm = install
        .scry(&["purge", "confirm-list"])
        .stdin(Stdio::null())
        .output()
        .expect("asks");
    assert!(!confirm.status.success(), "nobody can be asked");
    let said = String::from_utf8_lossy(&confirm.stdout);
    assert!(said.contains("names no session"), "{said}");
    assert!(status().contains("scry purge confirm-list"));
    let confirm = install
        .scry(&["purge", "confirm-list", "--yes"])
        .output()
        .expect("confirms");
    assert!(confirm.status.success());
    assert!(!status().contains("scry purge confirm-list"));
}

#[test]
fn status_reports_the_containers_down_and_fails_when_docker_is_unreachable() {
    // This test holds the agent's port, and the server's, which never answers HTTP. The hook port
    // is set too, so an install on this machine can't answer.
    let (_agent, agent) = hold_port();
    let (hook, hook_port) = hold_port();
    drop(hook);
    let (_server, server) = hold_port();
    let status = run_scry(
        STOPPED_DOCKER,
        &format!(
            "[agent]\notlp_grpc_port = {agent}\nhook_port = {hook_port}\n\
             [server]\nport = {server}\n"
        ),
        &["status"],
    );
    assert!(
        !status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let comm = fs::read_to_string("/proc/self/comm").expect("reads its own comm");
    let holder = format!("{} (pid {})", comm.trim_end(), std::process::id());
    assert_eq!(
        String::from_utf8_lossy(&status.stdout),
        format!(
            "build       not stamped (built without just build-release)\n\
             clickhouse  down (Docker isn't reachable)\n\
             postgres    down (Docker isn't reachable)\n\
             collector   down (Docker isn't reachable)\n\
             agent       not running; port {agent} is held by {holder}\n\
             server      not running\n\
             disk        unknown\n\
             backups     0.0 GiB in 0 backups\n\
             alerts      unknown, since the server isn't healthy\n"
        )
    );
}

#[test]
fn status_tells_how_many_hooks_wait_while_scry_is_stopped_and_how_many_were_dropped() {
    let install = Install::new(STOPPED_DOCKER);
    let (hook, port) = hold_port();
    drop(hook);
    install.write_config(&format!("[agent]\nhook_port = {port}\n"));
    let spool = scry_agent::spool_dir(&install.home.path().join("state/scry"), port);
    scry_agent::mark_too_large(&spool);
    for id in 1..=2 {
        fs::write(spool.join(format!("{id:020}-{id}.2.record")), b"{}").expect("a hook's file");
    }

    let status = install.scry(&["status"]).output().expect("runs scry");

    let report = String::from_utf8(status.stdout).expect("UTF-8");
    let hooks = report.lines().last().expect("a line");
    let expected = "hooks       2 wait for scry; 1 dropped since 20";
    assert!(hooks.starts_with(expected), "{report}");
}

// A paused or stuck scry still has its ports, and systemd's file descriptor store keeps the OTLP
// ones while scry's service restarts, so neither is a program that keeps scry from starting.
#[test]
fn status_names_only_another_program_as_a_ports_holder() {
    let install = Install::new(STOPPED_DOCKER);
    let [(grpc, grpc_port), (http, http_port), (hook, hook_port)] = [(); 3].map(|()| hold_port());
    drop((grpc, http));
    let ports = [
        ("otlp_grpc_port", grpc_port),
        ("otlp_http_port", http_port),
        ("hook_port", hook_port),
    ];
    // The agent's health while a program named `comm` holds the port `key` sets and systemd keeps
    // `stored_count` listeners for scry's service, and what it is when that names the program.
    let agent_health = |comm: &str, key: &str, stored_count: u8| {
        // The program has the listener as its stdout, and ends when its stdin closes.
        let (listener, held_port) = hold_port();
        let mut program = Command::new(install.write_program(comm, "#!/bin/sh\nread -r _\n"))
            .stdin(Stdio::piped())
            .stdout(OwnedFd::from(listener))
            .spawn()
            .expect("starts the program");
        install.write_program(
            "systemctl",
            &format!(
                "#!/bin/sh\n\
                 case \"$*\" in\n\
                 '--user show scry.service --property=NFileDescriptorStore --value') \
                 echo {stored_count} ;;\n\
                 esac\n"
            ),
        );
        let settings = ports.map(|(name, port)| {
            let port = if name == key { held_port } else { port };
            format!("{name} = {port}\n")
        });
        install.write_config(&format!("[agent]\n{}", settings.concat()));
        let status = install.scry(&["status"]).output().expect("runs scry");
        let held = format!(
            "not running; port {held_port} is held by {comm} (pid {})",
            program.id()
        );
        drop(program.stdin.take());
        program.wait().expect("the program ends");
        let report = String::from_utf8(status.stdout).expect("UTF-8");
        let health = report
            .lines()
            .find_map(|line| line.strip_prefix("agent "))
            .expect("reports the agent");
        (health.trim_start().to_owned(), held)
    };

    // This test holds the hook port, so that is what blocks the restart.
    let (health, _) = agent_health("systemd", "otlp_grpc_port", 2);
    let blocked = format!("not running; port {hook_port} is held by ");
    assert!(health.starts_with(&blocked), "{health}");
    drop(hook);

    let (health, _) = agent_health("systemd", "otlp_grpc_port", 2);
    assert_eq!(health, "not running");
    let (health, _) = agent_health("scry", "otlp_grpc_port", 2);
    assert_eq!(health, "unhealthy");
    // Without kept listeners, on the hook port, which systemd never keeps, or under another name.
    for (comm, key, stored_count) in [
        ("systemd", "otlp_grpc_port", 0),
        ("systemd", "hook_port", 2),
        ("nc", "otlp_grpc_port", 2),
    ] {
        let (health, held) = agent_health(comm, key, stored_count);
        assert_eq!(health, held);
    }
}
