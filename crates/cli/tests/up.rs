//! The install's `scry up` against a fake `docker`: it starts its own stores with compose.

use std::fmt::Write as _;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Stdio};

#[path = "support/install.rs"]
mod install;
#[path = "support/process.rs"]
mod process;

use install::Install;
use process::{kill, wait_until};

/// A daemon that runs no containers and logs each command. Its `compose up` records its PID and
/// hangs, as one waiting for the stores' health checks does.
const FAKE_DOCKER: &str = r#"#!/bin/sh
echo "$*" >> "$FAKE_DOCKER_LOG"
case "$*" in
version) echo 27.0.0 ;;
compose*" up --detach"*) echo $$ > "$FAKE_DOCKER_PID"; exec sleep 60 ;;
esac
"#;

/// A daemon that never answers, as one still starting does.
const UNREACHABLE_DOCKER: &str = r#"#!/bin/sh
echo "Cannot connect to the Docker daemon at unix:///var/run/docker.sock" >&2
exit 1
"#;

/// A daemon that runs no containers, with a Compose too old for compose.yaml.
const OLD_COMPOSE_DOCKER: &str = r#"#!/bin/sh
echo "$*" >> "$FAKE_DOCKER_LOG"
case "$*" in
version*) echo 27.0.0 ;;
"compose version --short") echo 2.20.3 ;;
esac
"#;

/// Every port `config.toml` sets: the ones `up` checks before it starts anything, and the stores',
/// so an `up` that gets past compose reaches no real store.
const PORT_KEYS: [&str; 10] = [
    "agent.otlp_grpc_port",
    "agent.otlp_http_port",
    "agent.hook_port",
    "server.port",
    "server.admin_port",
    "collector.otlp_grpc_port",
    "collector.health_port",
    "stores.clickhouse_http_port",
    "stores.clickhouse_native_port",
    "stores.postgres_port",
];

/// A config whose every port is free, so `up` gets past its port check on a machine that runs
/// scry.
fn free_ports_config() -> String {
    let listeners = PORT_KEYS.map(|_| TcpListener::bind("127.0.0.1:0").expect("binds a port"));
    let mut config = String::new();
    for (key, listener) in PORT_KEYS.iter().zip(&listeners) {
        let port = listener.local_addr().expect("has an address").port();
        writeln!(config, "{key} = {port}").expect("writes to a string");
    }
    config
}

/// `scry up` and the fake compose it starts, killed when dropped, so a failing test leaves
/// neither running.
struct Running<'a> {
    up: Child,
    compose_pid_file: &'a Path,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        // `up` may have ended already. A compose that wrote its PID still sleeps out its minute.
        drop(self.up.kill());
        drop(self.up.wait());
        if let Ok(pid) = fs::read_to_string(self.compose_pid_file) {
            kill(&pid);
        }
    }
}

#[test]
fn up_starts_the_install_stores_with_compose() {
    let install = Install::new(FAKE_DOCKER);
    install.write_config(&free_ports_config());
    let log = install.home.path().join("docker.log");
    let compose_pid_file = install.home.path().join("docker.pid");

    let up = install
        .scry(&["up"])
        .env("FAKE_DOCKER_LOG", &log)
        .env("FAKE_DOCKER_PID", &compose_pid_file)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts scry up");
    let _running = Running {
        up,
        compose_pid_file: &compose_pid_file,
    };
    // `echo` writes the PID in one call, so a non-empty file holds all of it.
    wait_until("compose up runs", || {
        fs::read_to_string(&compose_pid_file).is_ok_and(|pid| !pid.trim().is_empty())
    });
    let logged = fs::read_to_string(&log).expect("reads the log");
    assert!(
        logged.contains("up --detach --wait clickhouse postgres"),
        "up starts both stores: {logged}"
    );
    assert!(
        install.state_dir().join("down.lock").exists(),
        "up waits out any down before it starts the stores"
    );
}

#[test]
fn up_refuses_the_stores_of_a_restore_that_didnt_finish() {
    let install = Install::new(FAKE_DOCKER);
    install.write_config(&free_ports_config());
    fs::create_dir_all(install.state_dir()).expect("creates the state folder");
    fs::write(install.state_dir().join("restoring"), "").expect("writes the restore's mark");
    let log = install.home.path().join("docker.log");

    let output = install
        .scry(&["up"])
        .env("FAKE_DOCKER_LOG", &log)
        .env("FAKE_DOCKER_PID", install.home.path().join("docker.pid"))
        .output()
        .expect("runs scry up");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("scry restore"), "{stderr}");
    assert!(!log.exists(), "up ran no docker command");
}

#[test]
fn up_refuses_an_old_compose_before_it_starts_anything() {
    let install = Install::new(OLD_COMPOSE_DOCKER);
    install.write_config(&free_ports_config());
    let log = install.home.path().join("docker.log");
    let up = install
        .scry(&["up"])
        .env("FAKE_DOCKER_LOG", &log)
        .output()
        .expect("runs scry up");
    let stderr = String::from_utf8_lossy(&up.stderr);
    assert!(!up.status.success(), "{stderr}");
    assert!(
        stderr.contains("this machine has Docker Compose 2.20.3: scry needs"),
        "{stderr}"
    );
    let commands = fs::read_to_string(&log).expect("reads the fake docker's log");
    assert!(!commands.contains(" up "), "{commands}");
}

#[test]
fn the_receivers_answer_while_up_waits_for_docker() {
    let install = Install::new(UNREACHABLE_DOCKER);
    let config = free_ports_config();
    install.write_config(&config);
    let otlp_http_port: u16 = config
        .lines()
        .find_map(|line| line.strip_prefix("agent.otlp_http_port = "))
        .expect("sets the port")
        .parse()
        .expect("a port");

    let up = install
        .scry(&["up"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts scry up");
    let _running = Running {
        up,
        compose_pid_file: &install.home.path().join("docker.pid"),
    };
    wait_until("the OTLP/HTTP receiver answers 200", || {
        logs_status_line(otlp_http_port).is_some_and(|line| line.contains(" 200 "))
    });

    let status = install.scry(&["status"]).output().expect("runs scry");
    let report = String::from_utf8_lossy(&status.stdout);
    assert!(report.contains("\nagent       healthy\n"), "{report}");
}

/// The status line of the answer to an empty OTLP/HTTP logs export on `port`, or `None` while
/// nothing answers.
fn logs_status_line(port: u16) -> Option<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    let request = "POST /v1/logs HTTP/1.1\r\nHost: 127.0.0.1\r\n\
                   Content-Type: application/x-protobuf\r\nContent-Length: 0\r\n\
                   Connection: close\r\n\r\n";
    stream.write_all(request.as_bytes()).ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    answer.lines().next().map(str::to_owned)
}
