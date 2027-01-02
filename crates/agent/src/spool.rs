//! The spool: hook and live records, and the OTLP requests the agent couldn't forward, wait on
//! disk until the collector acknowledges them, so neither a down agent or collector nor a restart
//! loses one.
//!
//! An agent's spool is the folder [`spool_dir`] names for its hook port, which `scry hook` finds
//! from the port it is given. Only the agent's start creates it, and `scry hook`, which may run
//! before any agent did; the agent's writes never do, so a spool deleted under a running agent
//! stays deleted. Each record is one file, written under a temporary name starting with `.` and
//! renamed into place, so a reader never sees half of one and concurrent writers never
//! interleave. It holds a JSON header line, then the record's body bytes unchanged: an OTLP
//! request's body is its protobuf encoding as received, before the envelope and the sanitizer.
//! The agent writes every hook and live record there before queueing it, and an OTLP request it
//! can't forward yet or whose forward failed with an error a retry can pass. `scry hook` writes
//! each payload there as a file of its own, whether an agent runs or not: no hook waits for another
//! or for the agent, whatever state either is in. The reader sends the files in name order,
//! which is the order they were written in, hook and live records to the delivery and OTLP
//! requests to the resender (`crate::receive::resend`), and each deletes a file once the
//! collector acknowledges it, so a restart sends every file still there again: a record is sent
//! at least once and never lost while it is on disk. OTLP requests wait while the resender's
//! queue is full and hook and live records go on past them, so an OTLP backlog delays no hook.
//! The agent's write syncs its file and then the folder before it returns, as the cursor file's
//! save does, and its start syncs the entries that name the spool's folders, so a record the agent
//! acknowledged survives a host crash once the state folder itself is on disk, as the
//! cursor file does. A folder sync that fails after the rename is logged at warn and keeps the
//! record, since the reader may already be sending it. `scry hook` syncs nothing, because a sync
//! can take longer than a harness may wait for it: a host crash can lose what it wrote in the last
//! seconds, as it can the harness's own transcript. Before writing any bytes the agent adds the
//! complete file's hash to its temporary name. If it exits before publication, the reader can send
//! a verified file in place and keep it until acknowledgement. `scry hook` leaves out the hash,
//! which would take too long for 16 MiB, so what a killed one left is deleted and counted.
//!
//! A hook record's name ends in its length, so `scry hook` learns from one listing what the hook
//! records take, and refuses a payload that would bring them over [`HOOK_SPOOL_BYTES_MAX`]. The
//! other records' names end in their kind. A record that is shorter than its name says lost its end
//! in a crash of the host: it is rejected.
//!
//! A write is refused while the state disk has less than 1 GiB free for an OTLP request, or 64 MiB
//! for a hook or live record, and fails when the disk is full; either is counted with its reason.
//! `scry hook` lives for one payload and can't keep a count, so it adds a byte to a tally named for
//! the reason, whose length the reader counts, or leaves an empty marker when the tally can't be
//! written. Both stay until the collector took a report that counts them (`crate::report`), so an
//! agent that is killed in between counts them again. A file the reader rejects is counted once it
//! is deleted, so one that can't be deleted is counted once, when it finally goes.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustc_hash::FxHashMap;
use rustix::fs::{AtFlags, CWD, StatxFlags, statx};
use rustix::io::Errno;
use rustix::process::{Pid, getpid, test_kill_process};
use scry_pipeline::{
    Captured, DatabaseCursor, Harness, NewerFormatError, Position, SinkClosedError,
};
use scry_schema::{AttributeKey, HarnessKind, HookId, Sha256Hash, StreamName};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{Notify, mpsc, watch};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, warn};
use uuid::Uuid;

use crate::deliver::{Kept, Queued};
use crate::disk::{DISK_FREE_BYTES_MIN, RECORD_FREE_BYTES_MIN, free_bytes_on};
use crate::hook::HOOK_PAYLOAD_LIMIT_BYTES;
use crate::hook_states::HookStates;
use crate::receive::{OtlpRequest, SpooledRequest};
use crate::report::{Counts, DropReason, OtlpSignal};
use crate::tail::unix_nanos_now;
use crate::{AgentError, SessionStates, StateError};

/// How often the spool is listed for records another process wrote, such as `scry hook`'s.
pub(crate) const POLL: Duration = Duration::from_secs(1);

/// The extension of a record file.
const RECORD_EXTENSION: &str = "record";
/// The extensions of a live record and of an OTLP request, which `scry hook` leaves out of the hooks'
/// limit.
const LIVE_EXTENSION: &str = "live.record";
const OTLP_EXTENSION: &str = "otlp.record";
const RECORD_FORMAT: u64 = 1;
/// Decimal digits reserved for the nanosecond timestamp in a sortable file name.
const TIMESTAMP_WIDTH: usize = 20;
/// The extension of a `scry hook` marker file, after the drop reason.
const MARKER_EXTENSION: &str = "dropped";
/// The name of a tally before the drop reason, where a marker has its time and id.
const TALLY_STEM: &str = "hooks";
/// The name of a tally before the drop reason once it is counted, which no hook adds to.
const COUNTED_TALLY_STEM: &str = "hooks-counted";
/// The most the waiting hook records take on the disk, in bytes. `scry hook` lists them each time,
/// and this is also at most 25,000 files, which takes it about 5 ms.
const HOOK_SPOOL_BYTES_MAX: u64 = 100_000_000;
/// The smallest part of a disk a file takes, in bytes, on the common file systems.
const DISK_BLOCK_BYTES: u64 = 4096;
/// Check for interrupted writes well after `scry hook`'s two-second deadline.
const TEMPORARY_AGE_MAX: Duration = Duration::from_secs(60);
/// How long a hook waits before [`hook_backlog`] counts it.
const BACKLOG_AGE_MIN: Duration = Duration::from_secs(60);

/// The spool folder of the agent whose hook receiver listens on `hook_port`.
///
/// It is under `scry_state_dir`, scry's state folder, which holds every site's agent folder and
/// spool. `scry hook` knows only the port, and one port belongs to one running agent.
pub fn spool_dir(scry_state_dir: &Path, hook_port: u16) -> PathBuf {
    scry_state_dir.join("spool").join(hook_port.to_string())
}

/// Only the reader can leave an inaccessible record for another attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpoolAction {
    /// Start delivery.
    Read,
    /// Remove the entire spool.
    Delete,
}

/// Checks every record before the command can change the state folder. Interrupted writes
/// count too, since recovery may send or delete them.
pub fn check_spool_format(dir: &Path, action: SpoolAction) -> Result<(), StateError> {
    let unreadable = |source| StateError::Read {
        path: dir.to_owned(),
        source,
    };
    let entries = match fs::read_dir(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        listed => listed.map_err(unreadable)?,
    };
    for entry in entries {
        let entry = entry.map_err(unreadable)?;
        if !matches!(
            SpoolFile::of(&entry.file_name()),
            Some(SpoolFile::Record | SpoolFile::Temporary(_))
        ) {
            continue;
        }
        let kind = match entry.file_type() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            kind => kind.map_err(unreadable)?,
        };
        if !kind.is_file() {
            return Err(StateError::Read {
                path: entry.path(),
                source: io::Error::other("expected a regular spool file"),
            });
        }
        match check_record_format(&entry.path()) {
            Err(StateError::Read { path, source }) if action == SpoolAction::Read => {
                debug!(path = %path.display(), %source, "spool read deferred");
            }
            checked => checked?,
        }
    }
    Ok(())
}

fn check_record_format(path: &Path) -> Result<(), StateError> {
    let mut line = Vec::new();
    match fs::File::open(path)
        .and_then(|file| io::BufReader::new(file).read_until(b'\n', &mut line))
    {
        // A hook may have just published its temporary file under the final name.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(StateError::Read {
                path: path.to_owned(),
                source,
            });
        }
        Ok(_) => NewerFormatError::check(path, &line, RECORD_FORMAT)?,
    }
    Ok(())
}

/// Spools a hook payload into `dir`, creating `dir`, for the agent to take, now or once it is back.
/// `received_unix_nanos`, when the payload was read, becomes its observed time.
///
/// A payload over [`HOOK_PAYLOAD_LIMIT_BYTES`], hook records that take 100 MB, a disk with less than
/// 64 MiB free and a failed write are each tallied for the agent to count instead. Never fails, so
/// the hook still exits 0.
pub fn spool_hook(
    dir: &Path,
    kind: HarnessKind,
    hook_id: HookId,
    received_unix_nanos: u64,
    payload: &[u8],
) {
    // Without a private folder we can't safely write even the tally.
    if create_dir(dir).is_err() {
        return;
    }
    let written = if payload.len() > HOOK_PAYLOAD_LIMIT_BYTES {
        Err(DropReason::TooLarge)
    // A disk that can't be read is tried anyway: the write tells.
    } else if free_bytes_on(dir.to_owned())()
        .is_ok_and(|free_bytes| free_bytes < RECORD_FREE_BYTES_MIN)
    {
        Err(DropReason::StateDiskFull)
    } else {
        let header = Header {
            format: None,
            observed_unix_nanos: received_unix_nanos,
            origin: Origin::Hook { kind, hook_id },
        };
        header_line(&header).and_then(|line| {
            let name = record_name(&header, line.len() + payload.len());
            let waiting = waiting_bytes(dir).map_err(|error| write_failure(error.kind()))?;
            // Hooks that write at the same moment don't count each other.
            if waiting.saturating_add(hook_bytes(&name).expect("a hook name"))
                > HOOK_SPOOL_BYTES_MAX
            {
                return Err(DropReason::HookSpoolFull);
            }
            publish(dir, &name, [&line, payload], false)
        })
    };
    if let Err(reason) = written {
        mark(dir, reason);
    }
}

/// Tallies in `dir`, creating `dir`, a hook payload over [`HOOK_PAYLOAD_LIMIT_BYTES`] that
/// `scry hook` dropped before reading all of it, which the agent counts. Never fails, so the hook
/// still exits 0.
pub fn mark_too_large(dir: &Path) {
    if create_dir(dir).is_ok() {
        mark(dir, DropReason::TooLarge);
    }
}

/// Adds one to the tally in `dir` of hook payloads dropped for `reason`, which stays one file however
/// many are dropped.
fn mark(dir: &Path, reason: DropReason) {
    if add_to(&dir.join(format!("{TALLY_STEM}.{reason}.{MARKER_EXTENSION}"))).is_err() {
        // An empty marker needs no room on a full disk. One that can't be written either leaves the
        // drop uncounted: nothing else can count it.
        let _ = fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(SpoolFile::marker_name(reason)));
    }
}

/// Adds a byte to the tally at `path`. Hooks share its lock, which only keeps the reader from
/// counting it meanwhile, and none waits for it.
fn add_to(path: &Path) -> io::Result<()> {
    let mut tally = fs::File::options()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    tally.try_lock_shared()?;
    tally_length(path, &tally)?;
    tally.write_all(b"\n")
}

/// A reader can rename the tally between open and lock. Another hook can then reuse its name.
fn tally_length(path: &Path, tally: &fs::File) -> io::Result<u64> {
    let opened = tally.metadata()?;
    if fs::metadata(path)?.ino() != opened.ino() {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(opened.len())
}

/// A partial listing cannot tell a hook whether there is room for it.
fn waiting_bytes(dir: &Path) -> io::Result<u64> {
    let mut bytes = 0_u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name
            .to_str()
            .filter(|name| name.ends_with(RECORD_EXTENSION))
        else {
            continue;
        };
        let size = if let Some(size) = hook_bytes(name) {
            size
        } else if name.ends_with(LIVE_EXTENSION) || name.ends_with(OTLP_EXTENSION) {
            0
        } else {
            // v0.1.0-alpha.2 named every record alike. What it left is rare, so its size is asked.
            match entry.metadata() {
                Ok(metadata) => on_disk(metadata.len()).unwrap_or(u64::MAX),
                // The reader took it.
                Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
                Err(error) => return Err(error),
            }
        };
        bytes = bytes.saturating_add(size);
        // That scry had no limit, so there can be far more files than it takes to know.
        if bytes > HOOK_SPOOL_BYTES_MAX {
            break;
        }
    }
    Ok(bytes)
}

/// What `scry hook` left in its spool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HookBacklog {
    /// The hooks that have waited for more than a minute, where a running scry takes each within a
    /// second.
    pub waiting: u64,
    /// The drops no report has told of yet.
    pub dropped: u64,
    /// When the first of them was left, where the file system keeps it.
    pub dropped_since_unix_seconds: Option<i64>,
}

/// Counts what `scry hook` left in the spool folder `dir`, from its files' names and the drops'
/// metadata.
///
/// # Errors
///
/// When `dir` exists but can't be read.
pub fn hook_backlog(dir: &Path) -> io::Result<HookBacklog> {
    let mut backlog = HookBacklog::default();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // No hook has run.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(backlog),
        Err(error) => return Err(error),
    };
    let waits_since = u128::from(unix_nanos_now()).saturating_sub(BACKLOG_AGE_MIN.as_nanos());
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        match SpoolFile::of(&name) {
            Some(SpoolFile::Record) => {
                let is_waiting = name
                    .to_str()
                    .filter(|name| hook_length(name).is_some())
                    .and_then(|name| name.get(..TIMESTAMP_WIDTH)?.parse::<u128>().ok())
                    .is_some_and(|written_at| written_at < waits_since);
                backlog.waiting += u64::from(is_waiting);
            }
            Some(SpoolFile::Marker(_)) => {
                let mask = StatxFlags::SIZE | StatxFlags::BTIME;
                let marked = match statx(CWD, entry.path(), AtFlags::empty(), mask) {
                    Ok(marked) => marked,
                    // Reported since the listing.
                    Err(Errno::NOENT) => continue,
                    Err(error) => return Err(error.into()),
                };
                backlog.dropped += if is_tally(&name) { marked.stx_size } else { 1 };
                // Not every file system keeps when a file was created.
                if StatxFlags::from_bits_retain(marked.stx_mask).contains(StatxFlags::BTIME) {
                    let since = marked.stx_btime.tv_sec;
                    let first = backlog.dropped_since_unix_seconds.get_or_insert(since);
                    *first = since.min(*first);
                }
            }
            Some(SpoolFile::Temporary(_)) | None => {}
        }
    }
    Ok(backlog)
}

/// Whether the marker file `name` is a tally, which holds a byte for each drop.
fn is_tally(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(TALLY_STEM.as_bytes())
}

/// The length the name of a hook record, finished or not, states; `None` for any other file.
fn hook_length(name: &str) -> Option<u64> {
    let stem = name.strip_suffix(RECORD_EXTENSION)?.strip_suffix('.')?;
    stem.rsplit_once('.')?.1.parse().ok()
}

/// What the hook record `name`, finished or not, takes on the disk; `None` for any other file.
fn hook_bytes(name: &str) -> Option<u64> {
    on_disk(hook_length(name)?)
}

/// What a file of `length` bytes takes on the disk.
const fn on_disk(length: u64) -> Option<u64> {
    length.checked_next_multiple_of(DISK_BLOCK_BYTES)
}

/// Whether `name` is a whole hook record's.
pub(crate) fn is_hook_record(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| !name.starts_with('.') && hook_bytes(name).is_some())
}

/// What a record file's header line says about its record.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    // Keep format 1 implicit on write. Earlier readers discard headers with extra fields.
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<u64>,
    /// When the record was received, which becomes a hook or live record's observed time: a hook
    /// payload carries no time of its own, and the raw tables time a record by it. An OTLP
    /// request's records keep their own times, so for it this only says when it was spooled.
    observed_unix_nanos: u64,
    origin: Origin,
}

/// Where a spooled record came from: exactly the records a spool keeps.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Origin {
    /// A hook payload, filed under its harness kind, because `scry hook` doesn't know the stream
    /// the kind's harness declares.
    Hook { kind: HarnessKind, hook_id: HookId },
    /// A live record a source captured, which no cursor can read again.
    Live {
        stream: StreamName,
        attributes: BTreeMap<AttributeKey, String>,
    },
    /// An OTLP request of `signal`, holding `records` harness records, that the agent couldn't
    /// forward when it arrived.
    Otlp { signal: OtlpSignal, records: u64 },
}

impl Origin {
    /// The harness records the file holds: one for a hook payload or a live record.
    fn records(&self) -> u64 {
        match self {
            Self::Hook { .. } | Self::Live { .. } => 1,
            Self::Otlp { records, .. } => *records,
        }
    }

    /// The free space below which the state disk doesn't take the file.
    const fn free_bytes_min(&self) -> u64 {
        match self {
            Self::Hook { .. } | Self::Live { .. } => RECORD_FREE_BYTES_MIN,
            Self::Otlp { .. } => DISK_FREE_BYTES_MIN,
        }
    }
}

/// Creates `dir` and the folders above it, readable by the owner only: spooled records hold
/// prompts and tool output.
fn create_dir(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let metadata = fs::symlink_metadata(dir)?;
    if !metadata.is_dir() || metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if metadata.mode() & 0o077 != 0 {
        let flags = rustix::fs::OFlags::DIRECTORY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC;
        let folder = rustix::fs::open(dir, flags, rustix::fs::Mode::empty())?;
        fs::File::from(folder).set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Syncs `folder`, so the entries just written in it survive a host crash. A failure is logged at
/// warn, above the default filter, since a crash can then lose a record, and isn't returned: the
/// record is already in place.
fn sync_folder(folder: &Path) {
    if let Err(error) = fs::File::open(folder).and_then(|folder| folder.sync_all()) {
        warn!(
            error = &error as &dyn std::error::Error,
            dir = %folder.display(),
            "a spool folder sync failed; its records may not survive a host crash"
        );
    }
}

/// A new file name in a spool: the time, so names sort in the order they were written, then a
/// random id, then `extension`.
fn file_name(extension: &str) -> String {
    #[expect(
        clippy::disallowed_methods,
        reason = "a spool file's name is unique per write; no record or id depends on it"
    )]
    let id = Uuid::new_v4();
    format!("{:0TIMESTAMP_WIDTH$}-{id}.{extension}", unix_nanos_now())
}

/// A record file's first line for `header`, its line end included.
fn header_line(header: &Header) -> Result<Vec<u8>, DropReason> {
    let mut line = serde_json::to_vec(header).map_err(|_| DropReason::SpoolWriteFailed)?;
    line.push(b'\n');
    Ok(line)
}

/// Gives the hook payload in `record`, a record file's bytes, to `states`, unless this agent reads
/// no such harness or a newer scry wrote it.
pub(crate) fn show_hook(record: &[u8], harnesses: &[Arc<dyn Harness>], states: &SessionStates) {
    let Some(line_end) = record.iter().position(|byte| *byte == b'\n') else {
        return;
    };
    let (line, payload) = record.split_at(line_end + 1);
    if let Ok(Header {
        observed_unix_nanos,
        origin: Origin::Hook { kind, hook_id },
        format,
    }) = serde_json::from_slice(line)
        && format.is_none_or(|version| version <= RECORD_FORMAT)
        && let Some(harness) = harnesses.iter().find(|harness| harness.def().kind == kind)
        && let Ok(nanos) = i64::try_from(observed_unix_nanos)
    {
        let at = chrono::DateTime::from_timestamp_nanos(nanos);
        states.hook(harness.as_ref(), payload, &hook_id, at);
    }
}

/// The name of the record file of `length` bytes for `header`. A hook record's is made of its receive
/// time and id, so one that the agent was sent over HTTP as well is one file.
fn record_name(header: &Header, length: usize) -> String {
    match &header.origin {
        Origin::Hook { hook_id, .. } if let Ok(id) = Uuid::parse_str(hook_id.as_str()) => format!(
            "{:0TIMESTAMP_WIDTH$}-{id}.{length}.{RECORD_EXTENSION}",
            header.observed_unix_nanos
        ),
        Origin::Hook { .. } => file_name(&format!("{length}.{RECORD_EXTENSION}")),
        Origin::Live { .. } => file_name(LIVE_EXTENSION),
        Origin::Otlp { .. } => file_name(OTLP_EXTENSION),
    }
}

/// Publishes a record in `dir` only after syncing the checksummed temporary file described
/// in the module documentation. A write failure returns the reason to count.
///
/// The final rename publishes the record, which the reader may send at once. A failed
/// folder sync then warns but leaves the published file in place.
fn write_record(dir: &Path, header: &Header, body: &[u8]) -> Result<(), DropReason> {
    let line = header_line(header)?;
    let name = record_name(header, line.len() + body.len());
    publish(dir, &name, [&line, body], true)?;
    sync_folder(dir);
    Ok(())
}

/// [`write_file`], with the reason to count when it fails.
fn publish(
    dir: &Path,
    name: &str,
    parts: [&[u8]; 2],
    is_kept_safe: bool,
) -> Result<(), DropReason> {
    write_file(dir, name, parts, is_kept_safe).map_err(|error| {
        debug!(
            error = &error as &dyn std::error::Error,
            dir = %dir.display(),
            "a spool write failed"
        );
        write_failure(error.kind())
    })
}

/// Why a spool write that failed with `kind` dropped its record: a full disk or quota is the
/// state disk's, anything else the write's own.
const fn write_failure(kind: io::ErrorKind) -> DropReason {
    match kind {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => DropReason::StateDiskFull,
        _ => DropReason::SpoolWriteFailed,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Writer {
    pid: Pid,
    incarnation: Option<[u8; 16]>,
}

impl Writer {
    fn current() -> Self {
        // The agent spools each hook in the same process. Read its birth identity once.
        static CURRENT: LazyLock<Writer> = LazyLock::new(|| {
            let pid = getpid();
            Writer {
                pid,
                incarnation: process_identity(pid),
            }
        });
        *CURRENT
    }

    fn has_exited(self) -> bool {
        if test_kill_process(self.pid) == Err(rustix::io::Errno::SRCH) {
            return true;
        }
        // A different process may now own this PID. If either probe is inconclusive, wait.
        self.incarnation.is_some_and(|original| {
            process_identity(self.pid).is_some_and(|current| current != original)
        })
    }
}

// Linux stat field 22 counts ticks since boot. The command in field 2 can contain
// spaces, parentheses and non-UTF-8 bytes, so start after its last closing parenthesis.
#[cfg(target_os = "linux")]
fn process_identity(pid: Pid) -> Option<[u8; 16]> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let command_end = stat.iter().rposition(|byte| *byte == b')')?;
    let fields = std::str::from_utf8(&stat[command_end + 1..]).ok()?;
    let start = fields
        .split_ascii_whitespace()
        .nth(19)?
        .parse::<u64>()
        .ok()?;
    let mut boot = fs::read("/proc/sys/kernel/random/boot_id").ok()?;
    boot.extend_from_slice(&start.to_le_bytes());
    Sha256::digest(&boot)[..16].try_into().ok()
}

#[cfg(target_os = "macos")]
fn process_identity(pid: Pid) -> Option<[u8; 16]> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = i32::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
    #[expect(
        unsafe_code,
        reason = "macOS exposes process start time through libproc"
    )]
    // SAFETY: the buffer is aligned and sized for PROC_PIDTBSDINFO. Only a full
    // response initializes the structure we read; short reads and errors defer recovery.
    let info = unsafe {
        let read = libc::proc_pidinfo(
            pid.as_raw_nonzero().get(),
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        );
        if read != size {
            return None;
        }
        info.assume_init()
    };
    let mut start = [0; 16];
    start[..8].copy_from_slice(&info.pbi_start_tvsec.to_le_bytes());
    start[8..].copy_from_slice(&info.pbi_start_tvusec.to_le_bytes());
    Some(start)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process_identity(_pid: Pid) -> Option<[u8; 16]> {
    None
}

// Unpadded URL-safe base64 fits the writer and full record digest in eCryptfs's
// 143-byte name limit even with a ten-digit PID.
fn temporary_path(dir: &Path, name: &str, writer: Writer, phase: &str) -> PathBuf {
    let pid = writer.pid;
    match writer.incarnation {
        Some(id) => dir.join(format!(
            ".{pid}-{}.{phase}.{name}",
            URL_SAFE_NO_PAD.encode(id)
        )),
        None => dir.join(format!(".{pid}.{phase}.{name}")),
    }
}

fn pending_path(dir: &Path, name: &str, writer: Writer) -> PathBuf {
    temporary_path(dir, name, writer, "pending")
}

/// The path `name` has once its hash is known. A hook record's length has no room beside the hash, and
/// nothing needs it there: a file recovered under this name is sent in place.
fn checksummed_path(dir: &Path, name: &str, writer: Writer, parts: [&[u8]; 2]) -> PathBuf {
    let stem = name.split_once('.').map_or(name, |(stem, _)| stem);
    let name = &format!("{stem}.{RECORD_EXTENSION}");
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    temporary_path(dir, name, writer, &URL_SAFE_NO_PAD.encode(hash.finalize()))
}

/// Writes the record `name` of `parts` in `dir` under a temporary name, then publishes it. One that
/// `is_kept_safe` has its hash in that name and is synced first, which takes longer than a harness
/// may wait for its hook.
fn write_file(dir: &Path, name: &str, parts: [&[u8]; 2], is_kept_safe: bool) -> io::Result<()> {
    let writer = Writer::current();
    let mut temporary = pending_path(dir, name, writer);
    let published = dir.join(name);

    let mut file = fs::File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temporary)?;
    let named = if is_kept_safe {
        let checksummed = checksummed_path(dir, name, writer, parts);
        fs::rename(&temporary, &checksummed).map(|()| temporary = checksummed)
    } else {
        Ok(())
    };
    let [line, body] = parts;
    let written = named
        .and_then(|()| file.write_all(line))
        .and_then(|()| file.write_all(body))
        .and_then(|()| {
            if is_kept_safe {
                file.sync_all()?;
            }
            fs::rename(&temporary, published)
        });
    if written.is_err() {
        let _ = fs::remove_file(temporary);
    }
    written
}

/// The agent's side of its spool: writes records into it, counts what it refuses and wakes the
/// reader after each write.
#[derive(Clone, Debug)]
pub(crate) struct Spool {
    dir: Arc<Path>,
    /// The state disk's guard's reading; `None` while that guard is off.
    state_disk_free_bytes: Option<watch::Receiver<u64>>,
    /// The agent's counts, which every refused write and every file the reader rejects adds to.
    counts: Arc<Counts>,
    written: Arc<Notify>,
}

impl Spool {
    pub(crate) fn new(
        dir: PathBuf,
        state_disk_free_bytes: Option<watch::Receiver<u64>>,
        counts: Arc<Counts>,
    ) -> Self {
        Self {
            dir: dir.into(),
            state_disk_free_bytes,
            counts,
            written: Arc::new(Notify::new()),
        }
    }

    /// Creates the spool folder at start, so `scry hook` and the reader find it before the first
    /// write. A folder that can't be created is logged, and every write fails until it exists.
    pub(crate) async fn create(&self) {
        let dir = Arc::clone(&self.dir);
        let created = tokio::task::spawn_blocking(move || {
            create_dir(&dir)?;
            // The entries that name the spool and the folder of every spool, which `scry hook` may
            // have created unsynced, so a record synced into `dir` is reachable after a crash.
            dir.ancestors().skip(1).take(2).for_each(sync_folder);
            io::Result::Ok(())
        })
        .await
        .expect("creating a folder doesn't panic");
        if let Err(error) = created {
            error!(
                error = &error as &dyn std::error::Error,
                dir = %self.dir.display(),
                "cannot create the spool folder; spool writes fail until it exists"
            );
        }
    }

    /// The spool's folder.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Makes the reader look for new records now.
    pub(crate) fn wake_reader(&self) {
        self.written.notify_one();
    }

    /// Counts a record dropped before it reached the spool.
    pub(crate) fn count_drop(&self, reason: DropReason) {
        self.counts.count_drop(reason);
    }

    /// Spools a hook payload for `kind`'s hook stream, which `scry hook` received at
    /// `observed_unix_nanos`; the reason, already counted, when it isn't spooled.
    pub(crate) async fn write_hook(
        &self,
        kind: HarnessKind,
        hook_id: HookId,
        observed_unix_nanos: u64,
        payload: Bytes,
    ) -> Result<(), DropReason> {
        let origin = Origin::Hook { kind, hook_id };
        self.write(origin, observed_unix_nanos, payload).await
    }

    /// Spools an OTLP request of `signal` holding `records` harness records, from `body`, its
    /// protobuf encoding; the reason, with its records counted, when it isn't spooled.
    pub(crate) async fn write_otlp(
        &self,
        signal: OtlpSignal,
        records: u64,
        body: Vec<u8>,
    ) -> Result<(), DropReason> {
        let origin = Origin::Otlp { signal, records };
        self.write(origin, unix_nanos_now(), Bytes::from(body))
            .await
    }

    /// Spools a live record a source captured, received at `observed_unix_nanos`; the reason,
    /// already counted, when it isn't spooled.
    async fn write_live(
        &self,
        record: Captured,
        observed_unix_nanos: u64,
    ) -> Result<(), DropReason> {
        let Captured {
            stream,
            body,
            position: _,
            attributes,
        } = record;
        let origin = Origin::Live { stream, attributes };
        self.write(origin, observed_unix_nanos, Bytes::from(body))
            .await
    }

    /// Writes one file received at `observed_unix_nanos` from `origin`, unless the state disk is
    /// too low for it; the reason, with the origin's records counted here, when it isn't spooled.
    async fn write(
        &self,
        origin: Origin,
        observed_unix_nanos: u64,
        body: Bytes,
    ) -> Result<(), DropReason> {
        let records = origin.records();
        let is_disk_low = self
            .state_disk_free_bytes
            .as_ref()
            .is_some_and(|free_bytes| *free_bytes.borrow() < origin.free_bytes_min());
        let written = if is_disk_low {
            Err(DropReason::StateDiskFull)
        } else {
            let header = Header {
                format: None,
                observed_unix_nanos,
                origin,
            };
            let dir = Arc::clone(&self.dir);
            let reader = Arc::clone(&self.written);
            tokio::task::spawn_blocking(move || {
                let written = write_record(&dir, &header, &body);
                // Here, since a hook that stops waiting for the answer ends the call around this.
                if written.is_ok() {
                    reader.notify_one();
                }
                written
            })
            .await
            .expect("a spool write doesn't panic")
        };
        if let Err(reason) = written {
            self.counts.count_drops(reason, records);
        }
        written
    }

    /// The reader of this spool, which sends its hook and live records to `sink`, a hook record
    /// on the stream `streams` holds for its kind, and its OTLP requests to `resend_sink`.
    pub(crate) fn reader(
        &self,
        streams: FxHashMap<HarnessKind, StreamName>,
        sink: mpsc::Sender<Queued>,
        resend_sink: mpsc::Sender<SpooledRequest>,
    ) -> Reader {
        Reader {
            dir: Arc::clone(&self.dir),
            streams,
            written: Arc::clone(&self.written),
            sink,
            resend_sink,
            counts: Arc::clone(&self.counts),
            sent: BTreeSet::new(),
            waiting: BTreeSet::new(),
            hook_states: None,
        }
    }

    /// [`Self::reader`] for a spool that holds no OTLP requests, such as a hook receiver's in a
    /// test: nothing resends.
    #[cfg(test)]
    pub(crate) fn reader_without_resend(
        &self,
        streams: FxHashMap<HarnessKind, StreamName>,
        sink: mpsc::Sender<Queued>,
    ) -> Reader {
        self.reader(streams, sink, mpsc::channel(1).0)
    }

    /// Spools each live record one source captures and queues its database records on `sink`,
    /// each received when it arrives here, until cancelled, until the source stopped or until
    /// the delivery stops taking records: a database record can be read again from its cursor,
    /// so only live records wait on disk. Once it stops, it spools every live record still
    /// waiting, so a stop loses none. Each source has a router of its own, so one waiting on a
    /// full delivery queue delays no other source's live records.
    pub(crate) async fn route(
        self,
        mut captured: mpsc::Receiver<Captured>,
        sink: mpsc::Sender<Queued>,
        cancel: CancellationToken,
    ) -> Result<(), AgentError> {
        loop {
            let record = tokio::select! {
                () = cancel.cancelled() => break,
                record = captured.recv() => record,
            };
            let Some(record) = record else {
                return Ok(());
            };
            let observed_unix_nanos = unix_nanos_now();
            let kept = match &record.position {
                Position::Live => {
                    // A refusal is counted by the write.
                    let _ = self.write_live(record, observed_unix_nanos).await;
                    continue;
                }
                Position::Database {
                    partition,
                    watermark,
                } => Kept::Database(DatabaseCursor {
                    stream: record.stream.clone(),
                    partition: partition.clone(),
                    watermark: watermark.clone(),
                }),
                // Only the hook receiver captures hook records, and it spools them itself.
                Position::Hook { .. } => continue,
            };
            let queued = Queued {
                record,
                observed_unix_nanos,
                kept,
            };
            // A full delivery queue holds the source's live records behind this one, so a stop
            // ends the wait.
            let sent = tokio::select! {
                () = cancel.cancelled() => break,
                sent = sink.send(queued) => sent,
            };
            if sent.is_err() {
                break;
            }
        }
        self.spool_waiting(captured).await;
        Ok(())
    }

    /// Spools every live record still in `captured` once routing stopped, and stops the sources
    /// sending more.
    async fn spool_waiting(&self, mut captured: mpsc::Receiver<Captured>) {
        captured.close();
        while let Some(record) = captured.recv().await {
            match record.position {
                Position::Live => {
                    let _ = self.write_live(record, unix_nanos_now()).await;
                }
                // A database record is read again from its cursor.
                Position::Database { .. } | Position::Hook { .. } => {}
            }
        }
    }
}

/// What a file in a spool is, by its name.
#[derive(Debug, PartialEq, Eq)]
enum SpoolFile {
    Record,
    /// A record still being written, or one whose writer died before renaming it. A broken
    /// name has no proof of completeness.
    Temporary(Option<PendingRecord>),
    /// Drops `scry hook` left to count; a marker naming no known reason counts as unreadable.
    Marker(DropReason),
}

#[derive(Debug, PartialEq, Eq)]
struct PendingRecord {
    writer: Writer,
    digest: Option<Sha256Hash>,
    published: OsString,
}

impl PendingRecord {
    fn from_name(name: &str) -> Option<Self> {
        let (writer, rest) = name.strip_prefix('.')?.split_once('.')?;
        let (pid, incarnation) = match writer.split_once('-') {
            Some((pid, id)) => (pid, Some(URL_SAFE_NO_PAD.decode(id).ok()?.try_into().ok()?)),
            None => (writer, None),
        };
        let pid = i32::try_from(pid.parse::<u32>().ok()?).ok()?;
        let (digest, published) = rest.split_once('.')?;
        let (timestamp, id) = published.split_once('-')?;
        if timestamp.len() != TIMESTAMP_WIDTH
            || !timestamp.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        Uuid::parse_str(id.split_once('.')?.0).ok()?;
        Some(Self {
            writer: Writer {
                pid: Pid::from_raw(pid)?,
                incarnation,
            },
            digest: URL_SAFE_NO_PAD
                .decode(digest)
                .ok()
                .and_then(|bytes| bytes.try_into().ok())
                .map(Sha256Hash::from_bytes),
            published: published.into(),
        })
    }
}

impl SpoolFile {
    /// What the file named `name` is; `None` for a name no writer gives.
    fn of(name: &OsStr) -> Option<Self> {
        let name = name.to_str()?;
        match name.rsplit_once('.')? {
            (stem, RECORD_EXTENSION) if stem.starts_with('.') => {
                Some(Self::Temporary(PendingRecord::from_name(name)))
            }
            (stem, _) if stem.starts_with('.') => None,
            (_, RECORD_EXTENSION) => Some(Self::Record),
            (stem, MARKER_EXTENSION) => {
                let reason = stem
                    .rsplit_once('.')
                    .and_then(|(_, reason)| reason.parse().ok());
                Some(Self::Marker(reason.unwrap_or(DropReason::SpoolUnreadable)))
            }
            _ => None,
        }
    }

    /// A new marker file's name for a drop of `reason`, which [`Self::of`] reads back.
    fn marker_name(reason: DropReason) -> String {
        file_name(&format!("{reason}.{MARKER_EXTENSION}"))
    }
}

/// Sends a spool's records to the delivery and its OTLP requests to the resender, about once a
/// second and after each write.
pub(crate) struct Reader {
    dir: Arc<Path>,
    /// Each harness kind's declared hook stream.
    streams: FxHashMap<HarnessKind, StreamName>,
    written: Arc<Notify>,
    sink: mpsc::Sender<Queued>,
    resend_sink: mpsc::Sender<SpooledRequest>,
    counts: Arc<Counts>,
    /// Record files sent, and markers and tallies counted, that aren't deleted yet, so a later
    /// listing doesn't take them again: a record the collector refused for good waits for the next
    /// start.
    sent: BTreeSet<OsString>,
    /// OTLP files met while the resender's queue was full, whose bodies aren't read until it has
    /// room.
    waiting: BTreeSet<OsString>,
    /// Who is given each hook record before it is sent.
    hook_states: Option<Arc<HookStates>>,
}

#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error(transparent)]
    Closed(#[from] SinkClosedError),
    #[error(transparent)]
    Newer(#[from] NewerFormatError),
}

impl Reader {
    /// Sends each hook record only once `hook_states` was given it.
    pub(crate) fn after(mut self, hook_states: Arc<HookStates>) -> Self {
        self.hook_states = Some(hook_states);
        self
    }

    /// Reads until cancelled or a queue closes. A newer record stops the agent.
    pub(crate) async fn run(mut self, cancel: CancellationToken) -> Result<(), AgentError> {
        loop {
            match self.read_new().await {
                Ok(()) => {}
                Err(ReadError::Closed(_)) => return Ok(()),
                Err(ReadError::Newer(error)) => return Err(error.into()),
            }
            tokio::select! {
                () = cancel.cancelled() => return Ok(()),
                () = self.written.notified() => {}
                () = tokio::time::sleep(POLL) => {}
            }
        }
    }

    /// Sends each record file not sent yet, in name order, counts the markers and tallies
    /// `scry hook` left, and recovers complete files of writers that died. A spool that
    /// can't be listed is tried again at the next read. Stops for a newer format or a closed queue.
    async fn read_new(&mut self) -> Result<(), ReadError> {
        let mut names = match self.list().await {
            Ok(names) => names,
            Err(error) => {
                debug!(dir = %self.dir.display(), %error, "the spool not listed this read");
                return Ok(());
            }
        };
        // A sent file that is gone was acknowledged, and its name may come again.
        self.sent.retain(|name| names.contains(name));
        self.waiting.retain(|name| names.contains(name));
        // Once one OTLP file waits for room, every later one waits too, so they go oldest first.
        let mut is_resend_full = false;
        // Temporary names sort before the timestamps. Schedule recovery by the name
        // they would have had, but keep their actual path through acknowledgement.
        let mut scheduled = FxHashMap::<OsString, (OsString, PendingRecord)>::default();
        while let Some(name) = names.pop_first() {
            if let Some((temporary, pending)) = scheduled.remove(&name) {
                // Only verified OTLP files enter waiting. Recheck the digest when
                // there is room to send, not on each poll during a collector outage.
                if self.waiting.contains(&temporary) && self.is_resend_full(is_resend_full) {
                    is_resend_full = true;
                    continue;
                }
                let path = self.dir.join(&temporary);
                if let Some(verified) = self.recover(path, pending).await {
                    is_resend_full = self
                        .send_record(temporary, &verified, is_resend_full)
                        .await?;
                }
                continue;
            }
            if self.sent.contains(&name)
                || self
                    .hook_states
                    .as_ref()
                    .is_some_and(|hooks| is_hook_record(&name) && !hooks.has_shown(&name))
            {
                continue;
            }
            let path = self.dir.join(&name);
            match SpoolFile::of(&name) {
                Some(SpoolFile::Record) => {
                    is_resend_full = self.send_record(name, &path, is_resend_full).await?;
                }
                Some(SpoolFile::Marker(reason)) => self.count_marked(&path, reason).await,
                Some(SpoolFile::Temporary(pending)) if is_recovery_due(&path).await => {
                    // A newer writer can also use a temporary name or digest we don't know.
                    if !self.waiting.contains(&name) {
                        let temporary = path.clone();
                        let checked =
                            tokio::task::spawn_blocking(move || check_record_format(&temporary))
                                .await
                                .expect("checking a record doesn't panic");
                        match checked {
                            Ok(()) => {}
                            Err(StateError::NewerFormat(error)) => return Err(error.into()),
                            Err(error) => {
                                debug!(%error, "spool recovery deferred");
                                continue;
                            }
                        }
                    }
                    let Some(pending) = pending else {
                        self.discard(&path, DropReason::SpoolUnreadable.into())
                            .await;
                        continue;
                    };
                    // The set orders dispatch and the map keeps the corresponding disk name.
                    if names.insert(pending.published.clone()) {
                        scheduled.insert(pending.published.clone(), (name, pending));
                    }
                }
                Some(SpoolFile::Temporary(_)) | None => {}
            }
        }
        Ok(())
    }

    async fn recover(&self, path: PathBuf, pending: PendingRecord) -> Option<PathBuf> {
        let counts = Arc::clone(&self.counts);
        let span = tracing::Span::current();
        let recovered = tokio::task::spawn_blocking(move || {
            span.in_scope(|| recover_file(path, &pending, &counts))
        })
        .await
        .expect("spool recovery doesn't panic");
        match recovered {
            Ok(verified) => verified,
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    debug!(%error, "spool recovery deferred");
                }
                None
            }
        }
    }

    /// Sends the record file `name` at `path`, unless it is an OTLP request and the resender is
    /// full, which leaves it waiting; `is_resend_full` says whether an earlier file this read
    /// found the resender full. Returns whether the resender is full now, and fails only when
    /// the file needs a newer reader or a queue has closed.
    async fn send_record(
        &mut self,
        name: OsString,
        path: &Path,
        is_resend_full: bool,
    ) -> Result<bool, ReadError> {
        if self.waiting.contains(&name) && self.is_resend_full(is_resend_full) {
            return Ok(true);
        }
        let Some(opened) = self.open_record(path).await? else {
            return Ok(is_resend_full);
        };
        // The header tells an OTLP file, so one that waits is never decoded here.
        if matches!(opened.header.origin, Origin::Otlp { .. })
            && self.is_resend_full(is_resend_full)
        {
            self.waiting.insert(name);
            return Ok(true);
        }
        let Some(record) = self.read_body(opened, path).await else {
            return Ok(is_resend_full);
        };
        match record {
            SpooledRecord::Captured(queued) => {
                self.sink.send(queued).await.map_err(|_| SinkClosedError)?;
            }
            SpooledRecord::Otlp(request) => match self.resend_sink.try_send(request) {
                Ok(()) => {
                    self.waiting.remove(&name);
                }
                Err(TrySendError::Full(_)) => {
                    self.waiting.insert(name);
                    return Ok(true);
                }
                Err(TrySendError::Closed(_)) => return Err(SinkClosedError.into()),
            },
        }
        self.sent.insert(name);
        Ok(is_resend_full)
    }

    /// Whether the resender has no room for another OTLP request, or `was_full`, an earlier file
    /// this read found it full.
    fn is_resend_full(&self, was_full: bool) -> bool {
        was_full || self.resend_sink.capacity() == 0
    }

    /// The names in the spool, sorted.
    async fn list(&self) -> io::Result<BTreeSet<OsString>> {
        let mut entries = tokio::fs::read_dir(&self.dir).await?;
        let mut names = BTreeSet::new();
        while let Some(entry) = entries.next_entry().await? {
            names.insert(entry.file_name());
        }
        Ok(names)
    }

    /// The record file at `path`, open at its body once its header line is read; `None` when it
    /// can't be read now, or when its header doesn't parse or its end is missing, which discards it.
    async fn open_record(&self, path: &Path) -> Result<Option<OpenedRecord>, NewerFormatError> {
        let read = async {
            let mut file = tokio::io::BufReader::new(tokio::fs::File::open(path).await?);
            let mut line = Vec::new();
            file.read_until(b'\n', &mut line).await?;
            let length = file.get_ref().metadata().await?.len();
            io::Result::Ok((line, file, length))
        };
        let (line, body, length) = match read.await {
            Ok(read) => read,
            Err(error) => {
                debug!(path = %path.display(), %error, "a spool file not read this time");
                return Ok(None);
            }
        };
        // A header with no line end is a file cut short.
        let header: Option<Header> = line
            .strip_suffix(b"\n")
            .and_then(|line| serde_json::from_slice(line).ok());
        // A hook can publish after startup. Check before treating an unknown origin as damage.
        if header.as_ref().is_none_or(|h| h.format.is_some()) {
            NewerFormatError::check(path, &line, RECORD_FORMAT)?;
        }
        let stated = path
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(hook_length);
        let is_cut_short = stated.is_some_and(|stated| length < stated);
        let Some(header) = header.filter(|_| !is_cut_short) else {
            self.discard(path, DropReason::SpoolUnreadable.into()).await;
            return Ok(None);
        };
        Ok(Some(OpenedRecord { header, body }))
    }

    /// The record in `opened`, the file at `path`; `None` when its body can't be read now, or
    /// when it doesn't decode or names no hook stream, which discards it.
    async fn read_body(&self, opened: OpenedRecord, path: &Path) -> Option<SpooledRecord> {
        let OpenedRecord { header, mut body } = opened;
        let mut bytes = Vec::new();
        if let Err(error) = body.read_to_end(&mut bytes).await {
            debug!(path = %path.display(), %error, "a spool file not read this time");
            return None;
        }
        match self.parse(header, &bytes, path) {
            Ok(record) => Some(record),
            Err(rejected) => {
                self.discard(path, rejected).await;
                None
            }
        }
    }

    /// The record the spool file at `path` holds, from its `header` and its `body` bytes: a hook
    /// or live record queued with its receive time, or an OTLP request.
    fn parse(&self, header: Header, body: &[u8], path: &Path) -> Result<SpooledRecord, Rejected> {
        let Header {
            observed_unix_nanos,
            origin,
            ..
        } = header;
        let record = match origin {
            Origin::Hook { kind, hook_id } => Captured {
                stream: self
                    .streams
                    .get(&kind)
                    .cloned()
                    .ok_or(DropReason::NoHookStream)?,
                body: body.into(),
                position: Position::Hook { hook_id },
                attributes: BTreeMap::new(),
            },
            Origin::Live { stream, attributes } => Captured {
                stream,
                body: body.into(),
                position: Position::Live,
                attributes,
            },
            Origin::Otlp { signal, records } => {
                let request = OtlpRequest::decode(signal, body).map_err(|_| Rejected {
                    reason: DropReason::SpoolUnreadable,
                    records,
                })?;
                return Ok(SpooledRecord::Otlp(SpooledRequest {
                    path: path.to_owned(),
                    request,
                }));
            }
        };
        Ok(SpooledRecord::Captured(Queued {
            record,
            observed_unix_nanos,
            kept: Kept::Spool(path.to_owned()),
        }))
    }

    /// Counts the drops the marker or tally at `path` stands for, and leaves it for the report that
    /// tells of them to delete.
    async fn count_marked(&mut self, path: &Path, reason: DropReason) {
        let marked = path.to_owned();
        let counted =
            tokio::task::spawn_blocking(move || take_marked(&marked, &fs::File::open(&marked)?))
                .await
                .expect("counting a tally doesn't panic");
        match counted {
            Ok((counted, drops)) => {
                debug!(%reason, drops, "drops `scry hook` left counted");
                self.sent.extend(counted.file_name().map(OsStr::to_owned));
                self.counts.count_marked(reason, drops, counted);
            }
            Err(error) => debug!(%error, "drops `scry hook` left not counted this time"),
        }
    }

    /// Deletes a file the reader rejects and counts its records once this reader deleted it, so
    /// a file that can't be deleted yet is counted once, when it goes.
    async fn discard(&self, path: &Path, rejected: Rejected) {
        if remove(path).await {
            debug!(
                reason = %rejected.reason,
                records = rejected.records,
                "rejected spool file discarded"
            );
            self.counts.count_drops(rejected.reason, rejected.records);
        }
    }
}

/// The drops the marker or tally at `path` stands for, and where it is from now on: hooks add to a
/// tally by its name, so one that is counted gets another. While an earlier one has that name, the
/// tally waits. The lock keeps a hook from adding to it between its count and its new name.
fn take_marked(path: &Path, marked: &fs::File) -> io::Result<(PathBuf, u64)> {
    marked.try_lock()?;
    let name = path.file_name().unwrap_or_default();
    if !is_tally(name) {
        return Ok((path.to_owned(), 1));
    }
    let drops = tally_length(path, marked)?;
    let Some(reason) = name
        .to_str()
        .and_then(|name| name.strip_prefix(TALLY_STEM)?.strip_prefix('.'))
    else {
        // An agent that stopped before its report left it counted.
        return Ok((path.to_owned(), drops));
    };
    let counted = path.with_file_name(format!("{COUNTED_TALLY_STEM}.{reason}"));
    if counted.try_exists()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(path, &counted)?;
    Ok((counted, drops))
}

/// A spool file the reader rejects: why, and how many records it held, one unless its header
/// says otherwise.
struct Rejected {
    reason: DropReason,
    records: u64,
}

impl From<DropReason> for Rejected {
    fn from(reason: DropReason) -> Self {
        Self { reason, records: 1 }
    }
}

/// A record file whose header line is read, open at its body.
struct OpenedRecord {
    header: Header,
    body: tokio::io::BufReader<tokio::fs::File>,
}

/// What a record file holds, for the step that sends it.
enum SpooledRecord {
    /// A hook or live record, for the delivery.
    Captured(Queued),
    /// An OTLP request, for the resender.
    Otlp(SpooledRequest),
}

/// Return a complete record's path. The file stays in place until acknowledged.
fn recover_file(
    path: PathBuf,
    pending: &PendingRecord,
    counts: &Counts,
) -> io::Result<Option<PathBuf>> {
    let dir = path
        .parent()
        .expect("the reader joins each name to its spool");
    // Confirm exit before touching the bytes, even when the writer is this agent.
    if !pending.writer.has_exited() {
        return Ok(None);
    }
    if let Some(digest) = pending.digest {
        let mut file = fs::File::open(&path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        if digest == Sha256Hash::of(&bytes) {
            file.sync_all()?;
            sync_folder(dir);
            debug!(
                file_bytes = bytes.len(),
                "interrupted spool write recovered"
            );
            return Ok(Some(path));
        }
    }
    fs::remove_file(path)?;
    counts.count_drops(DropReason::SpoolUnreadable, 1);
    debug!("incomplete temporary spool record discarded");
    Ok(None)
}

/// Whether a temporary file is old enough to check its writer's PID.
async fn is_recovery_due(path: &Path) -> bool {
    let Ok(meta) = tokio::fs::symlink_metadata(path).await else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let Ok(modified) = meta.modified() else {
        return false;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "a temporary file's age decides when to check its writer's PID"
    )]
    let age = SystemTime::now().duration_since(modified);
    age.is_ok_and(|age| age > TEMPORARY_AGE_MAX)
}

/// Deletes the spool file at `path`; whether this call deleted it. One that is already gone was
/// deleted by another step; one that can't be deleted is read again at the next start, which
/// the normalizers' existence check absorbs.
pub(crate) async fn remove(path: &Path) -> bool {
    match tokio::fs::remove_file(path).await {
        Ok(()) => true,
        Err(error) => {
            if error.kind() != io::ErrorKind::NotFound {
                debug!(path = %path.display(), %error, "a spool file not deleted");
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn reap_writer() -> Writer {
        tokio::task::spawn_blocking(|| {
            let mut child = std::process::Command::new("true").spawn().expect("child");
            let exited = Pid::from_child(&child);
            child.wait().expect("reaped");
            Writer {
                pid: exited,
                incarnation: None,
            }
        })
        .await
        .expect("writer exited")
    }

    #[test]
    fn a_full_disk_or_quota_is_the_state_disks_and_any_other_failure_the_writes() {
        let reasons = [
            io::ErrorKind::StorageFull,
            io::ErrorKind::QuotaExceeded,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::NotFound,
        ]
        .map(write_failure);
        assert_eq!(
            reasons,
            [
                DropReason::StateDiskFull,
                DropReason::StateDiskFull,
                DropReason::SpoolWriteFailed,
                DropReason::SpoolWriteFailed,
            ]
        );
    }

    #[test]
    fn a_too_large_marker_is_left_in_a_spool_folder_it_creates() {
        let state = tempfile::tempdir().expect("tempdir");
        let dir = state.path().join("spool/4319");

        mark_too_large(&dir);

        let names: Vec<_> = fs::read_dir(&dir)
            .expect("created")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        let [name] = names.as_slice() else {
            panic!("one marker: {names:?}");
        };
        assert_eq!(
            SpoolFile::of(name),
            Some(SpoolFile::Marker(DropReason::TooLarge))
        );
    }

    fn kind() -> HarnessKind {
        HarnessKind::ClaudeCode
    }

    fn hook_id(text: &str) -> HookId {
        text.parse().expect("a valid hook id")
    }

    /// Spools `payload` as `scry hook` does.
    fn spool(dir: &Path, kind: HarnessKind, id: &str, payload: &[u8]) {
        spool_hook(dir, kind, hook_id(id), 0, payload);
    }

    /// A reader of `dir` whose Claude Code hooks go on `claude-code.hook`.
    fn reader_of(dir: &Path) -> (Reader, mpsc::Receiver<Queued>, Arc<Counts>) {
        let streams = std::iter::once((kind(), "claude-code.hook".parse().expect("valid")));
        let (sink, queue) = mpsc::channel(16);
        let counts = Arc::new(Counts::default());
        let spool = Spool::new(dir.to_owned(), None, Arc::clone(&counts));
        let reader = spool.reader_without_resend(streams.collect(), sink);
        (reader, queue, counts)
    }

    fn unix_seconds_now() -> i64 {
        i64::try_from(unix_nanos_now() / 1_000_000_000).expect("this century")
    }

    /// Does what the agent does once the collector took a report of `counts`.
    async fn report(counts: &Counts) {
        for marked in counts.take_counted() {
            assert!(remove(&marked).await, "{marked:?} was there until now");
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("listed")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .into_string()
                    .expect("UTF-8")
            })
            .collect();
        names.sort();
        names
    }

    fn set_mode(dir: &Path, mode: u32) {
        let permissions = <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(mode);
        fs::set_permissions(dir, permissions).expect("sets the folder's mode");
    }

    struct RestoreAccess<'a>(&'a Path, fs::Permissions);

    impl Drop for RestoreAccess<'_> {
        fn drop(&mut self) {
            // Cleanup can run while unwinding a failed assertion.
            let _ = fs::set_permissions(self.0, self.1.clone());
        }
    }

    fn live(body: &str) -> Captured {
        Captured {
            stream: "codex.quota".parse().expect("valid"),
            body: body.as_bytes().into(),
            position: Position::Live,
            attributes: BTreeMap::from([("codex.plan".parse().expect("valid"), "pro".to_owned())]),
        }
    }

    fn database(watermark: &str) -> Captured {
        Captured {
            stream: "test-db.rows".parse().expect("valid"),
            body: watermark.as_bytes().into(),
            position: Position::Database {
                partition: None,
                watermark: watermark.into(),
            },
            attributes: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn a_spooled_hook_is_read_back_unchanged_on_its_kinds_stream_with_its_receive_time() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path().join("spool/4319");
        let payload = b"{\"hook_event_name\":\"Stop\"}\n{not json, kept as sent}";
        spool_hook(&dir, kind(), hook_id("h-1"), 7, payload);

        let (mut reader, mut queue, _counts) = reader_of(&dir);
        reader.read_new().await.expect("the queue is open");

        let queued = queue.try_recv().expect("one record sent");
        assert_eq!(&*queued.record.body, payload.as_slice());
        assert_eq!(queued.record.stream.as_str(), "claude-code.hook");
        assert_eq!(
            queued.record.position,
            Position::Hook {
                hook_id: hook_id("h-1")
            }
        );
        assert_eq!(queued.observed_unix_nanos, 7, "the time it was received");
        let Kept::Spool(file) = queued.kept else {
            panic!("a spooled record names its file");
        };
        assert!(file.exists(), "kept until the collector acknowledges it");
        assert!(queue.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_hook_both_the_agent_and_scry_hook_spool_is_one_record() {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path();
        let id = hook_id("0b6e1111-2222-4333-8444-555566667777");
        let agent = Spool::new(dir.to_owned(), None, Arc::default());

        // The agent's answer came too late for the hook, which spooled the payload itself.
        spool_hook(dir, kind(), id.clone(), 7, b"{}");
        let body = Bytes::from_static(b"{}");
        let written = agent.write_hook(kind(), id.clone(), 7, body).await;

        assert_eq!(written, Ok(()));
        assert_eq!(names(dir).len(), 1);
        // Another payload of the same moment is another record.
        spool_hook(
            dir,
            kind(),
            hook_id("0b6e1111-2222-4333-8444-555566668888"),
            7,
            b"{}",
        );
        assert_eq!(names(dir).len(), 2);
    }

    #[tokio::test]
    async fn a_record_already_sent_is_not_sent_again_until_the_next_start() {
        let spool = tempfile::tempdir().expect("tempdir");
        self::spool(spool.path(), kind(), "h-1", b"{}");
        let (mut reader, mut queue, _counts) = reader_of(spool.path());
        reader.read_new().await.expect("the queue is open");
        reader.read_new().await.expect("the queue is open");
        assert!(queue.try_recv().is_ok());
        assert!(queue.try_recv().is_err(), "sent once while unacknowledged");

        // A restart's reader sends it again.
        let (mut restarted, mut queue, _counts) = reader_of(spool.path());
        restarted.read_new().await.expect("the queue is open");
        assert!(queue.try_recv().is_ok());
    }

    #[tokio::test]
    async fn records_are_sent_in_the_order_they_were_written() {
        let spool = tempfile::tempdir().expect("tempdir");
        for id in ["h-1", "h-2", "h-3"] {
            self::spool(spool.path(), kind(), id, id.as_bytes());
        }
        let (mut reader, mut queue, _counts) = reader_of(spool.path());
        reader.read_new().await.expect("the queue is open");
        let bodies: Vec<Box<[u8]>> = std::iter::from_fn(|| queue.try_recv().ok())
            .map(|queued| queued.record.body)
            .collect();
        assert_eq!(bodies, [b"h-1".as_slice(), b"h-2", b"h-3"].map(Box::from));
    }

    #[test]
    fn a_record_whose_folder_cannot_be_synced_is_kept() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        let header = Header {
            format: None,
            observed_unix_nanos: 1,
            origin: Origin::Hook {
                kind: kind(),
                hook_id: hook_id("h-1"),
            },
        };
        // Without read permission the folder takes the record but can't be opened to sync.
        set_mode(dir, 0o300);
        let written = write_record(dir, &header, b"{}");
        set_mode(dir, 0o700);
        assert_eq!(written, Ok(()));
        let names = names(dir);
        assert!(
            matches!(names.as_slice(), [name] if name.ends_with(".record")),
            "{names:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_write_leaves_nothing_behind() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        let header = Header {
            format: None,
            observed_unix_nanos: 1,
            origin: Origin::Hook {
                kind: kind(),
                hook_id: hook_id("h-1"),
            },
        };
        // A read-only folder fails the write as a full disk does.
        set_mode(dir, 0o500);
        let written = write_record(dir, &header, b"{}");
        set_mode(dir, 0o700);
        assert_eq!(written, Err(DropReason::SpoolWriteFailed));
        assert_eq!(names(dir), Vec::<String>::new(), "no temporary file left");
    }

    #[test]
    fn a_marker_name_reads_back_as_its_reason() {
        for &reason in DropReason::ALL {
            let name = SpoolFile::marker_name(reason);
            assert_eq!(
                SpoolFile::of(OsStr::new(&name)),
                Some(SpoolFile::Marker(reason))
            );
        }
    }

    #[tokio::test]
    async fn a_hook_payload_over_the_limit_leaves_a_marker_that_is_counted_once_and_deleted() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        let payload = vec![b'x'; HOOK_PAYLOAD_LIMIT_BYTES + 1];
        self::spool(dir, kind(), "h-1", &payload);
        self::spool(dir, kind(), "h-2", &payload[1..]);
        let (mut reader, mut queue, counts) = reader_of(dir);

        // A spool that can be listed but not changed keeps the marker uncounted.
        set_mode(dir, 0o500);
        reader.read_new().await.expect("the queue is open");
        reader.read_new().await.expect("the queue is open");
        set_mode(dir, 0o700);
        assert_eq!(counts.dropped(), BTreeMap::new());
        reader.read_new().await.expect("the queue is open");
        reader.read_new().await.expect("the queue is open");

        report(&counts).await;
        let queued = queue.try_recv().expect("the payload at the limit is sent");
        assert_eq!(queued.record.body.len(), HOOK_PAYLOAD_LIMIT_BYTES);
        assert!(queue.try_recv().is_err(), "nothing sent of the larger one");
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::TooLarge, 1)])
        );
        assert_eq!(names(dir).len(), 1, "only the record left");
    }

    #[tokio::test]
    async fn a_second_reader_cannot_delete_the_next_tally() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        let path = dir.join("hooks.too_large.dropped");
        mark(dir, DropReason::TooLarge);
        let opened = fs::File::open(&path).expect("second reader opens the tally");
        let (mut reader, _queue, counts) = reader_of(dir);
        reader.read_new().await.expect("first reader counts it");
        report(&counts).await;
        mark(dir, DropReason::TooLarge);
        mark(dir, DropReason::TooLarge);
        assert!(take_marked(&path, &opened).is_err());
        reader.read_new().await.expect("the next tally survives");
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::TooLarge, 3)])
        );
    }

    #[tokio::test]
    async fn every_tallied_drop_and_every_marker_is_counted_once() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        for _ in 0..3 {
            mark(dir, DropReason::HookSpoolFull);
        }
        // A tally a full disk left empty beside the marker that stands for its drop.
        fs::File::create_new(dir.join("hooks.state_disk_full.dropped")).expect("a tally");
        let marker = SpoolFile::marker_name(DropReason::StateDiskFull);
        fs::File::create_new(dir.join(marker)).expect("a marker");
        let (mut reader, _queue, counts) = reader_of(dir);

        for _ in 0..2 {
            reader.read_new().await.expect("the queue is open");
        }

        assert_eq!(
            counts.dropped(),
            BTreeMap::from([
                (DropReason::HookSpoolFull, 3),
                (DropReason::StateDiskFull, 1)
            ])
        );
        report(&counts).await;
        assert_eq!(names(dir), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_hook_killed_while_it_writes_is_deleted_and_counted() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        self::spool(dir, kind(), "h-1", b"payload");
        let [name] = &names(dir)[..] else {
            panic!("one record");
        };
        let whole = fs::read(dir.join(name)).expect("a record");
        fs::remove_file(dir.join(name)).expect("never published");
        let exited = reap_writer().await;
        let killed = pending_path(dir, name, exited);
        let (mut reader, mut queue, counts) = reader_of(dir);

        // Without a hash a file that has all its bytes can't be told from one cut short.
        for (number, length) in (1..).zip([0, 1, whole.len() - 1, whole.len()]) {
            fs::write(&killed, &whole[..length]).expect("a killed hook's file");
            age(&killed);
            reader.read_new().await.expect("the queue is open");

            assert_eq!(names(dir), Vec::<String>::new());
            assert!(queue.try_recv().is_err(), "{length} bytes sent");
            assert_eq!(
                counts.dropped(),
                BTreeMap::from([(DropReason::SpoolUnreadable, number)])
            );
        }
    }

    #[tokio::test]
    async fn a_hook_is_sent_only_once_the_session_states_were_given_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let states = Arc::new(SessionStates::default());
        let hook_states = Arc::new(HookStates::new(Arc::new([]), states));
        let (reader, mut queue, _counts) = reader_of(dir.path());
        let mut reader = reader.after(Arc::clone(&hook_states));
        spool(dir.path(), kind(), "h-1", b"{}");

        reader.read_new().await.expect("the queue is open");
        assert!(queue.try_recv().is_err());
        hook_states.show_new(dir.path()).expect("listed");
        reader.read_new().await.expect("the queue is open");
        assert!(queue.try_recv().is_ok());
    }

    #[test]
    fn the_limit_counts_every_hook_record_whether_it_is_finished_or_not() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        // Two blocks of the disk less than the limit, in files of a length their names tell.
        let blocks = HOOK_SPOOL_BYTES_MAX / DISK_BLOCK_BYTES - 2;
        let name = |blocks: u64| {
            let length = blocks * DISK_BLOCK_BYTES - 1;
            file_name(&format!("{length}.{RECORD_EXTENSION}"))
        };
        let finished = dir.join(name(blocks / 2));
        let unfinished = pending_path(dir, &name(blocks - blocks / 2), Writer::current());
        for path in [&finished, &unfinished] {
            fs::File::create_new(path).expect("a hook's file");
        }
        // No hook's, so they take none of their room.
        for extension in [LIVE_EXTENSION, OTLP_EXTENSION] {
            fs::File::create_new(dir.join(file_name(extension)))
                .and_then(|file| file.set_len(HOOK_SPOOL_BYTES_MAX))
                .expect("another record");
        }
        let hook = |id: &str| {
            let before = names(dir).len();
            self::spool(dir, kind(), id, &[b'x'; 2000]);
            names(dir).len() - before
        };
        let tallied = || {
            let tally = dir.join("hooks.hook_spool_full.dropped");
            fs::metadata(tally).map_or(0, |tally| tally.len())
        };

        assert_eq!((hook("h-1"), hook("h-2"), tallied()), (1, 1, 0));
        hook("h-3");
        assert_eq!((hook("h-4"), tallied()), (0, 2), "refused and tallied");
        // The collector took one, and a killed one was cleared away.
        for path in [finished, unfinished] {
            fs::remove_file(path).expect("deleted");
            assert_eq!((hook("h-5"), tallied()), (1, 2));
        }
    }

    #[test]
    fn the_limit_counts_records_an_earlier_scry_left_by_their_size() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        let blocks = HOOK_SPOOL_BYTES_MAX / DISK_BLOCK_BYTES - 1;
        for length in [blocks / 2, blocks - blocks / 2] {
            fs::File::create_new(dir.join(file_name(RECORD_EXTENSION)))
                .and_then(|file| file.set_len(length * DISK_BLOCK_BYTES))
                .expect("a record whose name states no length");
        }

        self::spool(dir, kind(), "h-1", b"{}");
        assert_eq!(names(dir).len(), 3, "room for one more");
        self::spool(dir, kind(), "h-2", b"{}");

        let tally = dir.join("hooks.hook_spool_full.dropped");
        assert_eq!(fs::metadata(tally).expect("a tally").len(), 1);
        assert_eq!(names(dir).len(), 4, "the records and the tally");
    }

    #[tokio::test]
    async fn a_hook_record_that_lost_its_end_is_counted_and_the_next_one_sent() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        self::spool(dir, kind(), "h-1", b"whole");
        let path = dir.join(&names(dir)[0]);
        fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_len(file.metadata()?.len() - 1))
            .expect("loses its last byte");
        self::spool(dir, kind(), "h-2", b"next");
        let (mut reader, mut queue, counts) = reader_of(dir);

        reader.read_new().await.expect("the queue is open");

        assert_eq!(&*queue.try_recv().expect("one record").record.body, b"next");
        assert!(queue.try_recv().is_err());
        assert!(!path.exists());
        let unreadable = BTreeMap::from([(DropReason::SpoolUnreadable, 1)]);
        assert_eq!(counts.dropped(), unreadable);
    }

    #[test]
    fn the_backlog_is_the_hooks_that_wait_and_the_drops_not_reported() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        let missing = hook_backlog(&dir.join("missing")).expect("no hook has run");
        assert_eq!(missing, HookBacklog::default());

        self::spool(dir, kind(), "just now", b"{}");
        let long_ago = format!("{:0TIMESTAMP_WIDTH$}-{}", 7, Uuid::nil());
        for extension in ["2.record", LIVE_EXTENSION, OTLP_EXTENSION, RECORD_EXTENSION] {
            fs::write(dir.join(format!("{long_ago}.{extension}")), b"{}").expect("a record");
        }
        let before = unix_seconds_now();
        mark(dir, DropReason::TooLarge);
        mark(dir, DropReason::TooLarge);
        fs::write(dir.join(SpoolFile::marker_name(DropReason::TooLarge)), b"").expect("a marker");
        fs::write(dir.join("hooks-counted.state_disk_full.dropped"), b"\n\n").expect("a tally");

        let backlog = hook_backlog(dir).expect("listed");

        assert_eq!((backlog.waiting, backlog.dropped), (1, 5));
        let since = backlog
            .dropped_since_unix_seconds
            .expect("when the first was left");
        // A file's time comes from a coarser clock.
        assert!((before - 1..=unix_seconds_now()).contains(&since));
    }

    #[test]
    fn an_unlistable_spool_cannot_grow_past_the_limit() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        let full = file_name(&format!("{HOOK_SPOOL_BYTES_MAX}.{RECORD_EXTENSION}"));
        fs::File::create_new(dir.join(&full)).expect("a record");
        set_mode(dir, 0o300);
        self::spool(dir, kind(), "h-1", b"{}");
        set_mode(dir, 0o700);
        let tally = "hooks.spool_write_failed.dropped";
        assert_eq!(names(dir), [full, tally.to_owned()]);
        assert_eq!(fs::metadata(dir.join(tally)).expect("a tally").len(), 1);
    }

    #[test]
    fn hooks_are_private_in_a_folder_that_was_open_to_others() {
        let state = tempfile::tempdir().expect("tempdir");
        let dir = state.path().join("spool");
        fs::create_dir(&dir).expect("a folder");
        set_mode(&dir, 0o755);
        spool(&dir, kind(), "h-1", b"private");
        mark(&dir, DropReason::TooLarge);
        let tally = fs::File::open(dir.join("hooks.too_large.dropped")).expect("tally");
        tally.lock().expect("the reader is counting");
        mark(&dir, DropReason::TooLarge);

        let mode = |path: &Path| fs::metadata(path).expect("exists").mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        let modes: Vec<_> = names(&dir)
            .iter()
            .map(|name| mode(&dir.join(name)))
            .collect();
        assert_eq!(modes, [0o600, 0o600, 0o600]);
    }

    #[tokio::test]
    async fn a_newer_record_arriving_after_start_stops_the_reader_without_a_drop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut reader, mut queue, counts) = reader_of(dir.path());
        reader.read_new().await.expect("empty spool");
        let path = dir.path().join("late.record");
        let bytes = b"{\"format\":3,\"new_origin\":true}\nbody";
        fs::write(&path, bytes).expect("writes a record");
        let stopped =
            tokio::time::timeout(Duration::from_secs(2), reader.run(CancellationToken::new()))
                .await
                .expect("the reader stopped");
        assert_eq!(fs::read(&path).expect("still there"), bytes);
        assert!(matches!(stopped, Err(AgentError::NewerFormat(_))));
        assert!(queue.try_recv().is_err());
        assert_eq!(counts.dropped(), BTreeMap::new());
    }

    #[tokio::test]
    async fn an_explicit_first_format_reads_like_an_unmarked_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut reader, mut queue, counts) = reader_of(dir.path());
        let header = Header {
            format: Some(1),
            observed_unix_nanos: 7,
            origin: Origin::Hook {
                kind: kind(),
                hook_id: hook_id("h-1"),
            },
        };
        write_record(dir.path(), &header, b"body").expect("writes");
        check_spool_format(dir.path(), SpoolAction::Read).expect("known format");
        reader.read_new().await.expect("known format");
        assert_eq!(&*queue.try_recv().expect("one record").record.body, b"body");
        assert_eq!(counts.dropped(), BTreeMap::new());
    }

    #[tokio::test]
    async fn startup_defers_an_unreadable_record_but_deletion_cannot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blocked.record");
        fs::write(&path, b"body").unwrap();
        set_mode(&path, 0);
        check_spool_format(dir.path(), SpoolAction::Read).unwrap();
        assert!(check_spool_format(dir.path(), SpoolAction::Delete).is_err());
        spool(dir.path(), kind(), "h-1", b"later");
        let (mut reader, mut queue, counts) = reader_of(dir.path());
        reader.read_new().await.unwrap();
        assert_eq!(&*queue.try_recv().unwrap().record.body, b"later");
        assert!(path.exists());
        assert!(counts.dropped().is_empty());
    }

    #[tokio::test]
    async fn recovery_checks_the_format_before_discarding_a_bad_digest() {
        let dir = tempfile::tempdir().unwrap();
        let (mut reader, _queue, counts) = reader_of(dir.path());
        let path = checksummed_path(
            dir.path(),
            &file_name(RECORD_EXTENSION),
            reap_writer().await,
            [b"old", b"body"],
        );
        let bytes = b"{\"format\":2}\nbody";
        fs::write(&path, bytes).unwrap();
        age(&path);
        assert!(reader.read_new().await.is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(counts.dropped(), BTreeMap::new());
    }

    #[tokio::test]
    async fn recovery_preserves_a_newer_record_with_an_unknown_temporary_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut reader, _queue, counts) = reader_of(dir.path());
        let path = dir.path().join(".new.record");
        let bytes = b"{\"format\":2}\nbody";
        fs::write(&path, bytes).expect("writes a record");
        age(&path);
        assert!(reader.read_new().await.is_err());
        assert_eq!(fs::read(&path).expect("still there"), bytes);
        assert_eq!(counts.dropped(), BTreeMap::new());
    }

    #[tokio::test]
    async fn unreadable_files_and_a_hook_with_no_stream_are_counted_and_deleted() {
        let spool = tempfile::tempdir().expect("tempdir");
        let dir = spool.path();
        fs::write(dir.join(file_name(RECORD_EXTENSION)), b"no header line").expect("written");
        // A database record's shape is no spool record: it would advance a cursor.
        let database = br#"{"observed_unix_nanos":1,"origin":{"captured":{"stream":"s.x","position":{"database":{"watermark":"7"}},"attributes":{}}}}
{}"#;
        fs::write(dir.join(file_name(RECORD_EXTENSION)), database).expect("written");
        fs::File::create_new(dir.join(file_name("no_such_reason.dropped"))).expect("a marker");
        self::spool(dir, HarnessKind::Codex, "h-1", b"{}");
        let (mut reader, mut queue, counts) = reader_of(dir);

        reader.read_new().await.expect("the queue is open");

        report(&counts).await;
        assert!(queue.try_recv().is_err());
        assert_eq!(names(dir), Vec::<String>::new());
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([
                (DropReason::SpoolUnreadable, 3),
                (DropReason::NoHookStream, 1)
            ])
        );
    }

    fn age(path: &Path) {
        fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1)))
            .expect("aged");
    }

    #[tokio::test]
    async fn a_hook_interrupted_before_rename_is_recovered_only_with_all_its_bytes() {
        let root = tempfile::tempdir().expect("spool root");
        let spool = tempfile::tempdir_in(root.path()).expect("port folder");
        let dir = spool.path();

        // The writer and reader need to traverse the parent, never to list it.
        let permissions = fs::metadata(root.path()).expect("spool root").permissions();
        set_mode(root.path(), 0o100);
        let _restore = RestoreAccess(root.path(), permissions);
        let payload = b"payload";
        self::spool(dir, kind(), "h-1", payload);
        let published = dir.join(&names(dir)[0]);
        let bytes = fs::read(&published).expect("a complete hook");
        let line = bytes.strip_suffix(payload).expect("the original hook body");
        fs::remove_file(published).expect("simulate an interrupted writer");
        let exited = reap_writer().await;
        for contents in [&bytes[..], &bytes[..bytes.len() - 1]] {
            let path = checksummed_path(dir, &file_name(RECORD_EXTENSION), exited, [line, payload]);
            fs::write(&path, contents).expect("temporary hook");
            age(&path);
            if contents.len() == bytes.len() {
                // A restrictive umask can leave the completed file read-only.
                set_mode(&path, 0o400);
            }
        }
        self::spool(dir, kind(), "h-2", b"later");

        // A complete file from a live writer must not be sent, even after the age limit.
        let active = checksummed_path(
            dir,
            &file_name(RECORD_EXTENSION),
            Writer::current(),
            [line, payload],
        );
        fs::write(&active, &bytes).expect("live write");
        age(&active);
        let (mut reader, mut queue, counts) = reader_of(dir);
        for _ in 0..2 {
            reader.read_new().await.expect("the queue is open");
        }

        // The second pass must not resend either unacknowledged hook.
        let queued = queue.try_recv().expect("the complete hook survives");
        assert_eq!(&*queued.record.body, payload);
        assert_eq!(
            queued.record.position,
            Position::Hook {
                hook_id: hook_id("h-1")
            }
        );
        assert_eq!(
            &*queue.try_recv().expect("newer hook").record.body,
            b"later"
        );
        assert!(queue.try_recv().is_err());
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::SpoolUnreadable, 1)])
        );
        let Kept::Spool(recovered) = queued.kept else {
            panic!("recovered hook still needs acknowledgement");
        };
        assert_ne!(recovered, active);
        assert!(recovered.exists(), "kept until acknowledgement");
        assert!(remove(&recovered).await);
        assert!(active.exists(), "the live writer's file stays in place");
        assert_eq!(names(dir).len(), 2, "active and newer hook remain");
    }

    #[tokio::test]
    async fn an_unrecognized_temporary_name_counts_once_after_the_grace_period() {
        let spool = tempfile::tempdir().expect("tempdir");
        let path = spool
            .path()
            .join(format!(".{}", file_name(RECORD_EXTENSION)));
        fs::write(&path, b"unfinished").expect("temporary file");
        let (mut reader, _queue, counts) = reader_of(spool.path());
        reader.read_new().await.expect("open");
        assert!(path.exists());
        age(&path);
        for _ in 0..2 {
            reader.read_new().await.expect("open");
        }
        assert!(!path.exists());
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::SpoolUnreadable, 1)])
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn a_reused_pid_does_not_hide_an_abandoned_file() {
        let spool = tempfile::tempdir().expect("tempdir");
        let current = Writer::current();
        let previous = Writer {
            pid: current.pid,
            incarnation: Some([0; 16]),
        };
        let path = pending_path(spool.path(), &file_name(RECORD_EXTENSION), previous);
        fs::File::create_new(&path).expect("temporary file");
        age(&path);
        let (mut reader, _queue, counts) = reader_of(spool.path());
        reader.read_new().await.expect("open");
        assert!(!path.exists());
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::SpoolUnreadable, 1)])
        );
    }

    #[tokio::test]
    async fn a_temporary_file_is_left_to_its_writer_until_it_is_abandoned() {
        let spool = tempfile::tempdir().expect("port folder");
        let dir = spool.path();
        let name = file_name(RECORD_EXTENSION);
        let temporary = pending_path(dir, &name, Writer::current());
        let mut file = fs::File::create_new(&temporary).expect("writer");
        let (mut reader, mut queue, counts) = reader_of(dir);

        let exited = reap_writer().await;
        let empty = pending_path(dir, &file_name(RECORD_EXTENSION), exited);
        fs::File::create_new(&empty).expect("interrupted hook");
        reader.read_new().await.expect("the queue is open");
        assert!(empty.exists(), "the grace period applies even after exit");

        age(&temporary);
        reader.read_new().await.expect("the queue is open");
        assert!(temporary.exists(), "a live writer is still hashing");

        // One hook exited during hashing; the other stalled partway through writing.
        age(&empty);
        let checksummed = checksummed_path(dir, &name, Writer::current(), [b"header\n", b"body"]);
        fs::rename(&temporary, &checksummed).expect("digest added");
        file.write_all(b"header\nbo").expect("partial write");
        age(&checksummed);
        reader.read_new().await.expect("the queue is open");
        assert!(!empty.exists());
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::SpoolUnreadable, 1)])
        );
        assert!(checksummed.exists(), "the stalled writer is still alive");
        drop(file);
        let abandoned = checksummed_path(dir, &name, exited, [b"header\n", b"body"]);
        fs::rename(&checksummed, &abandoned).expect("simulate writer exit");
        reader.read_new().await.expect("the queue is open");
        reader.read_new().await.expect("the queue is open");

        assert!(!abandoned.exists());
        assert!(queue.try_recv().is_err());
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::SpoolUnreadable, 2)])
        );
    }

    #[test]
    fn temporary_names_fit_the_encrypted_filename_limit_without_truncating_the_digest() {
        let writer = Writer {
            pid: Pid::from_raw(i32::MAX).expect("positive"),
            incarnation: Some([255; 16]),
        };
        let name = file_name(RECORD_EXTENSION);
        let dir = Path::new("spool");
        for (path, digest) in [
            (pending_path(dir, &name, writer), None),
            (
                checksummed_path(dir, &name, writer, [b"header\n", b"body"]),
                Some(Sha256Hash::of(b"header\nbody")),
            ),
        ] {
            let filename = path.file_name().expect("temporary name");
            assert!(filename.len() <= 143);
            let Some(SpoolFile::Temporary(Some(record))) = SpoolFile::of(filename) else {
                panic!("expected a temporary record");
            };
            assert_eq!(record.writer, writer);
            assert_eq!(record.digest, digest);
            assert_eq!(record.published, OsStr::new(&name));
        }
    }

    #[test]
    fn temporary_names_of_the_longest_hook_fit_the_encrypted_filename_limit() {
        let writer = Writer {
            pid: Pid::from_raw(i32::MAX).expect("positive"),
            incarnation: Some([255; 16]),
        };
        let name = file_name(&format!(
            "{}.{RECORD_EXTENSION}",
            2 * HOOK_PAYLOAD_LIMIT_BYTES
        ));
        let dir = Path::new("spool");
        for path in [
            pending_path(dir, &name, writer),
            checksummed_path(dir, &name, writer, [b"header\n", b"body"]),
        ] {
            let filename = path.file_name().expect("temporary name");
            assert!(filename.len() <= 143, "{}", filename.len());
            assert!(matches!(
                SpoolFile::of(filename),
                Some(SpoolFile::Temporary(Some(_)))
            ));
        }
    }

    #[test]
    fn a_file_is_known_by_its_name() {
        let of = |name: &str| SpoolFile::of(OsStr::new(name));
        assert_eq!(of("00000000000000000001-a.record"), Some(SpoolFile::Record));
        assert_eq!(
            of(".00000000000000000001-a.record"),
            Some(SpoolFile::Temporary(None))
        );
        assert_eq!(
            of("00000000000000000001-a.too_large.dropped"),
            Some(SpoolFile::Marker(DropReason::TooLarge))
        );
        for unknown in ["00000000000000000001-a.no_such_reason.dropped", "a.dropped"] {
            assert_eq!(
                of(unknown),
                Some(SpoolFile::Marker(DropReason::SpoolUnreadable))
            );
        }
        assert_eq!(of("notes.txt"), None);
        assert_eq!(of(".notes"), None);
        assert_eq!(of("record"), None);
    }

    #[tokio::test]
    async fn an_otlp_file_whose_request_does_not_decode_counts_every_record_it_held() {
        let spool = tempfile::tempdir().expect("tempdir");
        let header =
            br#"{"observed_unix_nanos":1,"origin":{"otlp":{"signal":"logs","records":3}}}"#;
        // Wire type 7 is no protobuf wire type.
        let file = [header.as_slice(), b"\n\xff"].concat();
        fs::write(spool.path().join(file_name(RECORD_EXTENSION)), file).expect("written");
        let (mut reader, _queue, counts) = reader_of(spool.path());

        reader.read_new().await.expect("the queue is open");

        assert_eq!(names(spool.path()), Vec::<String>::new());
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::SpoolUnreadable, 3)])
        );
    }

    #[tokio::test]
    async fn an_otlp_request_of_each_signal_round_trips_under_its_signal_and_record_count() {
        use crate::tests::{gauge_request, log_request, span_request};

        let spool = tempfile::tempdir().expect("tempdir");
        let writer = Spool::new(spool.path().to_owned(), None, Arc::default());
        let requests = [
            OtlpRequest::Logs(log_request("test-harness", &["one", "two"])),
            OtlpRequest::Traces(span_request("test-harness", Vec::new())),
            OtlpRequest::Metrics(gauge_request("test-harness", Vec::new())),
        ];
        for request in &requests {
            let (signal, records) = (request.signal(), request.record_count());
            writer
                .write_otlp(signal, records, request.encode_to_vec())
                .await
                .expect("spooled");
        }

        // The header names each signal and its records as the format spells them.
        let mut origins: Vec<String> = fs::read_dir(spool.path())
            .expect("listed")
            .map(|entry| {
                let file = fs::read(entry.expect("an entry").path()).expect("read");
                let line = file.split(|byte| *byte == b'\n').next().expect("a line");
                let header: serde_json::Value = serde_json::from_slice(line).expect("JSON");
                header["origin"].to_string()
            })
            .collect();
        origins.sort();
        assert_eq!(
            origins,
            [
                r#"{"otlp":{"records":1,"signal":"metrics"}}"#,
                r#"{"otlp":{"records":1,"signal":"traces"}}"#,
                r#"{"otlp":{"records":2,"signal":"logs"}}"#,
            ]
        );

        let (sink, _queue) = mpsc::channel(1);
        let (resend_sink, mut spooled) = mpsc::channel(requests.len());
        let mut reader = writer.reader(FxHashMap::default(), sink, resend_sink);
        reader.read_new().await.expect("the queue is open");
        let read: Vec<OtlpRequest> = std::iter::from_fn(|| spooled.try_recv().ok())
            .map(|spooled| spooled.request)
            .collect();
        assert_eq!(read.len(), requests.len());
        for request in &requests {
            assert!(read.contains(request), "{:?}", request.signal());
        }
    }

    #[tokio::test]
    async fn waiting_otlp_files_go_to_the_resender_oldest_first_and_their_bodies_wait_for_room() {
        use crate::tests::log_request;

        let spool = tempfile::tempdir().expect("tempdir");
        let counts = Arc::new(Counts::default());
        let writer = Spool::new(spool.path().to_owned(), None, Arc::clone(&counts));
        for body in ["one", "two", "three", "four"] {
            let request = OtlpRequest::Logs(log_request("test-harness", &[body])).encode_to_vec();
            writer
                .write_otlp(OtlpSignal::Logs, 1, request)
                .await
                .expect("spooled");
        }
        // The third request survived an interrupted write. It waits behind the first
        // two, even though its hidden name sorts before their published names.
        let mut files = names(spool.path());
        let published = spool.path().join(&files[2]);
        let bytes = fs::read(&published).expect("complete request");
        let temporary =
            checksummed_path(spool.path(), &files[2], reap_writer().await, [&bytes, &[]]);
        fs::rename(published, &temporary).expect("simulate interrupted publication");
        files[2] = temporary
            .file_name()
            .expect("name")
            .to_str()
            .expect("UTF-8")
            .to_owned();
        age(&temporary);
        let (sink, _queue) = mpsc::channel(1);
        let (resend_sink, mut resent) = mpsc::channel(1);
        let mut reader = writer.reader(FxHashMap::default(), sink, resend_sink);
        let mut take_resent = || {
            let request = resent.try_recv().expect("one request resent");
            let name = request.path.file_name().expect("a file").to_owned();
            assert!(resent.try_recv().is_err(), "one at a time");
            name.into_string().expect("UTF-8")
        };

        // The first fills the queue, and the rest wait.
        reader.read_new().await.expect("the queue is open");

        // While the queue is full, no waiting file is read again, and a new OTLP file waits
        // behind them on its header alone: reading an unreadable one would count it.
        for name in &files[2..] {
            fs::write(spool.path().join(name), b"cut short").expect("overwritten");
        }
        // Keep it eligible so an unnecessary digest check would detect the change.
        age(&temporary);
        let header = Header {
            format: None,
            observed_unix_nanos: 1,
            origin: Origin::Otlp {
                signal: OtlpSignal::Logs,
                records: 3,
            },
        };
        // Wire type 7 is no protobuf wire type.
        write_record(spool.path(), &header, b"\xff").expect("written");
        reader.read_new().await.expect("the queue is open");
        assert_eq!(counts.dropped(), BTreeMap::new());

        // Room for one goes to the oldest waiting file.
        assert_eq!(take_resent(), files[0]);
        reader.read_new().await.expect("the queue is open");
        assert_eq!(take_resent(), files[1]);
        assert_eq!(counts.dropped(), BTreeMap::new());
        assert_eq!(names(spool.path()).len(), 5, "nothing discarded");
        reader.read_new().await.expect("the queue is open");
        assert!(!temporary.exists(), "checked again once the queue had room");
    }

    #[tokio::test]
    async fn a_live_record_round_trips_with_its_attributes() {
        let spool = tempfile::tempdir().expect("tempdir");
        let writer = Spool::new(spool.path().to_owned(), None, Arc::default());
        let record = live("{\"primary\":12}");
        writer.write_live(record.clone(), 1).await.expect("spooled");

        let (mut reader, mut queue, _counts) = reader_of(spool.path());
        reader.read_new().await.expect("the queue is open");

        assert_eq!(queue.try_recv().expect("sent").record, record);
    }

    #[tokio::test]
    async fn a_deleted_spool_is_not_recreated_and_its_writes_are_counted() {
        let state = tempfile::tempdir().expect("tempdir");
        let dir = state.path().join("spool/4319");
        let counts = Arc::new(Counts::default());
        let writer = Spool::new(dir.clone(), None, Arc::clone(&counts));
        writer.create().await;
        fs::remove_dir(&dir).expect("deleted, as `scry down --delete-data` does");

        let hook = writer
            .write_hook(kind(), hook_id("h-1"), 1, Bytes::from_static(b"{}"))
            .await;
        let (sink, _queue) = mpsc::channel(1);
        let (sources, captured) = mpsc::channel(1);
        sources.send(live("sample")).await.expect("queued");
        drop(sources);
        writer
            .route(captured, sink, CancellationToken::new())
            .await
            .expect("routes");

        assert_eq!(hook, Err(DropReason::SpoolWriteFailed));
        assert!(!dir.exists());
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::SpoolWriteFailed, 2)])
        );
    }

    #[tokio::test]
    async fn a_live_record_on_a_low_state_disk_is_counted_and_not_spooled() {
        let spool = tempfile::tempdir().expect("tempdir");
        let (_reading, free_bytes) = watch::channel(0);
        let counts = Arc::new(Counts::default());
        let writer = Spool::new(
            spool.path().to_owned(),
            Some(free_bytes),
            Arc::clone(&counts),
        );
        let (sink, _queue) = mpsc::channel(1);
        let (sources, captured) = mpsc::channel(1);
        sources.send(live("sample")).await.expect("queued");
        drop(sources);

        writer
            .route(captured, sink, CancellationToken::new())
            .await
            .expect("routes");

        assert_eq!(names(spool.path()), Vec::<String>::new());
        assert_eq!(
            counts.dropped(),
            BTreeMap::from([(DropReason::StateDiskFull, 1)])
        );
    }

    #[tokio::test]
    async fn live_records_waiting_behind_a_full_delivery_queue_are_spooled_when_routing_stops() {
        enum Stop {
            Cancel,
            DeliveryClosed,
        }
        for stop in [Stop::Cancel, Stop::DeliveryClosed] {
            let spool = tempfile::tempdir().expect("tempdir");
            let writer = Spool::new(spool.path().to_owned(), None, Arc::default());
            // The delivery takes one record and then nothing more, as while the collector is
            // down, so the second database record waits and the live record behind it too.
            let (sink, queue) = mpsc::channel(1);
            let (sources, captured) = mpsc::channel(4);
            for record in [database("1"), database("2"), live("sample")] {
                sources.send(record).await.expect("queued");
            }
            let cancel = CancellationToken::new();
            let routing = tokio::spawn(writer.route(captured, sink, cancel.clone()));
            crate::tests::eventually("the second database row waiting on delivery", || {
                queue.len() == 1 && sources.capacity() == 3
            })
            .await;
            assert!(!routing.is_finished(), "waiting on the delivery");

            match stop {
                Stop::Cancel => cancel.cancel(),
                Stop::DeliveryClosed => drop(queue),
            }
            routing.await.expect("no panic").expect("routes");

            let (mut reader, mut spooled, _counts) = reader_of(spool.path());
            reader.read_new().await.expect("the queue is open");
            assert_eq!(spooled.try_recv().expect("spooled").record, live("sample"));
            assert!(sources.is_closed(), "the sources send nothing more");
        }
    }
}
