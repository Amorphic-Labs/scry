//! `scry down` against a fake `docker`: a supervising `scry up` holds off restarts only while a
//! down or its `compose down` runs, or after one finished, so a down that fails or is killed
//! leaves nothing stale.

use std::fs::{self, File, TryLockError};
use std::process::{Child, ExitStatus, Stdio};
use std::thread;
use std::time::Duration;

#[path = "support/install.rs"]
#[expect(dead_code, reason = "these tests write no config.toml")]
mod install;
#[path = "support/process.rs"]
mod process;

use install::Install;
use process::{kill, wait_until};

/// A `docker` that records its PID, then fails, hangs or succeeds as `FAKE_DOCKER` says.
const FAKE_DOCKER: &str = r#"#!/bin/sh
echo $$ > "$FAKE_DOCKER_PID"
case "$FAKE_DOCKER" in
fail) exit 1 ;;
hang) exec sleep 60 ;;
*) exit 0 ;;
esac
"#;

impl Install {
    fn down(&self, docker: &str, args: &[&str]) -> Child {
        self.scry(&["down"])
            .args(args)
            .env("FAKE_DOCKER", docker)
            .env("FAKE_DOCKER_PID", self.home.path().join("docker.pid"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("starts scry down")
    }

    fn down_to_end(&self, docker: &str, args: &[&str]) -> ExitStatus {
        self.down(docker, args).wait().expect("scry down ends")
    }

    /// Whether a down holds the lock, read as supervision reads it.
    fn is_locked(&self) -> bool {
        let Ok(lock) = File::open(self.state_dir().join("down.lock")) else {
            return false;
        };
        match lock.try_lock_shared() {
            Ok(()) => false,
            Err(TryLockError::WouldBlock) => true,
            Err(TryLockError::Error(e)) => panic!("cannot read the lock: {e}"),
        }
    }

    fn is_marked(&self) -> bool {
        self.state_dir().join("down").exists()
    }
}

#[test]
fn a_down_whose_compose_fails_leaves_nothing() {
    let install = Install::new(FAKE_DOCKER);
    assert!(!install.down_to_end("fail", &[]).success());
    assert!(!install.is_marked());
    assert!(!install.is_locked());
}

#[test]
fn a_down_killed_mid_compose_leaves_nothing() {
    let install = Install::new(FAKE_DOCKER);
    let docker_pid = install.home.path().join("docker.pid");
    let mut down = install.down("hang", &[]);
    // `echo` writes the PID in one call, so a non-empty file holds all of it.
    wait_until("compose down runs", || {
        fs::read_to_string(&docker_pid).is_ok_and(|pid| !pid.trim().is_empty())
    });
    assert!(install.is_locked());
    down.kill().expect("kills scry down");
    down.wait().expect("reaps scry down");
    // Its `compose down` goes on, still holding the lock, so supervision restarts nothing yet.
    assert!(install.is_locked());
    kill(&fs::read_to_string(&docker_pid).expect("reads the PID"));
    // The kernel releases the lock with the last process holding it; no mark was written.
    wait_until("compose down ends", || !install.is_locked());
    assert!(!install.is_marked());
}

#[test]
fn a_finished_down_leaves_its_mark_for_supervision() {
    let install = Install::new(FAKE_DOCKER);
    assert!(install.down_to_end("ok", &[]).success());
    assert!(install.is_marked());
    assert!(!install.is_locked());
}

#[test]
fn a_down_waits_for_the_up_it_stops() {
    let install = Install::new(FAKE_DOCKER);
    fs::create_dir_all(install.state_dir()).expect("creates the state folder");
    let up = File::create(install.state_dir().join("up.lock")).expect("creates up's lock");
    up.lock_shared().expect("locks as a running up");
    let mut down = install.down("ok", &[]);
    wait_until("down marks the containers removed", || install.is_marked());
    // test-wait: verify the process stays alive while up holds its lock.
    thread::sleep(Duration::from_millis(300));
    assert!(down.try_wait().expect("reads").is_none(), "up still runs");
    drop(up);
    assert!(down.wait().expect("scry down ends").success());
}

#[test]
fn deleting_the_data_deletes_the_agents_cursors_before_the_teardown() {
    let install = Install::new(FAKE_DOCKER);
    let agent = install.state_dir().join("agent");
    fs::create_dir_all(&agent).expect("creates the agent's state folder");
    fs::write(agent.join("agent-cursors.json"), "[]").expect("writes the cursors");
    assert!(install.down_to_end("ok", &[]).success());
    assert!(
        agent.exists(),
        "a down that keeps the data keeps the cursors"
    );
    assert!(
        !install
            .down_to_end("fail", &["--delete-data", "--yes"])
            .success()
    );
    assert!(
        !agent.exists(),
        "a teardown that failed partway left cursors past what it deleted"
    );
}

#[test]
fn deleting_the_data_clears_the_mark_of_a_restore_that_didnt_finish() {
    let install = Install::new(FAKE_DOCKER);
    let restoring = install.state_dir().join("restoring");
    fs::create_dir_all(install.state_dir()).expect("creates the state folder");
    fs::write(&restoring, "").expect("writes the restore's mark");
    assert!(install.down_to_end("ok", &[]).success());
    assert!(restoring.exists(), "a down that keeps the data keeps it");
    assert!(
        install
            .down_to_end("ok", &["--delete-data", "--yes"])
            .success()
    );
    assert!(!restoring.exists(), "no half-restored data is left");
}
