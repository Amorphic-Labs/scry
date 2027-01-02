//! `scry service install|uninstall`: the systemd user unit that runs `scry up` in the background.
//! launchd comes later.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use anyhow::{Context, bail};
use tokio::process::Command;

use crate::terminal::{AtPath as _, Failure, Next};
use crate::up::STORED_LISTENERS;

/// The user unit `scry service install` writes.
pub(crate) const UNIT: &str = "scry.service";

/// The unit for `exe`, run with the variables in `env`: restart on failure every 10 s, with no
/// start limit, so a slow Docker never exhausts it. `scry up` itself waits for Docker, which a
/// user unit can't be ordered after. Its file descriptor store keeps the agent's two OTLP
/// listeners, which `scry up` sends it, while the service restarts, so connections wait in the
/// kernel's queue instead of being refused.
fn unit(exe: &str, env: &[(&str, &str)]) -> String {
    // A command line also substitutes `$VAR` and `${VAR}`; `Environment=` doesn't.
    let exe = quoted(exe).replace('$', "$$");
    let env = env.iter().fold(String::new(), |mut lines, (key, value)| {
        writeln!(lines, "Environment=\"{key}={}\"", quoted(value))
            .expect("writing to a String cannot fail");
        lines
    });
    format!(
        "[Unit]
Description=scry: capture and serve coding-agent telemetry
StartLimitIntervalSec=0

[Service]
{env}ExecStart=\"{exe}\" up
Restart=on-failure
RestartSec=10
NotifyAccess=main
FileDescriptorStoreMax={STORED_LISTENERS}

[Install]
WantedBy=default.target
"
    )
}

/// `text` inside a unit file's double quotes, where systemd unquotes `\\` and `\"` and expands
/// `%` specifiers.
fn quoted(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
}

/// The variables the unit carries: the folders and config file the installing shell resolved, its
/// `PATH`, so the agent finds the harness binaries, and the harnesses' and T3 Code's folders when
/// the shell sets them. `env` reads the shell's environment.
pub(crate) fn environment(
    state_home: &Path,
    config_home: &Path,
    config_file: Option<&Path>,
    env: fn(&str) -> Option<OsString>,
) -> Vec<(&'static str, OsString)> {
    let mut vars = vec![
        ("XDG_STATE_HOME", state_home.as_os_str().to_owned()),
        ("XDG_CONFIG_HOME", config_home.as_os_str().to_owned()),
    ];
    vars.extend(config_file.map(|path| ("SCRY_CONFIG", path.as_os_str().to_owned())));
    for key in [
        "PATH",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "SCRY_GEMINI_HOME",
        "GROK_HOME",
        "SCRY_CURSOR_HOME",
        "SCRY_T3CODE_DIR",
    ] {
        vars.extend(env(key).map(|value| (key, value)));
    }
    vars
}

/// Writes the unit into `unit_dir` for this binary, then enables and starts it. The user manager
/// doesn't inherit the installing shell's environment, so `env` carries the folders and config
/// file that shell resolved.
pub(crate) async fn install(
    unit_dir: &Path,
    env: &[(&'static str, OsString)],
) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("cannot find the scry binary")?;
    let exe = exe
        .to_str()
        .context("the scry binary's path is not UTF-8")?;
    let env = env
        .iter()
        .map(|(key, value)| {
            value.to_str().map(|value| (*key, value)).ok_or_else(|| {
                let (key, value) = (*key, value.clone());
                {
                    let next = Next::run("correct it, then run ", "scry service install", " again");
                    Failure::of(NotTextError { key, value }, next)
                }
                .into()
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    write_unit(unit_dir, exe, &env)?;
    systemctl(&["daemon-reload"]).await?;
    systemctl(&["enable", "--now", UNIT]).await
}

/// Whether `loginctl` says this user lingers, so the user manager runs from boot without a
/// login; `false` when loginctl can't say.
pub(crate) async fn is_lingering() -> bool {
    // The owner of /proc/self is this process's user.
    let Ok(uid) = tokio::fs::metadata("/proc/self")
        .await
        .map(|proc_self| proc_self.uid())
    else {
        return false;
    };
    let uid = uid.to_string();
    let out = Command::new("loginctl")
        .args(["show-user", &uid, "--property=Linger", "--value"])
        .output()
        .await;
    out.ok()
        .filter(|out| out.status.success())
        .is_some_and(|out| is_linger_on(&String::from_utf8_lossy(&out.stdout)))
}

/// Whether `loginctl show-user --property=Linger --value`'s output says the user lingers.
fn is_linger_on(linger: &str) -> bool {
    linger.trim() == "yes"
}

/// Whether systemd's file descriptor store holds listeners for the unit, as it does while the
/// service runs or restarts; `false` when systemctl can't say.
pub(crate) async fn keeps_listeners() -> bool {
    let out = Command::new("systemctl")
        .args(["--user", "show", UNIT])
        .args(["--property=NFileDescriptorStore", "--value"])
        .output()
        .await;
    out.is_ok_and(|out| !matches!(out.stdout.trim_ascii(), b"" | b"0"))
}

/// What `scry service install` says about when scry runs: the `enable-linger` hint unless the user
/// already lingers.
pub(crate) fn boot_note(is_lingering: bool) -> &'static str {
    if is_lingering {
        "scry starts at boot.\n"
    } else {
        "scry runs while you are logged in. To start it at boot and keep it running after you log out, run:\n  loginctl enable-linger \"$USER\"\n"
    }
}

/// The folder the user manager reads units from: `$XDG_CONFIG_HOME/systemd/user` in the manager's
/// own environment, which a shell's exports don't change, else `~/.config/systemd/user`.
pub(crate) async fn find_unit_dir() -> anyhow::Result<PathBuf> {
    let out = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .output()
        .await
        .with_context(no_systemd)?;
    if !out.status.success() {
        bail!(systemctl_failed(&["show-environment"], out.status));
    }
    unit_dir_from(&String::from_utf8_lossy(&out.stdout))
}

/// The unit folder from `systemctl --user show-environment`'s `KEY=value` lines.
fn unit_dir_from(environment: &str) -> anyhow::Result<PathBuf> {
    let var = |name: &str| {
        environment
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
    };
    let config = match var("XDG_CONFIG_HOME") {
        Some(dir) => dir,
        None => var("HOME")
            .context("the user manager has no HOME")?
            .join(".config"),
    };
    Ok(config.join("systemd/user"))
}

fn write_unit(unit_dir: &Path, exe: &str, env: &[(&str, &str)]) -> anyhow::Result<()> {
    fs::create_dir_all(unit_dir).at("cannot create", unit_dir)?;
    let path = unit_dir.join(UNIT);
    fs::write(&path, unit(exe, env)).at("cannot write", &path)
}

/// Stops and disables the unit and removes its file. Containers and data stay; `scry down`
/// stops them.
pub(crate) async fn uninstall(unit_dir: &Path) -> anyhow::Result<()> {
    let path = unit_dir.join(UNIT);
    if !path.exists() {
        bail!(Failure::of(
            NotInstalledError { path },
            Next::run(
                "",
                "scry service install",
                " installs it, and `scry down` stops a scry that runs without it",
            ),
        ));
    }
    systemctl(&["disable", "--now", UNIT]).await?;
    fs::remove_file(&path).at("cannot remove", &path)?;
    systemctl(&["daemon-reload"]).await
}

#[derive(Debug, thiserror::Error)]
#[error("{} is not installed", path.display())]
struct NotInstalledError {
    path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
#[error("{key} is not UTF-8: {}", value.to_string_lossy())]
struct NotTextError {
    key: &'static str,
    value: OsString,
}

fn no_systemd() -> Failure {
    Failure::new(
        "cannot run systemctl, which runs scry as a service",
        Next::run("", "scry up", " runs scry without a service"),
    )
}

#[derive(Debug, thiserror::Error)]
#[error("systemctl --user {command} failed ({status})")]
struct SystemctlError {
    command: String,
    status: ExitStatus,
}

fn systemctl_failed(args: &[&str], status: ExitStatus) -> Failure {
    let command = args.join(" ");
    Failure::of(
        SystemctlError { command, status },
        Next::run(
            "systemctl's own message above says why; ",
            "scry up",
            " runs scry without a service",
        ),
    )
}

async fn systemctl(args: &[&str]) -> anyhow::Result<()> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .await
        .with_context(no_systemd)?;
    if !status.success() {
        bail!(systemctl_failed(args, status));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    const ENV: [(&str, &str); 9] = [
        ("XDG_STATE_HOME", "/srv/state"),
        ("XDG_CONFIG_HOME", "/srv/config"),
        ("SCRY_CONFIG", "/srv/scry-alt.toml"),
        ("PATH", "/srv/bin:/usr/bin"),
        ("CODEX_HOME", "/srv/codex"),
        ("SCRY_GEMINI_HOME", "/srv/gemini"),
        ("GROK_HOME", "/srv/grok"),
        ("SCRY_CURSOR_HOME", "/srv/cursor"),
        ("SCRY_T3CODE_DIR", "/srv/t3"),
    ];

    #[test]
    fn the_unit_carries_path_and_the_folders_the_shell_sets() {
        let shell = |key: &str| match key {
            "PATH" => Some(OsString::from("/srv/bin:/usr/bin")),
            "CODEX_HOME" => Some(OsString::from("/srv/codex")),
            "SCRY_GEMINI_HOME" => Some(OsString::from("/srv/gemini")),
            "GROK_HOME" => Some(OsString::from("/srv/grok")),
            "SCRY_CURSOR_HOME" => Some(OsString::from("/srv/cursor")),
            "SCRY_T3CODE_DIR" => Some(OsString::from("/srv/t3")),
            _ => None,
        };
        let vars = environment(
            Path::new("/srv/state"),
            Path::new("/srv/config"),
            Some(Path::new("/srv/scry-alt.toml")),
            shell,
        );
        let vars: Vec<(&str, &str)> = vars
            .iter()
            .map(|(key, value)| (*key, value.to_str().expect("UTF-8")))
            .collect();
        assert_eq!(vars, ENV);
    }

    #[test]
    fn the_linger_hint_shows_only_when_linger_is_off_or_unknown() {
        assert_eq!(boot_note(true), "scry starts at boot.\n");
        assert_eq!(
            ["yes\n", "no\n", ""].map(is_linger_on),
            [true, false, false]
        );
        assert!(boot_note(false).contains("loginctl enable-linger"));
    }

    #[test]
    fn units_go_where_the_user_manager_reads_them() {
        assert_eq!(
            unit_dir_from("HOME=/users/a\nXDG_CONFIG_HOME=/srv/conf\n").expect("found"),
            PathBuf::from("/srv/conf/systemd/user")
        );
        assert_eq!(
            unit_dir_from("HOME=/users/a\nXDG_CONFIG_HOMEX=/x\nXDG_CONFIG_HOME=relative\n")
                .expect("found"),
            PathBuf::from("/users/a/.config/systemd/user")
        );
        assert!(unit_dir_from("LANG=C\n").is_err());
    }

    #[test]
    fn unit_file() {
        insta::assert_snapshot!(unit("/opt/scry/bin/scry", &ENV));
    }

    #[test]
    fn the_unit_runs_with_the_installers_folders_and_config() {
        let text = unit(
            "/opt/scry/bin/scry",
            &[("SCRY_CONFIG", "/srv/my \"alt\" 100%/$HOME.toml")],
        );
        assert!(
            text.contains(
                "Environment=\"SCRY_CONFIG=/srv/my \\\"alt\\\" 100%%/$HOME.toml\"\nExecStart="
            ),
            "{text}"
        );
        assert!(!unit("/opt/scry/bin/scry", &[]).contains("Environment="));
    }

    #[test]
    fn quotes_specifiers_and_variables_in_the_path_stay_literal() {
        let text = unit("/opt/my \"scry\" 100%/${HOME}/$USER/scry", &[]);
        assert!(
            text.contains(r#"ExecStart="/opt/my \"scry\" 100%%/$${HOME}/$$USER/scry" up"#),
            "{text}"
        );
    }

    #[test]
    fn writes_the_unit_into_its_folder() {
        let dir = tempdir().expect("tempdir");
        let units = dir.path().join("systemd/user");
        write_unit(&units, "/opt/scry/bin/scry", &ENV).expect("writes");
        let text = fs::read_to_string(units.join(UNIT)).expect("written");
        assert_eq!(text, unit("/opt/scry/bin/scry", &ENV));
    }
}
