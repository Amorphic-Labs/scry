//! The free-space guards. The collector's queue shares a disk with ClickHouse, and once that disk
//! is full the collector acknowledges requests its queue then loses. So the agent stops
//! forwarding while that disk has less than 1 GiB free, as if the collector were down, and
//! resumes once it has more. The agent's state folder and spool get the same guard: below 1 GiB
//! free, spooling an OTLP request is refused and counted, and below 64 MiB so is spooling a hook
//! or live record.
//!
//! A reading every second leaves one gap: a disk that goes from over 1 GiB free to nothing
//! between two readings. The reading after logs it at error.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use crate::AgentError;
use crate::forward::IN_FLIGHT_BYTES_MAX;

/// The free space below which a guarded disk is low, in bytes: 1 GiB.
pub const DISK_FREE_BYTES_MIN: u64 = 1024 * 1024 * 1024;

/// The free space below which the state disk takes no hook or live record, in bytes: 64 MiB, four
/// of the largest hook payloads. Each is small and can't be read or sent again, so it may use
/// space an OTLP request may not.
pub(crate) const RECORD_FREE_BYTES_MIN: u64 = 64 * 1024 * 1024;

/// Whether a disk with `free_bytes` free is low: below [`DISK_FREE_BYTES_MIN`]. While the
/// collector's disk is low the agent stops forwarding, and while the state disk is low it
/// spools no OTLP request.
pub fn is_low_on_space(free_bytes: u64) -> bool {
    free_bytes < DISK_FREE_BYTES_MIN
}

/// How often the guard reads the free space.
const CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// Reads the bytes an unprivileged user can still write on one disk.
pub type FreeBytesReader = Arc<dyn Fn() -> io::Result<u64> + Send + Sync>;

/// A reader of the space free on `folder`'s disk, as `df` reports it available. The collector
/// runs as root, so it can still write into the root reserve this leaves out.
pub fn free_bytes_on(folder: PathBuf) -> FreeBytesReader {
    Arc::new(move || {
        let stats = rustix::fs::statvfs(folder.as_path())?;
        Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
    })
}

/// The disk a guard watches, which decides what stops while it is low.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Disk {
    /// The disk holding Docker's data folder, and with it the collector's queue: forwarding
    /// pauses while it is low.
    CollectorQueue,
    /// The disk holding the agent's state folder and spool: OTLP requests aren't spooled while it
    /// is low.
    State,
}

impl Disk {
    /// The folder the guard reads, for log lines.
    const fn folder(self) -> &'static str {
        match self {
            Self::CollectorQueue => "Docker's data folder",
            Self::State => "scry's state folder",
        }
    }

    /// What stops while the disk is low, for log lines.
    const fn paused_work(self) -> &'static str {
        match self {
            Self::CollectorQueue => "forwarding",
            Self::State => "OTLP spool writes, and hook and live records below 64 MiB",
        }
    }

    /// Whether the disk filling between two readings can lose records the collector
    /// acknowledged.
    const fn can_lose_acknowledged(self) -> bool {
        match self {
            Self::CollectorQueue => true,
            Self::State => false,
        }
    }
}

/// One disk's last free-space reading, kept current by [`DiskGuard::run`].
pub(crate) struct DiskGuard {
    disk: Disk,
    reader: FreeBytesReader,
    free_bytes: watch::Sender<u64>,
}

impl DiskGuard {
    /// A guard on `disk` that has taken its first reading, so nothing it guards happens before
    /// it. `None` without a reader, or when the first reading fails, as on Docker Desktop, whose
    /// data folder is inside its VM: the guard is off and nothing pauses for that disk.
    pub(crate) async fn start(disk: Disk, reader: Option<FreeBytesReader>) -> Option<Self> {
        let folder = disk.folder();
        let Some(reader) = reader else {
            info!(folder, "a free-space guard is off: the folder is unknown");
            return None;
        };
        let free_bytes = match read(&reader).await {
            Ok(free_bytes) => free_bytes,
            Err(error) => {
                info!(
                    error = &error as &dyn std::error::Error,
                    folder, "a free-space guard is off: the folder can't be read from this host"
                );
                return None;
            }
        };
        if is_low_on_space(free_bytes) {
            Change::Paused.log(disk, free_bytes);
        }
        Some(Self {
            disk,
            reader,
            free_bytes: watch::Sender::new(free_bytes),
        })
    }

    /// The free bytes the guard last read, kept current.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.free_bytes.subscribe()
    }

    /// Reads the free space every second until cancelled. A failed reading leaves the last one
    /// in place.
    pub(crate) async fn run(self, cancel: CancellationToken) -> Result<(), AgentError> {
        let mut checks = tokio::time::interval(CHECK_INTERVAL);
        // The first tick is immediate, and `start` has taken that reading.
        checks.tick().await;
        loop {
            tokio::select! {
                () = cancel.cancelled() => return Ok(()),
                _ = checks.tick() => {}
            }
            match read(&self.reader).await {
                Ok(free_bytes) => {
                    self.apply_reading(free_bytes);
                }
                Err(error) => debug!(
                    error = &error as &dyn std::error::Error,
                    folder = self.disk.folder(),
                    "cannot read the free space"
                ),
            }
        }
    }

    /// Publishes `free_bytes`, logging the pause or resume it causes.
    fn apply_reading(&self, free_bytes: u64) -> Change {
        let is_low = is_low_on_space(free_bytes);
        let was_low = is_low_on_space(self.free_bytes.send_replace(free_bytes));
        let change = match (was_low, is_low) {
            // Less free than the agent had in flight: the collector may have acknowledged
            // requests it couldn't keep.
            (false, true)
                if self.disk.can_lose_acknowledged() && free_bytes < IN_FLIGHT_BYTES_MAX =>
            {
                Change::PausedAfterFilling
            }
            (false, true) => Change::Paused,
            (true, false) => Change::Resumed,
            (false, false) | (true, true) => Change::Unchanged,
        };
        change.log(self.disk, free_bytes);
        change
    }
}

/// What one reading changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Unchanged,
    Paused,
    /// Paused at a reading so low that the collector's disk filled since the last one.
    PausedAfterFilling,
    Resumed,
}

impl Change {
    /// Logs the change on `disk` at a reading of `free_bytes`: a pause at warn, or at error when
    /// the collector's disk filled since the last reading, and a resume at info.
    fn log(self, disk: Disk, free_bytes: u64) {
        let (folder, paused_work) = (disk.folder(), disk.paused_work());
        match self {
            Self::PausedAfterFilling => error!(
                free_bytes,
                free_bytes_min = DISK_FREE_BYTES_MIN,
                "forwarding paused: the collector's disk filled within one check, so the \
                 collector may have lost what it acknowledged in the last second"
            ),
            Self::Paused => warn!(
                free_bytes,
                free_bytes_min = DISK_FREE_BYTES_MIN,
                folder,
                paused_work,
                "a guarded disk is low on free space; paused"
            ),
            Self::Resumed => info!(
                free_bytes,
                folder, paused_work, "a guarded disk has space again; resumed"
            ),
            Self::Unchanged => {}
        }
    }
}

/// One reading, off the async runtime: `statvfs` is a blocking call.
async fn read(reader: &FreeBytesReader) -> io::Result<u64> {
    let reader = Arc::clone(reader);
    tokio::task::spawn_blocking(move || reader())
        .await
        .expect("a reading doesn't panic")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_disk_is_low_below_1_gib_free_and_recovers_at_it() {
        const GIB: u64 = 1 << 30;
        let guard = DiskGuard::start(Disk::CollectorQueue, Some(Arc::new(|| Ok(GIB))))
            .await
            .expect("the guard is on");
        let free_bytes = guard.subscribe();
        assert!(
            !is_low_on_space(*free_bytes.borrow()),
            "1 GiB free is enough"
        );

        assert_eq!(guard.apply_reading(GIB - 1), Change::Paused);
        assert_eq!(*free_bytes.borrow(), GIB - 1);
        assert_eq!(guard.apply_reading(0), Change::Unchanged);
        assert_eq!(*free_bytes.borrow(), 0);
        assert_eq!(guard.apply_reading(GIB), Change::Resumed);
        assert_eq!(guard.apply_reading(GIB), Change::Unchanged);
    }

    #[tokio::test]
    async fn a_pause_below_the_bytes_in_flight_says_the_collectors_disk_filled_within_one_check() {
        for (disk, change) in [
            (Disk::CollectorQueue, Change::PausedAfterFilling),
            (Disk::State, Change::Paused),
        ] {
            let guard = DiskGuard::start(disk, Some(Arc::new(|| Ok(1 << 30))))
                .await
                .expect("the guard is on");
            assert_eq!(guard.apply_reading(IN_FLIGHT_BYTES_MAX), Change::Paused);
            guard.apply_reading(1 << 30);
            assert_eq!(guard.apply_reading(IN_FLIGHT_BYTES_MAX - 1), change);
        }
    }

    #[tokio::test]
    async fn a_low_first_reading_is_published_before_anything_runs() {
        let guard = DiskGuard::start(Disk::State, Some(Arc::new(|| Ok(0))))
            .await
            .expect("the guard is on");
        assert_eq!(*guard.subscribe().borrow(), 0);
    }

    #[tokio::test]
    async fn each_pause_and_resume_is_logged_with_its_folder_and_what_it_paused() {
        let log = tempfile::NamedTempFile::new().expect("a log file");
        let _logs = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(log.reopen().expect("reopens")))
                .finish(),
        );
        for disk in [Disk::CollectorQueue, Disk::State] {
            let guard = DiskGuard::start(disk, Some(Arc::new(|| Ok(1 << 30))))
                .await
                .expect("the guard is on");
            // Above the bytes in flight, so the collector's disk pauses without having filled.
            guard.apply_reading(IN_FLIGHT_BYTES_MAX);
            guard.apply_reading(1 << 30);
        }

        let logged = std::fs::read_to_string(log.path()).expect("reads the log");
        let lines: Vec<&str> = logged.lines().collect();
        let [queue_paused, queue_resumed, state_paused, state_resumed] = lines.as_slice() else {
            panic!("a pause and a resume per disk: {logged}");
        };
        let is_logged = |line: &str, level: &str, folder: &str, paused: &str| {
            line.contains(level) && line.contains(folder) && line.contains(paused)
        };
        let docker = "Docker's data folder";
        let state = "scry's state folder";
        assert!(
            is_logged(queue_paused, "WARN", docker, "forwarding"),
            "{logged}"
        );
        assert!(
            is_logged(queue_resumed, "INFO", docker, "forwarding"),
            "{logged}"
        );
        assert!(
            is_logged(state_paused, "WARN", state, "spool writes"),
            "{logged}"
        );
        assert!(
            is_logged(state_resumed, "INFO", state, "spool writes"),
            "{logged}"
        );
    }

    #[tokio::test]
    async fn a_guard_that_cannot_read_is_off() {
        let unreadable = free_bytes_on("/nonexistent/docker".into());
        for reader in [None, Some(unreadable)] {
            assert!(
                DiskGuard::start(Disk::CollectorQueue, reader)
                    .await
                    .is_none()
            );
        }
    }

    #[test]
    fn a_folder_reads_the_space_df_shows_available() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let free_bytes = free_bytes_on(folder.to_owned())().expect("the crate's folder is read");
        let df = std::process::Command::new("df")
            .arg("-Pk")
            .arg(folder)
            .output()
            .expect("df runs");
        let available_kib: u64 = String::from_utf8(df.stdout)
            .expect("UTF-8")
            .lines()
            .nth(1)
            .and_then(|line| line.split_whitespace().nth(3))
            .and_then(|kib| kib.parse().ok())
            .expect("df prints the available KiB");
        // Other writers on the disk may change its free space between the two readings.
        let slack_bytes = 256 << 20;
        assert!(
            free_bytes.abs_diff(available_kib * 1024) < slack_bytes,
            "read {free_bytes} bytes, df shows {available_kib} KiB"
        );
    }
}
