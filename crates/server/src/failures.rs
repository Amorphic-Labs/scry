//! Each pipeline loop's run of failed passes, which the server's own report reads, and
//! `GET /api/v0/pipeline/lag` for the cursor and settle loops.

use std::collections::HashMap;
use std::error::Error;
use std::sync::Mutex;
use std::{fmt, iter};

use chrono::{DateTime, Utc};
use scry_schema::LinkerId;
use scry_store::CursorKey;
use tracing::warn;

/// A loop whose passes [`Failures`] tracks.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LoopKey {
    /// A scan's or a link cursor's loop.
    Cursor(CursorKey),
    /// A link consumer version's settle loop, which has no cursor.
    Settle(SettleLoop),
    /// The replay runner's loop.
    Replay,
    /// The loop that re-prices the stored sessions after a price edit.
    Reprice,
    /// The loop that deletes expired sessions.
    Expiry,
    /// The loop that deletes sessions again that came back after their deletion.
    Deletions,
}

impl fmt::Display for LoopKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cursor(key) => key.fmt(f),
            Self::Settle(settle) => write!(f, "{} v{} settle", settle.id, settle.version),
            Self::Replay => f.write_str("replay"),
            Self::Reprice => f.write_str("re-price"),
            Self::Expiry => f.write_str("session expiry"),
            Self::Deletions => f.write_str("deleted sessions"),
        }
    }
}

/// A link consumer version's settle loop: a linker's, or one of core's consumers'.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SettleLoop {
    /// The consumer.
    pub(crate) id: LinkerId,
    /// Its version.
    pub(crate) version: u32,
}

/// A loop's run of failed passes: when it began, how many passes failed and the latest error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FailingRun {
    /// When the first pass of the run failed.
    pub(crate) since: DateTime<Utc>,
    /// The passes that failed in a row, at least 1.
    pub(crate) passes: u64,
    /// The latest failure's error, with its sources.
    pub(crate) error: String,
}

/// `error` and each of its causes, joined by `: `, as pipeline health shows a failure.
pub(crate) fn error_chain(error: &(dyn Error + 'static)) -> String {
    iter::successors(Some(error), |&error| error.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

/// The failing run of each of this server's loops whose latest pass failed.
#[derive(Debug, Default)]
pub(crate) struct Failures(Mutex<HashMap<LoopKey, FailingRun>>);

impl Failures {
    /// Records how a pass of `key` ended at `now`: a failure keeps the run's start, counts the
    /// pass and takes its error, and a success ends the run. The pass that begins a run is logged
    /// at warn, once per run.
    pub(crate) fn record(
        &self,
        key: &LoopKey,
        now: DateTime<Utc>,
        ended: Result<(), &(dyn Error + 'static)>,
    ) {
        let error = ended.err().map(error_chain);
        let mut runs = self.0.lock().expect("not poisoned");
        let Some(error) = error else {
            runs.remove(key);
            return;
        };
        if let Some(run) = runs.get_mut(key) {
            run.passes += 1;
            run.error = error;
            return;
        }
        let run = FailingRun {
            since: now,
            passes: 1,
            error: error.clone(),
        };
        runs.insert(key.clone(), run);
        drop(runs);
        // An exception to crates/STYLE.md Tracing 5: an install logs at info, so the pass that
        // begins a failing run logs at warn.
        warn!(pipeline_loop = %key, error, "a pipeline loop's pass failed");
    }

    /// [`Self::record`] at the server's clock.
    pub(crate) fn record_now(&self, key: &LoopKey, ended: Result<(), &(dyn Error + 'static)>) {
        #[expect(
            clippy::disallowed_methods,
            reason = "a failing run's start is the server's report; no row depends on it"
        )]
        let now = Utc::now();
        self.record(key, now, ended);
    }

    /// `key`'s failing run, if its latest pass failed.
    pub(crate) fn get(&self, key: &LoopKey) -> Option<FailingRun> {
        self.0.lock().expect("not poisoned").get(key).cloned()
    }

    /// Each loop whose latest pass failed, with its passes that failed in a row.
    pub(crate) fn failed_passes(&self) -> Vec<(LoopKey, u64)> {
        self.0
            .lock()
            .expect("not poisoned")
            .iter()
            .map(|(key, run)| (key.clone(), run.passes))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use chrono::TimeZone as _;
    use scry_schema::RawTable;

    use super::*;
    use crate::stored_tests::Captured;

    #[derive(Debug, thiserror::Error)]
    #[error("cannot read the range's raw records")]
    struct ReadRaw(#[source] io::Error);

    #[test]
    fn a_failed_pass_sets_both_fields_and_the_next_successful_pass_clears_them() {
        let failures = Failures::default();
        let key = LoopKey::Cursor(CursorKey::Scan {
            owner: "test".parse().expect("valid id"),
            table: RawTable::Logs,
        });
        let at = |second| Utc.timestamp_opt(second, 0).single().expect("valid time");

        failures.record(&key, at(1), Err(&ReadRaw(io::Error::other("refused"))));
        failures.record(&key, at(2), Err(&ReadRaw(io::Error::other("timed out"))));
        assert_eq!(
            failures.get(&key),
            Some(FailingRun {
                since: at(1),
                passes: 2,
                error: "cannot read the range's raw records: timed out".to_owned(),
            }),
            "the run keeps its first failure's time, counts its passes and takes the latest error"
        );
        assert_eq!(failures.failed_passes(), [(key.clone(), 2)]);

        failures.record(&key, at(3), Ok(()));
        assert_eq!(failures.get(&key), None);
        assert_eq!(
            failures.failed_passes(),
            [],
            "a loop that recovered no longer reports"
        );

        failures.record(&key, at(4), Err(&ReadRaw(io::Error::other("refused"))));
        assert_eq!(
            failures.get(&key).map(|run| (run.since, run.passes)),
            Some((at(4), 1)),
            "a later failure starts a new run"
        );
    }

    #[test]
    fn only_the_pass_that_begins_a_failing_run_logs_at_warn() {
        let failures = Failures::default();
        let key = LoopKey::Settle(SettleLoop {
            id: "test.l".parse().expect("valid id"),
            version: 1,
        });
        let at = |second| Utc.timestamp_opt(second, 0).single().expect("valid time");
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        let traced = tracing::subscriber::set_default(subscriber);
        let refused = ReadRaw(io::Error::other("refused"));
        failures.record(&key, at(1), Err(&refused));
        failures.record(&key, at(2), Err(&refused));
        failures.record(&key, at(3), Ok(()));
        failures.record(&key, at(4), Err(&refused));
        drop(traced);

        let log = String::from_utf8(captured.0.lock().expect("no writer panicked").clone())
            .expect("text");
        let warnings: Vec<&str> = log.lines().filter(|line| line.contains("WARN")).collect();
        assert_eq!(warnings.len(), 2, "{log}");
        for warning in warnings {
            assert!(
                warning.contains("pipeline_loop=test.l v1 settle")
                    && warning.contains("cannot read the range's raw records: refused"),
                "{warning}"
            );
        }
    }

    #[test]
    fn each_loop_names_itself_in_the_report() {
        let cursor = LoopKey::Cursor(CursorKey::Scan {
            owner: "test".parse().expect("valid id"),
            table: RawTable::Logs,
        });
        let settle = LoopKey::Settle(SettleLoop {
            id: "test.l".parse().expect("valid id"),
            version: 1,
        });
        assert_eq!(
            [
                cursor,
                settle,
                LoopKey::Replay,
                LoopKey::Reprice,
                LoopKey::Expiry
            ]
            .map(|key| key.to_string()),
            [
                "test/scan raw_otel_logs live",
                "test.l v1 settle",
                "replay",
                "re-price",
                "session expiry"
            ]
        );
    }
}
