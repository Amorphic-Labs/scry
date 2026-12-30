//! What `scry up` and `scry status` report against a fake `docker` when something is wrong: a
//! port another process holds, or a Docker daemon that isn't reachable.

use std::fs;
use std::net::TcpListener;
use std::process::Output;

#[path = "support/install.rs"]
mod install;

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
