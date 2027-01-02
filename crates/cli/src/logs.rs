//! The process's log subscriber, and the log of the `scry` that runs.

use std::io::IsTerminal as _;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::ExitStatus;

use anyhow::{Context as _, bail};
use scry_server::REPLAY_PROGRESS;
use scry_store::LOCK_WAITING_STATEMENTS;
use tokio::process::Command;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context as LayerContext, Layer, SubscriberExt as _};
use tracing_subscriber::{EnvFilter, fmt};

use crate::port_holder::PortHolder;
use crate::service::UNIT;
use crate::terminal::{AtPath as _, Failure, Next};

/// The signal that ends a program which writes to a pipe nobody reads.
const SIGPIPE: i32 = 13;

/// The levels `scry` logs at without `RUST_LOG`: info, and a replay's progress, which the server
/// emits at debug ([`REPLAY_PROGRESS`]), so the journal shows each batch a replay runs.
pub(crate) fn default_filter() -> EnvFilter {
    EnvFilter::new(format!("info,{REPLAY_PROGRESS}=debug"))
}

/// The levels `scry` logs at without `RUST_LOG`, where its log goes: [`default_filter`]'s in the
/// journal, and info to a terminal or a file, which a person reads from the first start on.
pub(crate) fn filter() -> EnvFilter {
    if is_journal() {
        default_filter()
    } else {
        EnvFilter::new("info")
    }
}

/// Whether standard error is the journal, whose device and inode systemd names in
/// `JOURNAL_STREAM`. A shell started in a desktop session inherits the variable, so both must match.
fn is_journal() -> bool {
    let Ok(stderr) = std::fs::metadata("/proc/self/fd/2") else {
        return false;
    };
    std::env::var("JOURNAL_STREAM")
        .is_ok_and(|stream| stream == format!("{}:{}", stderr.dev(), stderr.ino()))
}

/// The subscriber `scry` logs through: `filter`'s levels, without sqlx's events for advisory lock
/// statements ([`LockWaits`]), written to `writer`, in colour only where a person watches standard
/// error: a file or the journal would keep the codes.
pub(crate) fn subscriber<W>(filter: EnvFilter, writer: W) -> impl Subscriber + Send + Sync
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    tracing_subscriber::registry()
        .with(filter)
        .with(LockWaits)
        .with(
            fmt::layer()
                .with_writer(writer)
                .with_ansi(is_coloured())
                // It would tell of a closed standard error on standard error, and panic.
                .log_internal_errors(false),
        )
}

#[derive(Debug, thiserror::Error)]
#[error("cannot find the log of scry (pid {pid})")]
struct NoLogError {
    pid: u32,
}

#[derive(Debug, thiserror::Error)]
#[error("scry (pid {pid}) keeps no log: it writes {goes}")]
struct KeepsNoLogError {
    pid: u32,
    goes: &'static str,
}

#[derive(Debug, thiserror::Error)]
#[error("{program} failed ({status})")]
struct ProgramFailedError {
    program: &'static str,
    status: ExitStatus,
}

/// Shows the log of the `scry` that runs, known by the agent's `hook_port`, to its end or, with
/// `follow`, as it grows: its unit's journal, or the file its standard error goes to. With none
/// running, it is the service's journal, which holds why the last one stopped.
pub(crate) async fn show(hook_port: u16, follow: bool) -> anyhow::Result<()> {
    let holder = tokio::task::spawn_blocking(move || PortHolder::find(hook_port)).await?;
    let (program, mut args) = match holder {
        PortHolder::Process { pid, .. } if holder.is_scry() => {
            let log = format!("/proc/{pid}/fd/2");
            let kind = std::fs::metadata(&log)
                .with_context(|| {
                    let next =
                        Next::run("", format!("ps -p {pid}"), " shows whether it still runs");
                    Failure::of(NoLogError { pid }, next)
                })?
                .file_type();
            if kind.is_file() {
                ("tail", vec!["--lines=+1".to_owned(), log])
            } else if kind.is_socket() {
                ("journalctl", of_unit(&unit_of(pid)))
            } else {
                let (goes, next) = if kind.is_fifo() {
                    (
                        "into a pipe, to another program",
                        "look where that program writes, or stop it and run it as a service with ",
                    )
                } else if std::fs::read_link(&log).is_ok_and(|log| log == Path::new("/dev/null")) {
                    (
                        "nowhere, to `/dev/null`",
                        "start it with its output in a file, or stop it and run it as a service with ",
                    )
                } else {
                    (
                        "to the terminal it runs in",
                        "look there, or stop it and run it as a service with ",
                    )
                };
                bail!(Failure::of(
                    KeepsNoLogError { pid, goes },
                    Next::run(next, "scry service install", ""),
                ));
            }
        }
        PortHolder::Process { .. } | PortHolder::Unknown => ("journalctl", of_unit(UNIT)),
    };
    args.extend(follow.then(|| "--follow".to_owned()));
    let status = Command::new(program)
        .args(args)
        .status()
        .await
        .at("cannot run", program.as_ref())?;
    // A reader that closed the output early, as `head` does, has what it wanted.
    let is_cut_short = status.signal() == Some(SIGPIPE);
    anyhow::ensure!(
        status.success() || is_cut_short,
        Failure::of(ProgramFailedError { program, status }, Next::look_at_scry())
    );
    Ok(())
}

/// The arguments with which `journalctl` shows the user unit `unit`.
fn of_unit(unit: &str) -> Vec<String> {
    ["--user", "--unit", unit].map(str::to_owned).into()
}

/// The systemd unit process `pid` runs in, the last part of its control group's path; scry's own
/// when the path names no service.
fn unit_of(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .and_then(|groups| {
            let (_, unit) = groups.trim_end().rsplit_once('/')?;
            unit.ends_with(".service").then(|| unit.to_owned())
        })
        .unwrap_or_else(|| UNIT.to_owned())
}

/// Whether standard error takes colour: it is a terminal and `NO_COLOR` is unset or empty.
fn is_coloured() -> bool {
    std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|set| set.is_empty())
}

/// Drops sqlx's events for the statements that wait for an advisory lock
/// ([`LOCK_WAITING_STATEMENTS`]). Such a statement waits as long as another session holds the
/// lock, which is how the locks keep passes and replays apart, so sqlx's slow-statement warning
/// for it says nothing is wrong, and during a replay it would bury the warnings that do.
struct LockWaits;

impl<S: Subscriber> Layer<S> for LockWaits {
    fn event_enabled(&self, event: &Event<'_>, _: LayerContext<'_, S>) -> bool {
        if event.metadata().target() != "sqlx::query" {
            return true;
        }
        let mut statement = LockStatement { takes_lock: false };
        event.record(&mut statement);
        !statement.takes_lock
    }
}

/// Whether an sqlx event's `summary` is a statement that waits for an advisory lock.
struct LockStatement {
    takes_lock: bool,
}

impl Visit for LockStatement {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "summary" {
            self.takes_lock = LOCK_WAITING_STATEMENTS.contains(&value);
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// A writer into a shared buffer.
    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("unpoisoned").extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'w> MakeWriter<'w> for Buffer {
        type Writer = Self;

        fn make_writer(&'w self) -> Self::Writer {
            self.clone()
        }
    }

    #[test]
    fn an_advisory_lock_wait_logs_nothing_and_any_other_slow_statement_still_warns() {
        let buffer = Buffer::default();
        let logs = subscriber(EnvFilter::new("info"), buffer.clone());
        tracing::subscriber::with_default(logs, || {
            for summary in LOCK_WAITING_STATEMENTS
                .into_iter()
                .chain(["UPDATE cursors SET plan_hi = $5 WHERE consumer = $1"])
            {
                tracing::warn!(target: "sqlx::query", summary, "slow statement");
            }
            tracing::warn!(target: "scry::replay", summary = LOCK_WAITING_STATEMENTS[0], "kept");
        });
        let logged =
            String::from_utf8(buffer.0.lock().expect("unpoisoned").clone()).expect("utf-8 logs");
        // Only the event of another target keeps a lock statement as its summary.
        assert_eq!(logged.matches("pg_advisory").count(), 1, "{logged}");
        assert!(logged.contains("UPDATE cursors"), "{logged}");
        assert!(logged.contains("kept"), "{logged}");
    }

    #[test]
    fn the_default_filter_shows_a_replays_progress_and_no_other_debug_event() {
        let buffer = Buffer::default();
        let logs = subscriber(default_filter(), buffer.clone());
        tracing::subscriber::with_default(logs, || {
            tracing::debug!(target: REPLAY_PROGRESS, "sessions replayed");
            tracing::debug!(target: "scry_server::replay", "session purged");
        });
        let logged =
            String::from_utf8(buffer.0.lock().expect("unpoisoned").clone()).expect("utf-8 logs");
        assert!(logged.contains("sessions replayed"), "{logged}");
        assert!(!logged.contains("session purged"), "{logged}");
    }
}
