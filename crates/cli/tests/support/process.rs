//! An [`Install`]'s state folder, and waiting for and killing the processes it starts. Each
//! test file that runs one includes this file with `#[path]`, beside `install.rs`.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use super::install::Install;

impl Install {
    /// The install's state folder, which is also its run folder.
    pub(crate) fn state_dir(&self) -> PathBuf {
        self.home.path().join("state/scry")
    }
}

/// Polls `done` every 20 ms, for up to 10 s.
pub(crate) fn wait_until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        // test-wait: poll the child process within the bounded attempt count.
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out: {what}");
}

pub(crate) fn kill(pid: &str) {
    let status = Command::new("kill")
        .arg(pid.trim())
        .status()
        .expect("runs kill");
    assert!(status.success(), "kill {pid}");
}
