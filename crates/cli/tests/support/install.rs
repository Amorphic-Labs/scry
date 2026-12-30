//! A scry install in a temporary home, with a fake `docker` first on its `PATH`. Each test file
//! that needs one includes this file with `#[path]`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use tempfile::TempDir;

pub(crate) struct Install {
    pub(crate) home: TempDir,
}

impl Install {
    /// An install whose `docker` is the shell script `docker`.
    pub(crate) fn new(docker: &str) -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        fs::create_dir(home.path().join("bin")).expect("creates bin");
        let install = Self { home };
        install.write_program("docker", docker);
        install
    }

    /// Writes the shell script `script` as the program `name`, which [`Self::scry`] finds before
    /// the machine's own, and returns its path.
    pub(crate) fn write_program(&self, name: &str, script: &str) -> PathBuf {
        let path = self.home.path().join("bin").join(name);
        fs::write(&path, script).expect("writes the program");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    /// Writes `toml` as the install's `config.toml`, in the config folder [`Self::scry`] points
    /// it at.
    pub(crate) fn write_config(&self, toml: &str) {
        let dir = self.home.path().join("config/scry");
        fs::create_dir_all(&dir).expect("creates the config folder");
        fs::write(dir.join("config.toml"), toml).expect("writes config.toml");
    }

    /// `scry <args>` in this install: its home's state and config folders, no worktree, and no
    /// systemd service whose file descriptor store `up` would send its listeners to.
    pub(crate) fn scry(&self, args: &[&str]) -> Command {
        let path = format!(
            "{}:{}",
            self.home.path().join("bin").display(),
            std::env::var("PATH").expect("PATH is set")
        );
        let mut command = Command::new(env!("CARGO_BIN_EXE_scry"));
        command
            .args(args)
            .env("PATH", path)
            .env("XDG_STATE_HOME", self.home.path().join("state"))
            .env("XDG_CONFIG_HOME", self.home.path().join("config"))
            .env_remove("SCRY_WORKTREE")
            .env_remove("SCRY_CONFIG")
            .env_remove("NOTIFY_SOCKET")
            .env_remove("LISTEN_FDS")
            .env_remove("LISTEN_PID")
            .env_remove("LISTEN_FDNAMES");
        command
    }
}
