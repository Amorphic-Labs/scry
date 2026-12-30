//! The process's log subscriber.

use scry_server::REPLAY_PROGRESS;
use scry_store::LOCK_WAITING_STATEMENTS;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};
use tracing_subscriber::{EnvFilter, fmt};

/// The levels `scry` logs at without `RUST_LOG`: info, and a replay's progress, which the server
/// emits at debug ([`REPLAY_PROGRESS`]), so the journal shows each batch a replay runs.
pub(crate) fn default_filter() -> EnvFilter {
    EnvFilter::new(format!("info,{REPLAY_PROGRESS}=debug"))
}

/// The subscriber `scry` logs through: `filter`'s levels, without sqlx's events for advisory lock
/// statements ([`LockWaits`]), written to `writer`.
pub(crate) fn subscriber<W>(filter: EnvFilter, writer: W) -> impl Subscriber + Send + Sync
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    tracing_subscriber::registry()
        .with(filter)
        .with(LockWaits)
        .with(fmt::layer().with_writer(writer))
}

/// Drops sqlx's events for the statements that wait for an advisory lock
/// ([`LOCK_WAITING_STATEMENTS`]). Such a statement waits as long as another session holds the
/// lock, which is how the locks keep passes and replays apart, so sqlx's slow-statement warning
/// for it says nothing is wrong, and during a replay it would bury the warnings that do.
struct LockWaits;

impl<S: Subscriber> Layer<S> for LockWaits {
    fn event_enabled(&self, event: &Event<'_>, _: Context<'_, S>) -> bool {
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
