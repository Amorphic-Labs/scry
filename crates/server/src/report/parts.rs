//! The resource use of scry's parts: scry's own process, from its CPU clock and `/proc`, and its
//! containers, from their cgroup v2 files.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::num::ParseIntError;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};

use rustix::time::{ClockId, clock_gettime};
use thiserror::Error;
use tracing::debug;

/// Where the host mounts its cgroup v2 hierarchy.
pub(super) const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// The full id of a Docker container: 64 lowercase hex digits, so it is safe in a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerId(Box<str>);

/// Text that isn't a full container id.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("`{text}` is not a full container id of 64 lowercase hex digits")]
pub struct InvalidContainerIdError {
    text: Box<str>,
}

impl FromStr for ContainerId {
    type Err = InvalidContainerIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(s.into()))
        } else {
            Err(InvalidContainerIdError { text: s.into() })
        }
    }
}

impl fmt::Display for ContainerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The containers of scry's collector and stores, whose resource use the server reports; `None`
/// for a part `scry up` found no running container of when it started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContainerIds {
    /// The OpenTelemetry collector's.
    pub collector: Option<ContainerId>,
    /// ClickHouse's.
    pub clickhouse: Option<ContainerId>,
    /// Postgres's.
    pub postgres: Option<ContainerId>,
}

/// A part of scry whose resource use the server reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Part {
    /// The agent and the server, one process.
    Scry,
    Collector,
    ClickHouse,
    Postgres,
}

impl Part {
    /// The part's name in the report.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Scry => "scry",
            Self::Collector => "collector",
            Self::ClickHouse => "clickhouse",
            Self::Postgres => "postgres",
        }
    }
}

/// Why a part went unread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UnreadReason {
    /// Its container has no cgroup v2 folder under either Docker cgroup driver's name: the host
    /// has no cgroup v2, the container stopped, or it was created again, under a new id, since
    /// `scry up` started.
    NoCgroup,
    /// One of its files failed to read or parse.
    Unreadable,
    /// `scry up` found no container of it.
    NotRunning,
}

impl UnreadReason {
    /// The reason's name in the report.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::NoCgroup => "no_cgroup",
            Self::Unreadable => "unreadable",
            Self::NotRunning => "not_running",
        }
    }
}

/// One part's resource use when read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PartUsage {
    /// The CPU time it has used since it started.
    pub(super) cpu: Duration,
    /// Its memory: scry's resident set, or a container's `memory.current` less its
    /// `inactive_file`, as `docker stats` counts it.
    pub(super) memory_bytes: u64,
    /// A container's `memory.max`; `None` for scry, or for a container without a limit.
    pub(super) memory_limit_bytes: Option<u64>,
    /// The inode of a container's cgroup folder, which differs each time the container starts,
    /// since the kernel numbers each new cgroup's folder anew; `None` for scry.
    pub(super) cgroup_inode: Option<u64>,
}

/// Each part's resource use now, its containers' read from their folders under `cgroup_root`.
/// One part's failure leaves the others' readings whole. It reads files, so it blocks.
pub(super) fn read_parts(
    containers: &ContainerIds,
    cgroup_root: &Path,
) -> [(Part, Result<PartUsage, UnreadReason>); 4] {
    let container = |id: &Option<ContainerId>| {
        id.as_ref().map_or(Err(UnreadReason::NotRunning), |id| {
            read_container(cgroup_root, id)
        })
    };
    [
        (Part::Scry, read_process()),
        (Part::Collector, container(&containers.collector)),
        (Part::ClickHouse, container(&containers.clickhouse)),
        (Part::Postgres, container(&containers.postgres)),
    ]
}

/// This process's CPU time and resident set.
fn read_process() -> Result<PartUsage, UnreadReason> {
    let clock = clock_gettime(ClockId::ProcessCPUTime);
    let cpu = u64::try_from(clock.tv_sec)
        .ok()
        .zip(u32::try_from(clock.tv_nsec).ok())
        .map(|(seconds, nanos)| Duration::new(seconds, nanos))
        .ok_or(UnreadReason::Unreadable)?;
    Ok(PartUsage {
        cpu,
        memory_bytes: read_value(Path::new("/proc/self/status"), resident_bytes)?,
        memory_limit_bytes: None,
        cgroup_inode: None,
    })
}

/// The resource use of container `id`, from its folder under `cgroup_root`.
fn read_container(cgroup_root: &Path, id: &ContainerId) -> Result<PartUsage, UnreadReason> {
    let (folder, inode) = container_folder(cgroup_root, id).ok_or(UnreadReason::NoCgroup)?;
    let cpu_micros = read_value(&folder.join("cpu.stat"), |text| {
        keyed_value(text, "usage_usec")
    })?;
    let current_bytes: u64 = read_value(&folder.join("memory.current"), |text| {
        text.trim().parse().ok()
    })?;
    let inactive_file_bytes = read_value(&folder.join("memory.stat"), |text| {
        keyed_value(text, "inactive_file")
    })?;
    Ok(PartUsage {
        cpu: Duration::from_micros(cpu_micros),
        memory_bytes: current_bytes.saturating_sub(inactive_file_bytes),
        memory_limit_bytes: read_value(&folder.join("memory.max"), |text| memory_limit(text).ok())?,
        cgroup_inode: Some(inode),
    })
}

/// Container `id`'s cgroup folder under `cgroup_root`, by the systemd cgroup driver's name or
/// cgroupfs's, and its inode; `None` when neither exists.
fn container_folder(cgroup_root: &Path, id: &ContainerId) -> Option<(PathBuf, u64)> {
    [
        cgroup_root
            .join("system.slice")
            .join(format!("docker-{id}.scope")),
        cgroup_root.join("docker").join(&*id.0),
    ]
    .into_iter()
    .find_map(|folder| {
        let metadata = fs::metadata(&folder).ok().filter(fs::Metadata::is_dir)?;
        Some((folder, metadata.ino()))
    })
}

/// What `parse` takes from the file at `path`; [`UnreadReason::Unreadable`] when the file
/// fails to read or `parse` finds nothing.
fn read_value<T>(path: &Path, parse: impl FnOnce(&str) -> Option<T>) -> Result<T, UnreadReason> {
    let text = fs::read_to_string(path).map_err(|error| {
        debug!(path = %path.display(), error = &error as &dyn Error, "cannot read a part's file");
        UnreadReason::Unreadable
    })?;
    parse(&text).ok_or_else(|| {
        debug!(path = %path.display(), "cannot parse a part's file");
        UnreadReason::Unreadable
    })
}

/// The number on the line of `key` in a file of `key value` lines, as `cpu.stat` and
/// `memory.stat` hold.
fn keyed_value(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix(' '))?
        .trim()
        .parse()
        .ok()
}

/// `memory.max`'s limit in bytes; `None` for `max`, which means none.
fn memory_limit(text: &str) -> Result<Option<u64>, ParseIntError> {
    match text.trim() {
        "max" => Ok(None),
        bytes => bytes.parse().map(Some),
    }
}

/// The resident set in bytes from `/proc/<pid>/status`'s `VmRSS:  1234 kB` line.
fn resident_bytes(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .trim()
        .strip_suffix(" kB")?
        .trim()
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

/// Each part's CPU time at its previous reading, which the next reading's cores are measured
/// against.
#[derive(Debug, Default)]
pub(super) struct CpuClocks(BTreeMap<Part, CpuClock>);

/// A part's CPU time, its cgroup folder's inode, and when it was read on a monotonic clock.
#[derive(Clone, Copy, Debug)]
struct CpuClock {
    cpu: Duration,
    cgroup_inode: Option<u64>,
    at: Instant,
}

impl CpuClocks {
    /// The cores `part` used since its previous reading, given `usage` read at `at`, which
    /// becomes its previous reading: 0.25 is a quarter of one core. `None` on its first reading,
    /// and when it restarted since: its cgroup folder is a new one, or its CPU time went
    /// backwards.
    pub(super) fn advance(&mut self, part: Part, usage: PartUsage, at: Instant) -> Option<f64> {
        let PartUsage {
            cpu, cgroup_inode, ..
        } = usage;
        let reading = CpuClock {
            cpu,
            cgroup_inode,
            at,
        };
        let previous = self
            .0
            .insert(part, reading)
            .filter(|previous| previous.cgroup_inode == cgroup_inode)?;
        let used = cpu.checked_sub(previous.cpu)?;
        let elapsed = at
            .checked_duration_since(previous.at)
            .filter(|elapsed| !elapsed.is_zero())?;
        Some(used.as_secs_f64() / elapsed.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tempfile::tempdir;

    use super::*;

    /// A container id of one repeated hex digit.
    fn id(digit: char) -> ContainerId {
        digit
            .to_string()
            .repeat(64)
            .parse()
            .expect("a full container id")
    }

    /// Writes a container's four cgroup files into `folder`.
    fn write_container(folder: &Path, memory_max: &str) {
        fs::create_dir_all(folder).expect("creates the folder");
        for (file, text) in [
            (
                "cpu.stat",
                "usage_usec 2500000\nuser_usec 2000000\nsystem_usec 500000\n",
            ),
            ("memory.current", "1048576\n"),
            (
                "memory.stat",
                "anon 524288\nfile 524288\ninactive_file 262144\n",
            ),
            ("memory.max", memory_max),
        ] {
            fs::write(folder.join(file), text).expect("writes the file");
        }
    }

    #[test]
    fn a_container_id_is_64_lowercase_hex_digits() {
        assert_eq!(id('a').to_string(), "a".repeat(64));
        for text in ["", &"a".repeat(63), &"A".repeat(64), &"../".repeat(21)] {
            assert!(text.parse::<ContainerId>().is_err(), "{text}");
        }
    }

    #[test]
    fn a_containers_folder_is_found_under_either_docker_cgroup_driver() {
        let dir = tempdir().expect("a temporary folder");
        let root = dir.path();
        write_container(
            &root.join(format!("system.slice/docker-{}.scope", id('a'))),
            "4294967296\n",
        );
        write_container(&root.join(format!("docker/{}", id('b'))), "max\n");
        let containers = ContainerIds {
            collector: Some(id('a')),
            clickhouse: Some(id('b')),
            postgres: Some(id('c')),
        };
        let [_, collector, clickhouse, postgres] = read_parts(&containers, root);

        // 1 MiB less its 256 KiB of inactive file cache.
        let usage = |limit, folder: &str| PartUsage {
            cpu: Duration::from_millis(2500),
            memory_bytes: 786_432,
            memory_limit_bytes: limit,
            cgroup_inode: Some(fs::metadata(root.join(folder)).expect("a folder").ino()),
        };
        let systemd = format!("system.slice/docker-{}.scope", id('a'));
        let cgroupfs = format!("docker/{}", id('b'));
        assert_eq!(
            collector,
            (Part::Collector, Ok(usage(Some(4_294_967_296), &systemd)))
        );
        assert_eq!(clickhouse, (Part::ClickHouse, Ok(usage(None, &cgroupfs))));
        assert_eq!(postgres, (Part::Postgres, Err(UnreadReason::NoCgroup)));
    }

    #[test]
    fn a_part_without_a_container_or_cgroup_v2_or_a_whole_file_goes_unread() {
        // A cgroup v1 host keeps a controller's folders under its own name.
        let dir = tempdir().expect("a temporary folder");
        let root = dir.path();
        write_container(&root.join(format!("memory/docker/{}", id('a'))), "max\n");
        // A container whose `memory.stat` lacks `inactive_file`.
        let truncated = root.join(format!("docker/{}", id('b')));
        write_container(&truncated, "max\n");
        fs::write(truncated.join("memory.stat"), "anon 1\n").expect("writes the file");
        let containers = ContainerIds {
            collector: None,
            clickhouse: Some(id('a')),
            postgres: Some(id('b')),
        };
        let [_, collector, clickhouse, postgres] = read_parts(&containers, root);
        assert_eq!(collector, (Part::Collector, Err(UnreadReason::NotRunning)));
        assert_eq!(clickhouse, (Part::ClickHouse, Err(UnreadReason::NoCgroup)));
        assert_eq!(postgres, (Part::Postgres, Err(UnreadReason::Unreadable)));
    }

    #[test]
    fn each_file_parses_its_own_format() {
        let stat = "usage_usec_total 9\nusage_usec 1500\n";
        assert_eq!(keyed_value(stat, "usage_usec"), Some(1500));
        assert_eq!(keyed_value("usage_usec many\n", "usage_usec"), None);
        assert_eq!(memory_limit("max\n"), Ok(None));
        assert_eq!(memory_limit("536870912\n"), Ok(Some(536_870_912)));
        assert!(memory_limit("lots\n").is_err());
        let status = "Name:\tscry\nVmRSS:\t   20480 kB\nThreads:\t9\n";
        assert_eq!(resident_bytes(status), Some(20_971_520));
        assert_eq!(resident_bytes("VmRSS:\t20480 MB\n"), None);
    }

    /// A reading of `cpu_millis` of CPU time from the cgroup folder of inode `cgroup_inode`.
    fn used(cpu_millis: u64, cgroup_inode: u64) -> PartUsage {
        PartUsage {
            cpu: Duration::from_millis(cpu_millis),
            memory_bytes: 1,
            memory_limit_bytes: None,
            cgroup_inode: Some(cgroup_inode),
        }
    }

    #[test]
    fn cores_are_cpu_time_over_wall_time_since_the_previous_reading() {
        let mut clocks = CpuClocks::default();
        #[expect(
            clippy::disallowed_methods,
            reason = "any instant serves; the readings are offsets from it"
        )]
        let start = Instant::now();
        let later = |seconds| start + Duration::from_secs(seconds);
        assert_eq!(clocks.advance(Part::Postgres, used(4000, 7), start), None);
        assert_eq!(
            clocks.advance(Part::Postgres, used(6500, 7), later(10)),
            Some(0.25)
        );
        // Another part's first reading is its own.
        assert_eq!(clocks.advance(Part::Collector, used(0, 9), later(10)), None);
        // A restarted container's counter starts again, and the next reading counts from it.
        assert_eq!(
            clocks.advance(Part::Postgres, used(1000, 7), later(20)),
            None
        );
        assert_eq!(
            clocks.advance(Part::Postgres, used(21_000, 7), later(30)),
            Some(2.0)
        );
        assert_eq!(
            clocks.advance(Part::Postgres, used(22_000, 7), later(30)),
            None
        );
    }

    #[test]
    fn cores_start_again_when_a_container_restarts_past_its_previous_cpu_time() {
        let mut clocks = CpuClocks::default();
        #[expect(
            clippy::disallowed_methods,
            reason = "any instant serves; the readings are offsets from it"
        )]
        let start = Instant::now();
        let later = |seconds| start + Duration::from_secs(seconds);
        assert_eq!(clocks.advance(Part::Postgres, used(1000, 7), start), None);
        // Restarted under the same id, whether read in between or not, its new cgroup has used
        // more CPU time than the old one had.
        assert_eq!(
            clocks.advance(Part::Postgres, used(1500, 8), later(30)),
            None
        );
        assert_eq!(
            clocks.advance(Part::Postgres, used(4000, 8), later(40)),
            Some(0.25)
        );
    }

    proptest! {
        #[test]
        fn parsing_any_file_never_panics(text in ".*") {
            let _ = keyed_value(&text, "usage_usec");
            let _ = memory_limit(&text);
            let _ = resident_bytes(&text);
            let _ = text.parse::<ContainerId>();
        }
    }
}
