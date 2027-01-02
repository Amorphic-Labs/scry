//! Tailing JSONL surfaces by polling: list the files under a root every few seconds, check the
//! open ones more often, and read each from its offset to its last complete line. No inotify,
//! whose per-user limits scry must not change. A last line that lacks its newline is complete once it
//! is a whole JSON object, which nothing written after it can change: a harness that was killed
//! leaves one.
//!
//! A link is followed while it stays inside the root, as when a folder of transcripts was moved
//! within it. Its target may be listed under its own name too, which the file is then read under.
//!
//! Files are tracked by device, inode and birth time, so a file renamed to another matching
//! name keeps its offset, across a restart too where the file system keeps birth times, and a
//! new file that reuses a deleted file's inode starts from 0 there. Each tracked file keeps an
//! open handle, up to a cap set by the process's open-file limit (512 wherever the hard limit
//! allows a soft limit of 1,024, which the agent raises its own to at start), so lines appended
//! just before a rotation (Codex moves an archived rollout out of its sessions folder) are still
//! read after the file is renamed away; a new file at the same path then starts from 0. Past
//! the cap, the least recently modified files give up their handles, so a first start or a
//! restart over more files than the cap keeps the newest open. Held files count toward the cap
//! and give up their handles last, so moved out of its pattern a held file drains through its
//! handle once released; one without a handle takes the slot of a file that isn't held. A file
//! that shrinks below its offset, or whose ends no longer hold what was read there, is read again
//! from 0, as a reading of its own ([`reading`]).
//!
//! A compressed file (`.zst`, as Codex compresses a rollout untouched for a week) is written
//! whole and never changes, so each read decodes it from its start, its offsets count
//! decompressed bytes, and once read to its end it is neither read again nor kept open; one
//! whose data doesn't decode waits for the agent's next start. The compressed copy that
//! replaces a plain file is another file, read from 0: its lines repeat the plain file's, and
//! their rows collapse onto the ones already written.

mod history;
mod live;
pub(crate) mod reading;

pub use history::{HistoryLine, HistoryPosition, HistoryRead};

use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::io::{self, SeekFrom};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_compression::tokio::bufread::ZstdDecoder;
use rustc_hash::{FxHashMap, FxHashSet};
use rustix::fs::{AtFlags, CWD, StatxFlags, makedev, statx};
use scry_pipeline::{
    FileContext, FileCursor, FileFingerprint, FileReading, Harness, JsonlTail, Roots,
    SessionExpiry, SinkClosedError, SurfaceSpec, UnreadPath, UnreadPathReason, UnreadPaths,
    is_compressed, repaired_line,
};
use scry_schema::{ExtId, StreamName};
use serde::de::IgnoredAny;
use thiserror::Error;
use tokio::fs::File;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, BufReader};
use tokio::sync::{mpsc, watch};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{Span, debug, instrument};

use self::reading::{LeftFiles, is_after_line, start_of};
use crate::deliver::Held;
use crate::state::SavedCursors;
use crate::{AgentError, SessionStates};

/// How often each root is listed and every file checked for growth. A listing reads the metadata
/// of every transcript ever kept, so its cost grows with history, not with activity.
pub(crate) const POLL: Duration = Duration::from_secs(5);

/// Between listings, how often every open file is checked for new lines, so a session that pauses
/// between prompts doesn't wait for the next listing.
const OPEN_POLL: Duration = Duration::from_millis(500);

/// Between listings, how often an open file written in the last minute is checked for new lines.
const ACTIVE_POLL: Duration = Duration::from_millis(50);
const ACTIVE_FOR: Duration = Duration::from_mins(1);

/// The most handles all tailers keep open between polls.
const MAX_OPEN_FILES: usize = 512;

/// The soft limit the agent raises its own to at start, where the hard limit allows: twice
/// `MAX_OPEN_FILES`, and below macOS's `OPEN_MAX` (10,240), so the raise is valid there too.
const RAISED_SOFT_LIMIT: u64 = 1024;

/// Raises the process's open-file soft limit to `min(hard, 1024)`, so the tailers' share is
/// 512 wherever the hard limit allows 1,024 (a default Mac's soft limit is 256), and returns
/// the soft limit in force: the current one when it is already as high or the raise fails.
/// `None` means unlimited.
pub(crate) fn raise_open_file_limit() -> Option<u64> {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let limit = getrlimit(Resource::Nofile);
    let Some(soft) = raised(limit.current, limit.maximum) else {
        return limit.current;
    };
    let raise = Rlimit {
        current: Some(soft),
        maximum: limit.maximum,
    };
    match setrlimit(Resource::Nofile, raise) {
        Ok(()) => Some(soft),
        Err(error) => {
            debug!(%error, "kept the open-file soft limit");
            limit.current
        }
    }
}

/// The soft limit to raise `soft` to, `min(hard, 1024)`, or `None` when it is already as high.
/// `None` for either limit means unlimited.
fn raised(soft: Option<u64>, hard: Option<u64>) -> Option<u64> {
    let target = hard.map_or(RAISED_SOFT_LIMIT, |hard| hard.min(RAISED_SOFT_LIMIT));
    soft.is_some_and(|soft| soft < target).then_some(target)
}

/// The tailers' share of open files under the soft limit `soft`: half of it, from 1 to 512,
/// and 512 when it is unlimited, so sockets and the state files keep the rest. A file past
/// the share that is written and then renamed out of its pattern within one poll loses those
/// last lines.
pub(crate) fn budget_for(soft: Option<u64>) -> usize {
    soft.map_or(MAX_OPEN_FILES, |soft| {
        usize::try_from(soft / 2).map_or(MAX_OPEN_FILES, |half| half.min(MAX_OPEN_FILES))
    })
    .max(1)
}

/// One complete line read from a file, with everything its record and cursor need.
#[derive(Debug)]
pub(crate) struct Line {
    pub(crate) stream: StreamName,
    pub(crate) path: PathBuf,
    pub(crate) fingerprint: FileFingerprint,
    /// Its number in the file, from 1, blank lines counted.
    pub(crate) number: u64,
    /// The line's first byte.
    pub(crate) start: u64,
    /// The byte after its newline, or after the line when it has none yet, where the next read
    /// resumes.
    pub(crate) end: u64,
    /// The line without its newline.
    pub(crate) body: Vec<u8>,
    /// The file's context after this line.
    pub(crate) context: FileContext,
    /// The reading it belongs to, once the file was written anew.
    pub(crate) reading: Option<FileReading>,
    /// When the agent read it.
    pub(crate) read_at_unix_nanos: u64,
}

impl Line {
    /// The cursor to save once the collector acknowledged this line.
    pub(crate) fn into_cursor(self) -> FileCursor {
        FileCursor {
            path: self.path,
            fingerprint: self.fingerprint,
            offset: self.end,
            context: self.context,
            reading: self.reading,
            left: None,
        }
    }

    /// The cursor at the start of the line's reading.
    pub(crate) fn start_cursor(&self) -> FileCursor {
        FileCursor {
            path: self.path.clone(),
            fingerprint: self.fingerprint,
            offset: 0,
            context: FileContext::default(),
            reading: self.reading.clone(),
            left: None,
        }
    }
}

pub(crate) struct Options {
    pub(crate) open_files: usize,
    pub(crate) expiry: Option<SessionExpiry>,
    pub(crate) states: Arc<SessionStates>,
}

/// The tailer of one JSONL surface.
pub(crate) struct Tailer {
    initial: Option<tokio_util::task::task_tracker::TaskTrackerToken>,
    states: Arc<SessionStates>,
    harness: Arc<dyn Harness>,
    surface: JsonlTail,
    root: PathBuf,
    /// The harness's other surfaces and their roots, where a file may move to.
    siblings: Arc<[(JsonlTail, PathBuf)]>,
    /// The delivery's acknowledged cursors, kept current, to start each newly listed file from.
    cursors: watch::Receiver<SavedCursors>,
    /// Every listed file, by identity; the order files are drained in is free.
    files: FxHashMap<FileFingerprint, Tracked>,
    /// The most files this tailer keeps open.
    open_cap: usize,
    sink: mpsc::Sender<Line>,
    /// Files the delivery holds after a permanent refusal; they aren't read until released.
    held: watch::Receiver<Held>,
    /// When sessions expire; `None` reads files of any age.
    expiry: Option<SessionExpiry>,
    /// Where each listing puts the paths it couldn't read.
    unread: UnreadPaths,
    /// Where each listing tells which files lost their names.
    left: mpsc::Sender<LeftFiles>,
    /// Whether it listed its files once. The first listing also compares them to the cursors.
    has_listed: bool,
}

/// A file being read: its current name and how far it has been read.
struct Tracked {
    // History outside the live window needs only the delivery cursor.
    session: Option<watch::Sender<live::Write>>,
    path: PathBuf,
    offset: u64,
    /// The newlines before `offset`; `None` until the first read from a cursor, which holds none,
    /// counts them.
    newlines: Option<u64>,
    /// End of any unfinished line seen at EOF. Only checks between listings use it.
    partial_end: u64,
    /// The file at the end of this run's last read of it, to tell a rewrite from an append. The
    /// first change after a restart counts as an append when the cursor still stands after a line.
    seen: Option<Seen>,
    context: FileContext,
    /// The reading its next lines belong to, once it was written anew.
    reading: Option<FileReading>,
    /// Whether its name was without a file since the last listing.
    was_missing: bool,
    /// Its modification time at the last listing, which ranks it for a handle.
    modified: Option<SystemTime>,
    /// Closed when the cap needs it for a more recently modified file.
    file: Option<File>,
    /// A compressed file read to its end, or one whose data doesn't decode, which never changes.
    is_finished: bool,
    /// The last attempt to open or read this file failed, even if its metadata was readable.
    read_failed: bool,
}

impl Tracked {
    /// Brings the file's name and modification time up to date; returns its old name if it has a new
    /// one.
    fn take_name(&mut self, listed: &HistoryFile) -> Option<PathBuf> {
        self.modified = listed.modified;
        self.was_missing = false;
        (self.path != listed.path).then(|| std::mem::replace(&mut self.path, listed.path.clone()))
    }

    /// Starts the file over from its first line, as `fingerprint` was written anew.
    fn rewind(&mut self, fingerprint: FileFingerprint) {
        if is_compressed(&self.path) {
            self.reset();
        } else {
            self.begin_reading(fingerprint, Vec::new());
        }
    }

    /// Goes back to the file's first line, with none of its lines' context.
    fn reset(&mut self) {
        self.offset = 0;
        self.newlines = Some(0);
        self.partial_end = 0;
        self.seen = None;
        self.context = FileContext::default();
    }

    fn observe_len(&mut self, fingerprint: FileFingerprint, len: u64) {
        if len < self.offset {
            self.rewind(fingerprint);
        }
        if len != self.partial_end {
            self.partial_end = 0;
        }
    }

    /// Whether the file, whose metadata now is `metadata`, may hold a line not read yet.
    fn needs_read(&mut self, metadata: &FileMetadata) -> bool {
        self.modified = metadata.modified;
        self.observe_len(metadata.fingerprint, metadata.len);
        metadata.len != self.partial_end && !self.is_current(metadata.len, metadata.modified)
    }

    /// Whether nothing was written to the file since its last read, as far as its metadata tells.
    fn is_current(&self, len: u64, modified: Option<SystemTime>) -> bool {
        len == self.offset && self.seen.is_none_or(|seen| seen.modified == modified)
    }

    /// [`Self::is_current`] of a listed file. A compressed one's offset counts decompressed bytes, so
    /// only its read finds its end.
    fn is_idle(&self, len: u64, modified: Option<SystemTime>) -> bool {
        !is_compressed(&self.path) && self.is_current(len, modified)
    }
}

/// How many bytes at each end of what was read are compared when a file changed. An edit between
/// them still looks like an append.
const SAMPLE: usize = 128;

#[derive(Clone, Copy)]
struct Seen {
    /// The hash of up to [`SAMPLE`] bytes at each end of what was read.
    sample: u64,
    modified: Option<SystemTime>,
}

/// The first and the last [`SAMPLE`] bytes before `offset`, or all of them when there are fewer
/// than both.
async fn sample_before(file: &mut File, offset: u64) -> io::Result<Vec<u8>> {
    let end = offset.min(SAMPLE as u64);
    let start = offset.saturating_sub(SAMPLE as u64).max(end);
    let mut sample = Vec::with_capacity(2 * SAMPLE);
    for (start, end) in [(0, end), (start, offset)] {
        file.seek(SeekFrom::Start(start)).await?;
        let wanted = end - start;
        if (&mut *file).take(wanted).read_to_end(&mut sample).await? as u64 != wanted {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(sample)
}

/// Keeps in `sample` the ends of everything read so far with `text`, the next line, at its end.
fn extend_sample(sample: &mut Vec<u8>, text: &[u8]) {
    let (first, rest) = text.split_at(SAMPLE.saturating_sub(sample.len()).min(text.len()));
    sample.extend_from_slice(first);
    let last = &rest[rest.len().saturating_sub(SAMPLE)..];
    let passed = (sample.len() + last.len()).saturating_sub(2 * SAMPLE);
    if passed > 0 {
        sample.drain(SAMPLE..SAMPLE + passed);
    }
    sample.extend_from_slice(last);
}

fn hash_of(sample: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hasher as _};

    let mut hasher = DefaultHasher::new();
    hasher.write(sample);
    hasher.finish()
}

impl Tailer {
    /// One tailer per JSONL surface of `harnesses`, each resuming from `cursors` and keeping
    /// an equal share of `open_files` handles. A surface's root comes from `roots`. With an
    /// `expiry`, a file not written since its cutoff isn't read.
    pub(crate) fn for_harnesses(
        harnesses: &[Arc<dyn Harness>],
        roots: &Roots,
        cursors: &watch::Receiver<SavedCursors>,
        sink: &mpsc::Sender<Line>,
        held: &watch::Receiver<Held>,
        options: &Options,
    ) -> Vec<Self> {
        let surfaces: Vec<(&Arc<dyn Harness>, &JsonlTail, PathBuf)> = harnesses
            .iter()
            .flat_map(|harness| {
                harness
                    .def()
                    .surfaces
                    .iter()
                    .filter_map(move |surface| match surface {
                        SurfaceSpec::JsonlTail(surface) => {
                            let owner = ExtId::from(&harness.def().kind);
                            let root = roots.resolve(&owner, &surface.root);
                            Some((harness, surface, root))
                        }
                        SurfaceSpec::Otlp(_) | SurfaceSpec::Hook(_) => None,
                    })
            })
            .collect();
        #[cfg(test)]
        options.states.listings.send_modify(|counts| {
            for (_, _, root) in &surfaces {
                counts.insert(root.clone(), 0);
            }
        });
        let share = (options.open_files / surfaces.len().max(1)).max(1);
        // Nothing hears of the files that left before `reporting_left`.
        let (left, _) = mpsc::channel(1);
        surfaces
            .iter()
            .map(|(harness, surface, root)| Self {
                initial: Some(options.states.restoring.token()),
                harness: Arc::clone(harness),
                surface: (*surface).clone(),
                root: root.clone(),
                siblings: surfaces
                    .iter()
                    .filter(|(other, sibling, _)| {
                        Arc::ptr_eq(other, harness) && !std::ptr::eq(*sibling, *surface)
                    })
                    .map(|(_, sibling, root)| ((*sibling).clone(), root.clone()))
                    .collect(),
                cursors: cursors.clone(),
                files: FxHashMap::default(),
                open_cap: share,
                sink: sink.clone(),
                held: held.clone(),
                expiry: options.expiry,
                states: Arc::clone(&options.states),
                unread: UnreadPaths::default(),
                left: left.clone(),
                has_listed: false,
            })
            .collect()
    }

    /// The tailer, telling `unread` what each of its listings can't read.
    pub(crate) fn reporting_to(self, unread: UnreadPaths) -> Self {
        Self { unread, ..self }
    }

    /// The tailer, telling `left` which files each of its listings finds without their names.
    pub(crate) fn reporting_left(self, left: mpsc::Sender<LeftFiles>) -> Self {
        Self { left, ..self }
    }

    /// Polls until cancelled or until the delivery stops taking lines.
    pub(crate) async fn run(mut self, cancel: CancellationToken) -> Result<(), AgentError> {
        let mut relist = self.states.relist.subscribe();
        let mut listing = tokio::time::interval(Duration::from_secs(1));
        listing.set_missed_tick_behavior(MissedTickBehavior::Delay);
        while !cancel.is_cancelled() {
            if self.poll().await.is_err() {
                return Ok(());
            }
            #[cfg(test)]
            self.states.listings.send_modify(|counts| {
                *counts.entry(self.root.clone()).or_default() += 1;
            });
            self.initial = None;
            let mut files = std::mem::take(&mut self.files);
            let wake = async {
                let _ = relist.changed().await;
                // A hook can precede the creation of the file by a few milliseconds.
                tokio::time::sleep(ACTIVE_POLL).await;
                listing.tick().await;
                listing.reset();
            };
            if self.follow_open(&mut files, &cancel, wake).await.is_err() {
                return Ok(());
            }
            self.files = files;
        }
        Ok(())
    }

    /// Follows the open files until the next listing: those written in the last minute every
    /// `ACTIVE_POLL`, all of them every `OPEN_POLL`. Leave rotation and compressed files to the
    /// full poll, which updates names before draining old handles.
    async fn follow_open(
        &self,
        files: &mut FxHashMap<FileFingerprint, Tracked>,
        cancel: &CancellationToken,
        wake: impl Future<Output = ()>,
    ) -> Result<(), SinkClosedError> {
        tokio::pin!(wake);
        let next = tokio::time::sleep(POLL);
        tokio::pin!(next);
        let mut open: Vec<_> = files
            .iter_mut()
            .filter(|(_, tracked)| tracked.file.is_some() && !is_compressed(&tracked.path))
            .collect();
        let mut open_poll = tokio::time::interval(OPEN_POLL);
        open_poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        open_poll.reset();
        loop {
            let now = observed_time();
            let is_active = |tracked: &Tracked| {
                tracked.modified.is_some_and(|modified| {
                    now.duration_since(modified).unwrap_or_default() < ACTIVE_FOR
                })
            };
            let has_active = open.iter().any(|(_, tracked)| is_active(tracked));
            let is_open_due = tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok(()),
                () = &mut next => return Ok(()),
                () = &mut wake => return Ok(()),
                _ = open_poll.tick() => true,
                () = tokio::time::sleep(ACTIVE_POLL), if has_active => false,
            };
            let due = open
                .iter()
                .enumerate()
                .filter(|(_, (_, tracked))| is_open_due || is_active(tracked))
                .map(|(index, (_, tracked))| (index, tracked.path.clone()))
                .collect();
            for (index, metadata) in stat_all(due).await {
                if cancel.is_cancelled() || next.is_elapsed() {
                    return Ok(());
                }
                let (fingerprint, tracked) = &mut open[index];
                let Some(metadata) = metadata else {
                    tracked.was_missing = true;
                    continue;
                };
                // A rotated file drains under its new name at the next listing.
                if metadata.fingerprint != **fingerprint {
                    continue;
                }
                let truncated = metadata.len < tracked.offset;
                if truncated || tracked.modified != metadata.modified {
                    tracked.modified = metadata.modified;
                    self.observe(**fingerprint, tracked, metadata.len);
                }
                if self.is_held(**fingerprint) {
                    tracked.partial_end = 0;
                } else if tracked.needs_read(&metadata) {
                    self.read_open(**fingerprint, tracked).await?;
                }
            }
        }
    }

    /// Reads the file through its open handle, if it has one.
    #[instrument(name = "capture", skip_all, fields(stream = %self.surface.stream))]
    async fn read_open(
        &self,
        fingerprint: FileFingerprint,
        tracked: &mut Tracked,
    ) -> Result<(), SinkClosedError> {
        if let Some(mut file) = tracked.file.take() {
            self.read(&mut file, fingerprint, tracked).await?;
            tracked.file = Some(file);
        }
        Ok(())
    }

    /// One poll: bring renamed files' names up to date, drain the open handles, then read new
    /// and changed files. A root that can't be read skips the poll, and a folder or file under
    /// it that can't be read keeps the files tracked under it, so no file is forgotten for
    /// either. Fails only when the delivery stopped taking lines.
    #[instrument(name = "capture", skip_all, fields(stream = %self.surface.stream))]
    async fn poll(&mut self) -> Result<(), SinkClosedError> {
        let Some(listing) = self.listing().await else {
            return Ok(());
        };

        // A file renamed to another listed name keeps its offset under the new name.
        let mut files = std::mem::take(&mut self.files);
        let mut renamed = FxHashMap::default();
        for entry in &listing.listed {
            if let Some(tracked) = files.get_mut(&entry.fingerprint)
                && let Some(name) = tracked.take_name(entry)
            {
                renamed.insert(entry.fingerprint, name);
            }
        }

        // Drain the open handles, so a rotated file's last lines go before its successor's.
        let passed_over = self.drain(&mut files).await?;

        // A file that took the name of one that is gone is that one written anew.
        let mut replaced = self.replaced(&mut files, &renamed, &listing).await;
        self.has_listed = true;
        let HistoryFiles {
            mut listed,
            present,
            unreadable,
            unread,
        } = listing;

        // Forget files no longer listed, except one under a path the listing couldn't read, and
        // a held one with a handle, which drains through it once released, even if released
        // since it was passed over. Then open and read new and changed files, the most
        // recently modified first, so the cap keeps the newest open; held files count toward
        // the cap.
        files.retain(|fingerprint, tracked| {
            present.contains(fingerprint)
                || unreadable.iter().any(|path| tracked.path.starts_with(path))
                || passed_over.contains(fingerprint)
                || (tracked.file.is_some() && self.is_held(*fingerprint))
        });
        let mut open = files
            .values()
            .filter(|tracked| tracked.file.is_some())
            .count();
        listed.sort_by_key(|listed| Reverse(listed.modified));
        let mut has_slot_by_age = true;
        for listed in listed {
            let fingerprint = listed.fingerprint;
            if files
                .get(&fingerprint)
                .is_some_and(|tracked| tracked.file.is_some())
            {
                continue;
            }
            // Walking newest first, once a file finds no slot, no older file after it does.
            has_slot_by_age = has_slot_by_age
                && (open < self.open_cap
                    || oldest_open(&mut files, &present, &self.held.borrow())
                        .is_some_and(|oldest| oldest.modified < listed.modified));
            // A held file takes the slot of the least recently modified file that isn't held,
            // whatever their modification times: once moved out of its pattern, a handle is
            // the only way left to its lines.
            let held = self.is_held(fingerprint);
            let can_take_slot = has_slot_by_age
                || (held && oldest_open(&mut files, &present, &self.held.borrow()).is_some());
            let tracked = match files.entry(fingerprint) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(_) if self.is_expired(listed.modified) => continue,
                Entry::Vacant(entry) => {
                    let tracked = entry.insert(self.track(&listed));
                    if let Some(readings) = replaced.remove(&fingerprint) {
                        tracked.begin_reading(fingerprint, readings);
                    }
                    tracked
                }
            };
            if tracked.is_finished {
                continue;
            }
            let idle = tracked.is_idle(listed.len, listed.modified);
            self.observe(fingerprint, tracked, listed.len);
            if (idle || held) && !can_take_slot {
                continue;
            }
            let Some(mut file) = open_as(&tracked.path, fingerprint).await else {
                tracked.read_failed = true;
                continue;
            };
            let stop = if held {
                ReadStop::Hold
            } else {
                self.read(&mut file, fingerprint, tracked).await?
            };
            // A file held mid-read takes a slot the same way. Only when every handle is held
            // does it go without. A finished file needs none.
            if tracked.is_finished || (!can_take_slot && matches!(stop, ReadStop::End)) {
                continue;
            }
            if open < self.open_cap {
                open += 1;
            } else if let Some(oldest) = oldest_open(&mut files, &present, &self.held.borrow()) {
                oldest.file = None;
            } else {
                continue;
            }
            if let Some(tracked) = files.get_mut(&fingerprint) {
                tracked.file = Some(file);
            }
        }
        self.files = files;
        self.report_unread(unread);
        Ok(())
    }

    /// Name failures from the directory walk and from opening or reading individual files.
    fn report_unread(&self, mut unread: Vec<(PathBuf, UnreadPathReason)>) {
        for tracked in self.files.values().filter(|file| file.read_failed) {
            unread.push((tracked.path.clone(), UnreadPathReason::Unreadable));
        }
        let paths = unread
            .into_iter()
            .map(|(path, reason)| {
                let unread = UnreadPath {
                    stream: self.surface.stream.clone(),
                    reason,
                };
                (path, unread)
            })
            .collect();
        self.unread
            .replace(&self.root, &self.surface.pattern, paths);
    }

    /// Reads each of `files` through its open handle, except a held one, and returns the files
    /// held before or during their read.
    async fn drain(
        &self,
        files: &mut FxHashMap<FileFingerprint, Tracked>,
    ) -> Result<Vec<FileFingerprint>, SinkClosedError> {
        let mut passed_over = Vec::new();
        for (fingerprint, tracked) in files {
            let Some(mut file) = tracked.file.take() else {
                continue;
            };
            // A held file must be eligible for a fresh read as soon as it resumes.
            tracked.partial_end = 0;
            let stop = if self.is_held(*fingerprint) {
                ReadStop::Hold
            } else {
                self.read(&mut file, *fingerprint, tracked).await?
            };
            if matches!(stop, ReadStop::Hold) {
                passed_over.push(*fingerprint);
            }
            if !tracked.is_finished {
                tracked.file = Some(file);
            }
        }
        Ok(passed_over)
    }

    /// The files to tail.
    async fn listing(&self) -> Option<HistoryFiles> {
        // One blocking task: through `tokio::fs`, each folder read and each file's metadata
        // would wait its own turn in the blocking pool. The span keeps its logs on this stream.
        let (root, surface, span) = (self.root.clone(), self.surface.clone(), Span::current());
        let read = move || span.in_scope(|| HistoryFiles::read(&root, &surface));
        let listing = tokio::task::spawn_blocking(read).await;
        match listing.expect("a listing doesn't panic") {
            Ok(listing) => Some(listing),
            Err(error) => {
                self.report_unread(vec![(self.root.clone(), UnreadPathReason::Unreadable)]);
                debug!(root = %self.root.display(), %error, "tailed files not listed this poll");
                None
            }
        }
    }

    /// Where the newly listed file `fingerprint` at `path` starts: its acknowledged cursor
    /// when the cursor is within its length or the file is compressed, else 0. A file moved here
    /// from another surface mid-run resends the lines read there but not yet acknowledged;
    /// `event_id` drops them. Also the reading its lines belong to: a new one for a file that is
    /// shorter than its cursor, and for one whose reading wasn't closed, so that an id never names
    /// what was read before and after a rewrite nobody saw.
    fn start_of(
        &self,
        path: &Path,
        fingerprint: FileFingerprint,
        len: u64,
    ) -> (u64, FileContext, Option<FileReading>) {
        start_of(&self.cursors.borrow(), path, fingerprint, len)
    }

    /// The newly `listed` file, from where it starts.
    fn track(&self, listed: &HistoryFile) -> Tracked {
        let (offset, context, reading) =
            self.start_of(&listed.path, listed.fingerprint, listed.len);
        Tracked {
            session: None,
            path: listed.path.clone(),
            offset,
            newlines: (offset == 0).then_some(0),
            partial_end: 0,
            seen: None,
            context,
            reading,
            was_missing: false,
            modified: listed.modified,
            file: None,
            is_finished: false,
            read_failed: false,
        }
    }

    /// Whether a file last written at `modified` holds an expired session, which the server would
    /// only delete again. One written again later is read then.
    fn is_expired(&self, modified: Option<SystemTime>) -> bool {
        self.expiry
            .zip(modified)
            .is_some_and(|(expiry, modified)| modified < expiry.cutoff(observed_time()))
    }

    fn is_held(&self, fingerprint: FileFingerprint) -> bool {
        self.held.borrow().contains(&fingerprint)
    }

    /// Sends each complete line after the file's offset through `file`; a partial last line
    /// waits for the next poll, except at a compressed file's end, where it is never sent, and a
    /// file the delivery holds stops at once. A read error skips the file until then.
    async fn read(
        &self,
        file: &mut File,
        fingerprint: FileFingerprint,
        tracked: &mut Tracked,
    ) -> Result<ReadStop, SinkClosedError> {
        tracked.read_failed = false;
        let mut reader = FileReader {
            harness: self.harness.as_ref(),
            surface: &self.surface,
            destination: Destination::Live(self),
        };
        match reader.read_lines(file, fingerprint, tracked).await {
            Ok(stop) => Ok(stop),
            Err(ReadError::Sink(error)) => Err(error),
            Err(ReadError::Read(error)) => {
                tracked.read_failed = true;
                debug!(path = %tracked.path.display(), %error, "tailed file skipped this poll");
                Ok(ReadStop::End)
            }
        }
    }
}

struct FileReader<'a> {
    harness: &'a dyn Harness,
    surface: &'a JsonlTail,
    destination: Destination<'a>,
}

enum Destination<'a> {
    Live(&'a Tailer),
    History {
        visit: &'a mut (dyn FnMut(HistoryLine<'_>) + Send),
        resumed: bool,
        prefix: &'a mut history::Prefix,
    },
}

impl FileReader<'_> {
    fn is_held(&self, fingerprint: FileFingerprint) -> bool {
        matches!(self.destination, Destination::Live(tailer) if tailer.is_held(fingerprint))
    }

    async fn read_lines(
        &mut self,
        file: &mut File,
        fingerprint: FileFingerprint,
        tracked: &mut Tracked,
    ) -> Result<ReadStop, ReadError> {
        if is_compressed(&tracked.path) {
            return self.read_compressed(file, fingerprint, tracked).await;
        }
        let metadata = file.metadata().await?;
        let len = metadata.len();
        tracked.modified = metadata.modified().ok();
        tracked.observe_len(fingerprint, len);
        if tracked.is_current(len, tracked.modified) {
            if let Destination::Live(tailer) = self.destination {
                tailer.observe(fingerprint, tracked, len);
            }
            return Ok(ReadStop::End);
        }
        let mut sample = sample_before(file, tracked.offset).await?;
        let is_same = match tracked.seen {
            Some(seen) => seen.sample == hash_of(&sample),
            // A cursor saves no sample. A rewrite that holds a line's end just there isn't noticed.
            None => is_after_line(&sample, file).await?,
        };
        if !is_same {
            tracked.rewind(fingerprint);
            sample.clear();
        }
        match &mut self.destination {
            Destination::Live(tailer) => tailer.observe(fingerprint, tracked, len),
            Destination::History {
                resumed, prefix, ..
            } => {
                *resumed = tracked.offset != 0;
                if !*resumed {
                    **prefix = history::Prefix::default();
                }
            }
        }
        if tracked.newlines.is_none() {
            file.seek(SeekFrom::Start(0)).await?;
            let read = Skipped::read(&mut BufReader::new(&mut *file), tracked.offset).await?;
            tracked.newlines = Some(read.newlines);
        }
        file.seek(SeekFrom::Start(tracked.offset)).await?;
        // A file written again while it is read is known by the sample at the next poll, so the read
        // ends where the file did.
        // Avoid a trip to the blocking pool per 8 KiB on a whole history.
        let unread = BufReader::with_capacity(self.buffer_size(), file.take(len - tracked.offset));
        let stop = self
            .send_lines(unread, fingerprint, tracked, &mut sample)
            .await;
        tracked.seen = Some(Seen {
            sample: hash_of(&sample),
            modified: tracked.modified,
        });
        stop
    }

    /// Decodes the compressed `file` from its start, skips to its offset and sends each
    /// complete line after it, finishing the file at its end, or until the agent restarts when
    /// its data doesn't decode. One that decodes shorter than its offset isn't the file the
    /// offset was saved for, so it is read again from 0 next poll.
    async fn read_compressed(
        &mut self,
        file: &mut File,
        fingerprint: FileFingerprint,
        tracked: &mut Tracked,
    ) -> Result<ReadStop, ReadError> {
        match self.decode_lines(file, fingerprint, tracked).await {
            Err(ReadError::Read(error))
                if matches!(self.destination, Destination::Live(_)) && is_undecodable(&error) =>
            {
                debug!(path = %tracked.path.display(), %error, "compressed tailed file left until the agent restarts");
                tracked.is_finished = true;
                tracked.read_failed = true;
                Ok(ReadStop::End)
            }
            read => read,
        }
    }

    // shortcut: a restart decodes each compressed file up to its cursor to find its end; save
    // that a file was read to its end with its cursor if restarts over many compressed rollouts
    // show in a profile.
    async fn decode_lines(
        &mut self,
        file: &mut File,
        fingerprint: FileFingerprint,
        tracked: &mut Tracked,
    ) -> Result<ReadStop, ReadError> {
        file.seek(SeekFrom::Start(0)).await?;
        let mut decoder = ZstdDecoder::new(BufReader::with_capacity(self.buffer_size(), file));
        decoder.multiple_members(true);
        let mut decoded = BufReader::new(decoder);
        let skipped = Skipped::read(&mut decoded, tracked.offset).await?;
        if skipped.bytes < tracked.offset {
            tracked.rewind(fingerprint);
            return Ok(ReadStop::End);
        }
        tracked.newlines = Some(skipped.newlines);
        let stop = self
            .send_lines(decoded, fingerprint, tracked, &mut Vec::new())
            .await?;
        tracked.is_finished = matches!(stop, ReadStop::End);
        Ok(stop)
    }

    fn buffer_size(&self) -> usize {
        match self.destination {
            Destination::Live(_) => 8192,
            Destination::History { .. } => 256 * 1024,
        }
    }

    /// Sends each complete line `reader` holds from the file's offset on; a partial last line
    /// waits for the next read, and a file the delivery holds stops at once. `sample` then holds the
    /// ends of what was sent ([`extend_sample`]).
    async fn send_lines(
        &mut self,
        mut reader: impl AsyncBufRead + Unpin,
        fingerprint: FileFingerprint,
        tracked: &mut Tracked,
        sample: &mut Vec<u8>,
    ) -> Result<ReadStop, ReadError> {
        let read_at_unix_nanos = unix_nanos_now();
        let mut next = Vec::new();
        loop {
            let mut buffer = std::mem::take(&mut next);
            if buffer.is_empty() && reader.read_until(b'\n', &mut buffer).await? == 0 {
                if self.is_held(fingerprint) {
                    return Ok(ReadStop::Hold);
                }
                return Ok(ReadStop::End);
            }
            let mut from = 0;
            for to in joined_lines(&buffer).into_iter().chain([buffer.len()]) {
                let text = &buffer[from..to];
                let whole = text.len() == buffer.len();
                from = to;
                // The offset stays after the last line sent, where the file resumes on release. A
                // hold that came while the last line was sent stops the read too, so the file keeps
                // its handle.
                if self.is_held(fingerprint) {
                    return Ok(ReadStop::Hold);
                }
                // Only the last object can still be growing. Earlier ones are ready even if
                // the writer stopped halfway through the next.
                if !text.ends_with(b"\n") && !is_json_object(text) {
                    tracked.partial_end = tracked.offset + text.len() as u64;
                    return Ok(ReadStop::End);
                }
                let start = tracked.offset;
                let end = start + text.len() as u64;
                if let Destination::History { prefix, .. } = &mut self.destination {
                    prefix.add(text);
                }
                extend_sample(sample, text);
                tracked.offset = end;
                let newlines = tracked.newlines.unwrap_or_default();
                tracked.newlines = Some(newlines + u64::from(text.ends_with(b"\n")));
                let body = text.strip_suffix(b"\n").unwrap_or(text);
                if body.is_empty() {
                    continue;
                }
                let readable = repaired_line(body);
                self.harness
                    .file_context(self.surface, readable.as_bytes(), &mut tracked.context);
                // Live delivery sends the original bytes. Release a repaired copy
                // before waiting for lookahead or a full queue.
                let readable =
                    matches!(self.destination, Destination::History { .. }).then_some(readable);
                // A running total can precede the record naming its response. Read ahead only
                // for a provisional line, without advancing the cursor over the next one.
                let mut read = Ok(0);
                if to == buffer.len()
                    && let Some(finish) = self.harness.following_line(&tracked.context)
                {
                    read = reader.read_until(b'\n', &mut next).await;
                    if read.is_ok() && !next.is_empty() {
                        finish(&mut tracked.context, &next);
                    }
                }
                let tailer = match &mut self.destination {
                    Destination::Live(tailer) => tailer,
                    Destination::History { visit, .. } => {
                        visit(HistoryLine {
                            body: readable
                                .as_deref()
                                .filter(|_| body.len() <= crate::forward::COLLECTOR_LIMIT),
                            context: &tracked.context,
                            offset: start,
                            number: newlines + 1,
                        });
                        read?;
                        continue;
                    }
                };
                // The common case is a line of its own. Hand its buffer to the sender so even
                // a large transcript entry doesn't need a second copy.
                let body = if whole {
                    let len = body.len();
                    buffer.truncate(len);
                    std::mem::take(&mut buffer)
                } else {
                    body.to_vec()
                };
                let line = Line {
                    stream: self.surface.stream.clone(),
                    path: tracked.path.clone(),
                    fingerprint,
                    number: newlines + 1,
                    start,
                    end,
                    body,
                    // Each line carries its own context so its cursor needs nothing else; a
                    // context is a version and a few short keys.
                    context: tracked.context.clone(),
                    reading: tracked.reading.clone(),
                    read_at_unix_nanos,
                };
                tailer.sink.send(line).await.map_err(|_| SinkClosedError)?;
                read?;
            }
        }
    }
}

/// The start of a file passed over before the first line of a read.
struct Skipped {
    /// Fewer than asked for when the file ends before them.
    bytes: u64,
    newlines: u64,
}

impl Skipped {
    /// Reads the next `len` bytes of `reader`.
    async fn read(reader: &mut (impl AsyncBufRead + Unpin), len: u64) -> io::Result<Self> {
        let mut skipped = Self {
            bytes: 0,
            newlines: 0,
        };
        let mut reader = reader.take(len);
        loop {
            let read = reader.fill_buf().await?;
            if read.is_empty() {
                return Ok(skipped);
            }
            let len = read.len();
            skipped.bytes += len as u64;
            skipped.newlines += read.split(|&byte| byte == b'\n').skip(1).count() as u64;
            reader.consume(len);
        }
    }
}

/// The byte offsets between JSON objects joined by a missing newline. A tailer that saw the
/// first before the second arrived has sent it already ([`is_json_object`]).
fn joined_lines(text: &[u8]) -> Vec<usize> {
    // Don't copy the whole line to replace its newline. Look for a possible boundary before
    // asking the JSON parser whether it's inside a string.
    let body = text.strip_suffix(b"\n").unwrap_or(text);
    if !body.trim_ascii_start().starts_with(b"{") {
        return Vec::new();
    }
    if let Ok(line) = str::from_utf8(body)
        && !line
            .match_indices('}')
            .any(|(at, _)| line[at + 1..].trim_ascii_start().starts_with('{'))
    {
        return Vec::new();
    }
    let readable = repaired_line(body);
    let mut objects = serde_json::Deserializer::from_str(&readable).into_iter::<IgnoredAny>();
    let mut lines = Vec::new();
    while let Some(Ok(_)) = objects.next() {
        let end = objects.byte_offset();
        if !text[end..].trim_ascii_start().starts_with(b"{") {
            break;
        }
        lines.push(end);
    }
    lines
}

/// Whether `line`, a file's last, without a newline, is a whole JSON object, which no longer text
/// starts with: what follows it is another line.
fn is_json_object(line: &[u8]) -> bool {
    let line = line.trim_ascii();
    line.starts_with(b"{")
        && line.ends_with(b"}")
        && serde_json::from_str::<IgnoredAny>(&repaired_line(line)).is_ok()
}

/// Whether `error`, from decoding a compressed file, says its data doesn't decode. The file
/// never changes once written, so decoding it again can't help. An error the file system raised,
/// which carries an OS error code, may pass, and so may a stream that ends early, as one another
/// program is still writing does.
fn is_undecodable(error: &io::Error) -> bool {
    error.raw_os_error().is_none() && error.kind() != io::ErrorKind::UnexpectedEof
}

/// Opens `path` if it is still the file `fingerprint`, identified by its open handle in case
/// it was replaced since the listing.
async fn open_as(path: &Path, fingerprint: FileFingerprint) -> Option<File> {
    let path = path.to_owned();
    let opened = tokio::task::spawn_blocking(move || {
        // A path replaced by a pipe after the listing mustn't block the whole surface.
        let flags =
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC;
        let file = std::fs::File::from(rustix::fs::open(path, flags, rustix::fs::Mode::empty())?);
        let metadata = FileMetadata::of_open(&file)?;
        io::Result::Ok((file, metadata))
    });
    let (file, metadata) = opened.await.expect("opening a file doesn't panic").ok()?;
    (metadata.fingerprint == fingerprint).then(|| File::from_std(file))
}

/// The files to tail, by identity.
pub struct HistoryFiles {
    /// Each file once, preferring its own name to a link.
    pub listed: Vec<HistoryFile>,
    /// Every listed file.
    present: FxHashSet<FileFingerprint>,
    /// The folders and files under the root that couldn't be read this time.
    unreadable: Vec<PathBuf>,
    /// Each path that isn't read, and why.
    pub unread: Vec<(PathBuf, UnreadPathReason)>,
}

impl HistoryFiles {
    /// The files under `root` that `surface` tails. The cursor file stores paths as text, so a path
    /// that isn't UTF-8 is skipped.
    pub fn read(root: &Path, surface: &JsonlTail) -> io::Result<Self> {
        let mut listed = Vec::new();
        let mut present = FxHashSet::default();
        let mut unread = Vec::new();
        let Matched {
            files,
            mut unreadable,
        } = list(root, surface)?;
        for path in files {
            if path.to_str().is_none() {
                debug!(path = %path.display(), "tailed file skipped: its path isn't UTF-8");
                unread.push((path, UnreadPathReason::NameNotUtf8));
                continue;
            }
            let metadata = match found(FileMetadata::at(&path)) {
                Ok(Some(metadata)) => metadata,
                // Removed since the listing.
                Ok(None) => continue,
                Err(error) => {
                    debug!(path = %path.display(), %error, "tailed file not listed this poll");
                    unreadable.push(path);
                    continue;
                }
            };
            if present.insert(metadata.fingerprint) {
                listed.push(HistoryFile {
                    path,
                    fingerprint: metadata.fingerprint,
                    len: metadata.len,
                    modified: metadata.modified,
                });
            }
        }
        unread.extend(unreadable.iter().map(|path| {
            // A link that stays inside the root is followed, so one left here leads out of it.
            let reason = if path.is_symlink() && path.exists() {
                UnreadPathReason::LinkOutside
            } else {
                UnreadPathReason::Unreadable
            };
            (path.clone(), reason)
        }));
        Ok(Self {
            listed,
            present,
            unreadable,
            unread,
        })
    }
}

/// A file found by a listing.
pub struct HistoryFile {
    /// The name to stamp on each record.
    pub path: PathBuf,
    fingerprint: FileFingerprint,
    len: u64,
    modified: Option<SystemTime>,
}

/// The least recently modified file still listed in `present` that holds an open handle and
/// isn't `held`. A held file keeps its handle, the only way left to its lines once it is moved
/// out of its pattern.
fn oldest_open<'a>(
    files: &'a mut FxHashMap<FileFingerprint, Tracked>,
    present: &FxHashSet<FileFingerprint>,
    held: &Held,
) -> Option<&'a mut Tracked> {
    files
        .iter_mut()
        .filter(|(fingerprint, tracked)| {
            tracked.file.is_some() && present.contains(fingerprint) && !held.contains(fingerprint)
        })
        .map(|(_, tracked)| tracked)
        .min_by_key(|tracked| tracked.modified)
}

/// Where a read of a file stopped.
enum ReadStop {
    /// At its last complete line, or at a read error.
    End,
    /// At a hold, after the last line sent before it.
    Hold,
}

/// A read of a tailed file stopped before its last complete line.
#[derive(Debug, Error)]
enum ReadError {
    #[error("cannot read the tailed file")]
    Read(#[from] io::Error),
    #[error(transparent)]
    Sink(#[from] SinkClosedError),
}

/// What the tailer reads of a file's metadata.
struct FileMetadata {
    fingerprint: FileFingerprint,
    len: u64,
    modified: Option<SystemTime>,
}

impl FileMetadata {
    /// The metadata of the file at `path`, or of the file it links to.
    fn at(path: &Path) -> io::Result<Self> {
        Self::read(CWD, path, AtFlags::empty())
    }

    /// The metadata of the open file `file`.
    fn of_open(file: &std::fs::File) -> io::Result<Self> {
        Self::read(file, Path::new(""), AtFlags::EMPTY_PATH)
    }

    /// Asks the kernel itself: `std::fs::Metadata::created` fails unless the binary is linked with
    /// glibc, and a release's is linked with musl.
    fn read(folder: impl AsFd, path: &Path, flags: AtFlags) -> io::Result<Self> {
        let mask = StatxFlags::BASIC_STATS | StatxFlags::BTIME;
        let stat = statx(folder, path, flags, mask)?;
        let since_epoch =
            |seconds: i64, nanos| Some(Duration::new(seconds.try_into().ok()?, nanos));
        let has_birth_time =
            StatxFlags::from_bits_retain(stat.stx_mask).contains(StatxFlags::BTIME);
        Ok(Self {
            fingerprint: FileFingerprint {
                device: makedev(stat.stx_dev_major, stat.stx_dev_minor),
                inode: stat.stx_ino,
                birth_unix_nanos: has_birth_time
                    .then(|| since_epoch(stat.stx_btime.tv_sec, stat.stx_btime.tv_nsec))
                    .flatten()
                    .and_then(|since| since.as_nanos().try_into().ok()),
            },
            len: stat.stx_size,
            modified: since_epoch(stat.stx_mtime.tv_sec, stat.stx_mtime.tv_nsec)
                .map(|since| UNIX_EPOCH + since),
        })
    }
}

/// The current time, which a line or captured record carries as when the agent read it.
pub(crate) fn unix_nanos_now() -> u64 {
    let elapsed = observed_time()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
}

#[expect(
    clippy::disallowed_methods,
    reason = "the agent timestamps reads and compares file modification times to its clock"
)]
pub(crate) fn observed_time() -> SystemTime {
    SystemTime::now()
}

fn is_recent(modified: Option<SystemTime>) -> bool {
    modified.is_some_and(|at| {
        observed_time()
            .duration_since(at)
            .unwrap_or_else(|e| e.duration())
            < Duration::from_hours(24)
    })
}

/// The paths a listing matched under a root.
#[derive(Debug, PartialEq)]
struct Matched {
    /// The files matching the pattern.
    files: Vec<PathBuf>,
    /// The folders under the root that couldn't be read, so the files under them don't look
    /// removed, and the links that lead out of the root or can't be followed.
    unreadable: Vec<PathBuf>,
}

/// An entry of a listed folder that a surface wants.
struct Wanted {
    path: PathBuf,
    kind: WantedKind,
    /// Whether the entry is a link to its file or folder.
    is_link: bool,
}

enum WantedKind {
    /// One of the surface's files.
    File,
    /// A folder that can hold some.
    Folder,
    /// A link that leads out of the root, or that can't be followed.
    Unread,
}

/// The files under `root` that `surface` matches, those reached through a link last, so a file also
/// listed without one keeps its own path. A missing folder holds no files; a root that can't be read
/// fails the listing.
fn list(root: &Path, surface: &JsonlTail) -> io::Result<Matched> {
    let mut files = Vec::new();
    let mut linked_files = Vec::new();
    let mut unreadable = Vec::new();
    let mut folders = vec![(root.to_owned(), 0, false)];
    while let Some((folder, depth, is_linked)) = folders.pop() {
        match matching(&folder, depth, surface, root) {
            Ok(entries) => {
                for Wanted {
                    path,
                    kind,
                    is_link,
                } in entries
                {
                    let is_linked = is_linked || is_link;
                    match kind {
                        WantedKind::File if is_linked => linked_files.push(path),
                        WantedKind::File => files.push(path),
                        WantedKind::Folder => folders.push((path, depth + 1, is_linked)),
                        WantedKind::Unread => unreadable.push(path),
                    }
                }
            }
            Err(error) if depth == 0 => return Err(error),
            Err(error) => {
                debug!(folder = %folder.display(), %error, "tailed folder not listed this poll");
                unreadable.push(folder);
            }
        }
    }
    files.append(&mut linked_files);
    Ok(Matched { files, unreadable })
}

/// The entries of `folder`, `depth` folders below `root`, that `surface` wants. A missing folder
/// holds none. A listing walks every transcript kept, so an entry's path is built only once its
/// name matches.
fn matching(
    folder: &Path,
    depth: usize,
    surface: &JsonlTail,
    root: &Path,
) -> io::Result<Vec<Wanted>> {
    let mut matches = Vec::new();
    let Some(entries) = found(std::fs::read_dir(folder))? else {
        return Ok(matches);
    };
    let holds_files = depth == surface.file_depth();
    for entry in entries {
        let entry = entry?;
        if !surface.matches_at(depth, &entry.file_name()) {
            continue;
        }
        let Some(file_type) = found(entry.file_type())? else {
            continue;
        };
        let is_link = file_type.is_symlink();
        let target = if is_link {
            match found(link_target(&entry.path(), root)) {
                Ok(Some(target)) => target,
                // A link to nothing holds nothing.
                Ok(None) => continue,
                Err(_) => LinkTarget::Unreadable,
            }
        } else {
            LinkTarget::Inside(file_type)
        };
        let kind = match target {
            LinkTarget::Inside(file) if holds_files && file.is_file() => WantedKind::File,
            LinkTarget::Inside(folder) if !holds_files && folder.is_dir() => WantedKind::Folder,
            LinkTarget::Inside(_) => continue,
            LinkTarget::Outside | LinkTarget::Unreadable => WantedKind::Unread,
        };
        matches.push(Wanted {
            path: entry.path(),
            kind,
            is_link,
        });
    }
    Ok(matches)
}

/// What a link leads to.
enum LinkTarget {
    /// A file or folder under the root.
    Inside(std::fs::FileType),
    /// One anywhere else.
    Outside,
    /// One that can't be found out.
    Unreadable,
}

/// What the link at `path` leads to, past every link on the way.
fn link_target(path: &Path, root: &Path) -> io::Result<LinkTarget> {
    let target = path.canonicalize()?;
    if !target.starts_with(root.canonicalize()?) {
        return Ok(LinkTarget::Outside);
    }
    let file_type = std::fs::metadata(target)?.file_type();
    Ok(LinkTarget::Inside(file_type))
}

/// Whether the file `fingerprint` is still at `path` and holds no line after `offset`.
pub(crate) async fn is_read_whole(
    path: PathBuf,
    fingerprint: FileFingerprint,
    offset: u64,
) -> bool {
    let read = tokio::task::spawn_blocking(move || {
        use std::io::{BufRead as _, Seek as _};
        let file = std::fs::File::open(&path)?;
        if FileMetadata::of_open(&file)?.fingerprint != fingerprint {
            return Ok(false);
        }
        let mut rest = std::io::BufReader::new(file);
        rest.seek(SeekFrom::Start(offset))?;
        // The blank lines at a file's end are never sent.
        loop {
            let bytes = rest.fill_buf()?;
            let blank = bytes.iter().take_while(|&&byte| byte == b'\n').count();
            if blank == 0 {
                return io::Result::Ok(bytes.is_empty());
            }
            rest.consume(blank);
        }
    });
    read.await
        .expect("reading a file's end doesn't panic")
        .unwrap_or(false)
}

/// The metadata of each of `files`, by the index beside it; `None` when none can be read at its
/// path. All are read in one blocking task: one for each would wake a thread of the blocking pool
/// every time.
async fn stat_all(files: Vec<(usize, PathBuf)>) -> Vec<(usize, Option<FileMetadata>)> {
    tokio::task::spawn_blocking(move || {
        files
            .into_iter()
            .map(|(index, path)| (index, FileMetadata::at(&path).ok()))
            .collect()
    })
    .await
    .expect("reading metadata doesn't panic")
}

/// `result`, with a missing file or folder as `None`.
fn found<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use scry_pipeline::ReplacedReading;
    use scry_schema::HarnessVersion;

    use super::*;
    use crate::tests::{MODE, TestHarness, append, compress};

    mod claude_code;
    mod histories;
    mod readings;

    /// Roots under `home`, with no variable set and no worktree.
    fn roots(home: &Path) -> Roots {
        Roots::new(home.to_owned(), |_| None, None)
    }

    /// A tailer over `<home>/transcripts/*.jsonl` and the receiver of its lines.
    fn tailer(home: &Path) -> (Tailer, mpsc::Receiver<Line>) {
        let (_held_sender, held) = watch::channel(Held::default());
        tailer_with(home, &SavedCursors::default(), &held, 64)
    }

    /// A tailer of the test harness over `home`, resuming from `cursors`.
    fn tailer_with(
        home: &Path,
        cursors: &SavedCursors,
        held: &watch::Receiver<Held>,
        open_files: usize,
    ) -> (Tailer, mpsc::Receiver<Line>) {
        tailer_for_harness(TestHarness::new(), home, cursors, held, open_files)
    }

    /// A tailer with one handle that holds the file at `path` while it reads the line `body`,
    /// after the line's hold check and before its send, as the delivery holds a file whose
    /// refusal comes back during a read.
    fn tailer_holding(
        home: &Path,
        held_sender: &watch::Sender<Held>,
        body: &'static [u8],
        path: PathBuf,
    ) -> (Tailer, mpsc::Receiver<Line>) {
        let held = held_sender.subscribe();
        let held_sender = held_sender.clone();
        let harness = TestHarness::with_on_line(move |line| {
            if line == body {
                held_sender.send_modify(|held| {
                    held.insert(fingerprint_at(&path));
                });
            }
        });
        tailer_for_harness(harness, home, &SavedCursors::default(), &held, 1)
    }

    fn tailer_for_harness(
        harness: TestHarness,
        home: &Path,
        cursors: &SavedCursors,
        held: &watch::Receiver<Held>,
        open_files: usize,
    ) -> (Tailer, mpsc::Receiver<Line>) {
        let harnesses: Vec<Arc<dyn Harness>> = vec![Arc::new(harness)];
        let (sink, lines) = mpsc::channel(64);
        let (_cursor_sender, cursors) = watch::channel(cursors.clone());
        let roots = roots(home);
        let tailer = Tailer::for_harnesses(
            &harnesses,
            &roots,
            &cursors,
            &sink,
            held,
            &Options {
                open_files,
                expiry: None,
                states: Arc::default(),
            },
        )
        .pop()
        .expect("one JSONL surface");
        (tailer, lines)
    }

    /// The test harness's transcript surface, matching `pattern`.
    fn surface(pattern: &str) -> JsonlTail {
        let harness = TestHarness::new();
        let SurfaceSpec::JsonlTail(surface) = &harness.def().surfaces[0] else {
            panic!("a JSONL surface first")
        };
        JsonlTail {
            pattern: pattern.into(),
            ..surface.clone()
        }
    }

    async fn poll(tailer: &mut Tailer, lines: &mut mpsc::Receiver<Line>) -> Vec<(String, u64)> {
        poll_lines(tailer, lines, |_| {})
            .await
            .into_iter()
            .map(|line| (String::from_utf8(line.body).expect("utf-8"), line.start))
            .collect()
    }

    /// One poll, taking its lines as they come so a full queue never blocks it; `on_line`
    /// sees each line as it arrives.
    async fn poll_lines(
        tailer: &mut Tailer,
        lines: &mut mpsc::Receiver<Line>,
        mut on_line: impl FnMut(&Line),
    ) -> Vec<Line> {
        let mut read = Vec::new();
        let polled = tailer.poll();
        tokio::pin!(polled);
        loop {
            tokio::select! {
                result = &mut polled => {
                    assert!(result.is_ok());
                    break;
                }
                Some(line) = lines.recv() => {
                    on_line(&line);
                    read.push(line);
                }
            }
        }
        while let Ok(line) = lines.try_recv() {
            read.push(line);
        }
        read
    }

    async fn receive_initial_line(lines: &mut mpsc::Receiver<Line>) -> Line {
        tokio::time::timeout(POLL, lines.recv())
            .await
            .expect("the first poll should deliver a line")
            .expect("the tailer should keep the channel open")
    }

    fn lines_of(expected: &[(&str, u64)]) -> Vec<(String, u64)> {
        expected
            .iter()
            .map(|(body, offset)| ((*body).to_owned(), *offset))
            .collect()
    }

    proptest::proptest! {
        /// Any bytes, appended in any pieces, come out as their complete non-empty lines, each
        /// at its offset, and never panic the tailer.
        #[test]
        fn tailing_any_bytes_yields_their_complete_lines(
            content in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..512),
            cuts in proptest::collection::vec(0..512_usize, 0..4),
        ) {
            let runtime = tokio::runtime::Builder::new_current_thread().build().expect("a runtime");
            let read = runtime.block_on(async {
                let home = tempfile::tempdir().expect("tempdir");
                let folder = home.path().join("transcripts");
                std::fs::create_dir_all(&folder).expect("creates");
                let file = folder.join("s-1.jsonl");
                std::fs::write(&file, b"").expect("creates");
                let (mut tailer, mut lines) = tailer(home.path());
                let mut cuts: Vec<usize> = cuts.into_iter().map(|cut| cut.min(content.len())).collect();
                cuts.sort_unstable();
                cuts.push(content.len());
                let mut read = Vec::new();
                let mut start = 0;
                for cut in cuts {
                    let mut handle = std::fs::OpenOptions::new().append(true).open(&file).expect("opens");
                    std::io::Write::write_all(&mut handle, &content[start..cut]).expect("writes");
                    start = cut;
                    assert!(tailer.poll().await.is_ok());
                    while let Ok(line) = lines.try_recv() {
                        read.push((line.body, line.start));
                    }
                }
                read
            });
            let complete = content.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
            let mut expected = Vec::new();
            let mut offset = 0;
            for line in content[..complete].split_inclusive(|byte| *byte == b'\n') {
                if line.len() > 1 {
                    expected.push((line[..line.len() - 1].to_vec(), offset));
                }
                offset += line.len() as u64;
            }
            proptest::prop_assert_eq!(read, expected);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn active_files_deliver_complete_lines_before_the_next_listing_without_repeating_them() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let path = folder.join("live.jsonl");
        append(&path, "first\npart");
        let (tailer, mut lines) = tailer(home.path());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(tailer.run(cancel.clone()));
        let first = receive_initial_line(&mut lines).await;
        assert_eq!((first.body, first.start), (b"first".to_vec(), 0));

        // Let the first read reach EOF before completing its partial line.
        tokio::time::sleep(ACTIVE_POLL / 2).await;
        append(&path, "ial\nnext");
        let partial = tokio::time::timeout(POLL / 2, lines.recv())
            .await
            .expect("before the next listing")
            .expect("partial line completed");
        assert_eq!((partial.body, partial.start), (b"partial".to_vec(), 6));

        // Only a full poll can discover the new file.
        append(&folder.join("new.jsonl"), "new\n");
        let new = tokio::time::timeout(POLL * 2, lines.recv())
            .await
            .expect("next listing")
            .expect("new file");
        assert_eq!(new.body, b"new");
        append(&path, "\n");
        let next = tokio::time::timeout(POLL / 2, lines.recv())
            .await
            .expect("after the listing")
            .expect("next line");
        assert_eq!((next.body, next.start), (b"next".to_vec(), 14));
        cancel.cancel();
        task.await.expect("tail task").expect("tailing");
        assert!(lines.recv().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_that_paused_for_a_day_delivers_before_the_next_listing() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let path = folder.join("paused.jsonl");
        append(&path, "first\n");
        set_modified(&path, unix_nanos_now() / 1_000_000_000 - 24 * 60 * 60);
        let (tailer, mut lines) = tailer(home.path());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(tailer.run(cancel.clone()));
        assert_eq!(receive_initial_line(&mut lines).await.body, b"first");

        tokio::time::sleep(ACTIVE_POLL / 2).await;
        append(&path, "second\n");
        let next = tokio::time::timeout(OPEN_POLL, lines.recv())
            .await
            .expect("before the next listing")
            .expect("next line");
        assert_eq!(next.body, b"second");
        cancel.cancel();
        task.await.expect("tail task").expect("tailing");
    }

    #[tokio::test(start_paused = true)]
    async fn an_active_file_resumes_at_zero_after_an_observed_truncation() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let path = folder.join("live.jsonl");
        append(&path, "{}\n");
        let (tailer, mut lines) = tailer(home.path());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(tailer.run(cancel.clone()));
        let first = receive_initial_line(&mut lines).await;
        assert_eq!((first.body, first.start), (b"{}".to_vec(), 0));
        tokio::time::sleep(ACTIVE_POLL / 2).await;
        std::fs::write(&path, b"").expect("truncates");
        tokio::time::sleep(ACTIVE_POLL * 2).await;
        append(&path, "[]\n");
        let replacement = tokio::time::timeout(POLL / 2, lines.recv())
            .await
            .expect("before the next listing")
            .expect("equal-length replacement");
        assert_eq!((replacement.body, replacement.start), (b"[]".to_vec(), 0));
        cancel.cancel();
        task.await.expect("tail task").expect("tailing");
        assert!(lines.recv().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn an_unchanged_partial_line_is_rechecked_only_at_the_next_listing() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let path = folder.join("live.jsonl");
        append(&path, "first\n");
        let (tailer, mut lines) = tailer(home.path());
        let cancel = CancellationToken::new();
        let task = tokio::spawn(tailer.run(cancel.clone()));
        assert_eq!(receive_initial_line(&mut lines).await.body, b"first");
        tokio::time::sleep(ACTIVE_POLL / 2).await;
        append(&path, "part.");
        tokio::time::sleep(ACTIVE_POLL * 2).await;

        // A same-size rewrite exposes a redundant read without changing the length.
        std::fs::write(&path, b"first\npart\n").expect("rewrites");
        assert!(tokio::time::timeout(POLL / 2, lines.recv()).await.is_err());
        let part = tokio::time::timeout(POLL, lines.recv())
            .await
            .expect("next listing")
            .expect("completed line");
        assert_eq!((part.body, part.start), (b"part".to_vec(), 6));
        cancel.cancel();
        task.await.expect("tail task").expect("tailing");
        assert!(lines.recv().await.is_none());
    }

    /// The tailer has no cursor of the expired file, as after its session was deleted and the cursor
    /// file lost.
    #[tokio::test]
    async fn an_expired_file_is_read_only_once_it_is_written_again() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let (expired, kept) = (folder.join("expired.jsonl"), folder.join("kept.jsonl"));
        append(&expired, "one\n");
        append(&kept, "kept\n");
        let day_ago = unix_nanos_now() / 1_000_000_000 - 24 * 60 * 60;
        set_modified(&expired, day_ago - 1);
        // A minute inside, so a slow run doesn't pass the cutoff.
        set_modified(&kept, day_ago + 60);
        let (mut tailer, mut read) = tailer(home.path());
        tailer.expiry = Some(1.try_into().expect("a valid expiry"));
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("kept", 0)]));

        append(&expired, "two\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("one", 0), ("two", 4)])
        );
    }

    #[tokio::test]
    async fn a_cursor_resumes_only_the_file_it_was_saved_for() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let path = |name: &str| folder.join(format!("{name}.jsonl"));
        for name in ["same", "reborn", "renamed"] {
            append(&path(name), &format!("{name}-1\n{name}-2\n"));
        }
        let cursor = |name: &str, fingerprint: FileFingerprint| FileCursor {
            path: path(name),
            fingerprint,
            offset: u64::try_from(name.len()).expect("a short name") + 3,
            context: FileContext::default(),
            reading: None,
            left: None,
        };
        let same = cursor("same", fingerprint_at(&path("same")));
        // The inode of a deleted file, reused by a new file born later.
        let reborn = born_fingerprint_at(&path("reborn"));
        let reborn = cursor(
            "reborn",
            FileFingerprint {
                birth_unix_nanos: reborn.birth_unix_nanos.map(|birth| birth - 1),
                ..reborn
            },
        );
        // Saved under its old name, then renamed while the agent was stopped.
        let renamed = cursor("renamed", born_fingerprint_at(&path("renamed")));
        std::fs::rename(path("renamed"), folder.join("moved.jsonl")).expect("renames");
        let cursors = [same, reborn, renamed].into_iter().collect();
        let (_held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &cursors, &held, 64);
        let mut lines = poll(&mut tailer, &mut read).await;
        lines.sort();
        assert_eq!(
            lines,
            lines_of(&[
                ("reborn-1", 0),
                ("reborn-2", 9),
                ("renamed-2", 10),
                ("same-2", 7),
            ])
        );
    }

    #[tokio::test]
    async fn a_file_moved_to_another_surface_of_its_harness_resumes() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        let archive = home.path().join("archive");
        std::fs::create_dir_all(&folder).expect("creates");
        std::fs::create_dir_all(&archive).expect("creates");
        let file = folder.join("a.jsonl");
        append(&file, "one\ntwo\n");
        let saved = FileCursor {
            path: file.clone(),
            fingerprint: born_fingerprint_at(&file),
            offset: 4,
            context: FileContext::default(),
            reading: None,
            left: None,
        };
        std::fs::rename(&file, archive.join("a.jsonl")).expect("moves");

        let harnesses: Vec<Arc<dyn Harness>> = vec![Arc::new(TestHarness::with_archive())];
        let (sink, mut lines) = mpsc::channel(64);
        let (_held_sender, held) = watch::channel(Held::default());
        let (_cursor_sender, cursors) = watch::channel(SavedCursors::from_iter([saved]));
        let roots = roots(home.path());
        let tailers = Tailer::for_harnesses(
            &harnesses,
            &roots,
            &cursors,
            &sink,
            &held,
            &Options {
                open_files: 64,
                expiry: None,
                states: Arc::default(),
            },
        );
        let mut read = Vec::new();
        for mut tailer in tailers {
            read.extend(poll(&mut tailer, &mut lines).await);
        }
        assert_eq!(read, lines_of(&[("two", 4)]));
    }

    #[tokio::test]
    async fn a_hold_on_a_reused_inode_does_not_hold_the_new_file() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("a.jsonl");
        append(&file, "one\n");
        let new = born_fingerprint_at(&file);
        // The held file was deleted, and this one took its inode.
        let deleted = FileFingerprint {
            birth_unix_nanos: new.birth_unix_nanos.map(|birth| birth - 1),
            ..new
        };
        let (_held_sender, held) = watch::channel(Held::from_iter([deleted]));
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 64);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("one", 0)]));
    }

    /// The device, inode and birth time of the file at `path`.
    fn fingerprint_at(path: &Path) -> FileFingerprint {
        FileMetadata::at(path).expect("exists").fingerprint
    }

    /// The fingerprint of the file at `path`, for a test that tells files apart by birth time.
    fn born_fingerprint_at(path: &Path) -> FileFingerprint {
        let fingerprint = fingerprint_at(path);
        assert!(
            fingerprint.birth_unix_nanos.is_some(),
            "the test folder's file system keeps no birth times"
        );
        fingerprint
    }

    #[test]
    fn a_cursor_resumes_by_inode_and_birth_time_or_else_by_path_device_and_inode() {
        let home = tempfile::tempdir().expect("tempdir");
        let path = home.path().join("transcripts/a.jsonl");
        let born = FileFingerprint {
            device: 1,
            inode: 2,
            birth_unix_nanos: Some(3),
        };
        let unborn = FileFingerprint {
            birth_unix_nanos: None,
            ..born
        };
        // (the listed file, the saved cursor's device and inode, where the file starts)
        let cases = [
            // A new device number, as after a reboot, keeps a born file's cursor.
            (born, (9, 2), 4),
            (unborn, (1, 2), 4),
            (unborn, (1, 3), 0),
            (unborn, (9, 2), 0),
        ];
        let (_held_sender, held) = watch::channel(Held::default());
        for (listed, (device, inode), start) in cases {
            let saved = FileCursor {
                path: path.clone(),
                fingerprint: FileFingerprint {
                    device,
                    inode,
                    ..listed
                },
                offset: 4,
                context: FileContext::default(),
                reading: None,
                left: None,
            };
            let cursors = SavedCursors::from_iter([saved]);
            let (tailer, _lines) = tailer_with(home.path(), &cursors, &held, 64);
            assert_eq!(
                tailer.start_of(&path, listed, 8).0,
                start,
                "{listed:?} from a cursor for {device}:{inode}"
            );
            // A file now shorter than its cursor was truncated, so it starts from 0.
            assert_eq!(tailer.start_of(&path, listed, 3).0, 0);
        }
    }

    #[tokio::test]
    async fn a_held_file_is_not_read_under_any_name() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("a.jsonl");
        let (held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 64);
        append(&file, "one\n");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("one", 0)]));
        let fingerprint = fingerprint_at(&file);
        held_sender.send_modify(|held| {
            held.insert(fingerprint);
        });
        append(&file, "two\n");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));

        // Renamed within the pattern, it stays held, while a new file at its old name is read.
        let renamed = folder.join("b.jsonl");
        std::fs::rename(&file, &renamed).expect("renames");
        append(&renamed, "three\n");
        append(&file, "new\n");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("new", 0)]));

        // Released, it goes on in order under its new name.
        held_sender.send_modify(Held::clear);
        let lines = poll_lines(&mut tailer, &mut read, |_| {}).await;
        let lines: Vec<_> = lines
            .iter()
            .map(|line| (line.body.as_slice(), line.start, line.path.as_path()))
            .collect();
        assert_eq!(
            lines,
            [
                (b"two".as_slice(), 4, renamed.as_path()),
                (b"three".as_slice(), 8, renamed.as_path())
            ]
        );
    }

    #[tokio::test]
    async fn a_held_file_moved_out_of_the_pattern_drains_once_released() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("held.jsonl");
        let (held_sender, held) = watch::channel(Held::default());
        // One handle, so a more recently written file competes for the held file's.
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 1);
        append(&file, "one\n");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("one", 0)]));
        let fingerprint = fingerprint_at(&file);
        held_sender.send_modify(|held| {
            held.insert(fingerprint);
        });

        // Written to and archived while held, then another file is written.
        append(&file, "two\n");
        std::fs::create_dir_all(home.path().join("archived")).expect("creates");
        std::fs::rename(&file, home.path().join("archived/held.jsonl")).expect("renames");
        append(&folder.join("other.jsonl"), "other\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("other", 0)])
        );
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));

        // Released, it drains through its handle.
        held_sender.send_modify(Held::clear);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("two", 4)]));
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
    }

    #[tokio::test]
    async fn held_files_count_toward_the_cap_and_keep_their_handles() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let (held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 1);
        // With one handle, `newer` takes it and `older` is read without one.
        let (older, newer) = older_and_newer(&folder, "one\n");
        assert_eq!(poll(&mut tailer, &mut read).await.len(), 2);
        assert_eq!(with_handles(&tailer), std::slice::from_ref(&newer));

        // Both held, then a more recently written file competes for the handle: the held
        // file keeps it, and neither the other nor `older` gets one.
        held_sender.send_modify(|held| {
            held.extend([fingerprint_at(&older), fingerprint_at(&newer)]);
        });
        append(&folder.join("other.jsonl"), "other\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("other", 0)])
        );
        assert_eq!(with_handles(&tailer), std::slice::from_ref(&newer));

        // Written to while held, the one with the handle archived, both drain once released.
        for file in [&older, &newer] {
            append(file, "two\n");
        }
        std::fs::create_dir_all(home.path().join("archived")).expect("creates");
        std::fs::rename(&newer, home.path().join("archived/newer.jsonl")).expect("renames");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        assert_eq!(with_handles(&tailer).len(), 1);
        held_sender.send_modify(Held::clear);
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("two", 4), ("two", 4)])
        );
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
    }

    #[tokio::test]
    async fn held_files_never_take_handles_past_the_cap() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let files: Vec<PathBuf> = (0..50)
            .map(|index| folder.join(format!("s-{index:02}.jsonl")))
            .collect();
        for file in &files {
            append(file, "one\n");
        }
        let (held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 2);
        assert_eq!(poll(&mut tailer, &mut read).await.len(), 50);
        assert_eq!(with_handles(&tailer).len(), 2);

        // Every file held, as when the collector refuses every batch, then released.
        held_sender.send_modify(|held| held.extend(files.iter().map(|file| fingerprint_at(file))));
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        assert_eq!(with_handles(&tailer).len(), 2);
        held_sender.send_modify(Held::clear);
        for _ in 0..2 {
            assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
            assert_eq!(with_handles(&tailer).len(), 2);
        }
    }

    #[tokio::test]
    async fn a_file_held_mid_read_without_a_handle_takes_one_and_drains_once_released() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let (held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 1);
        // With one handle, `newer` takes it and `older` is read without one.
        let (older, _) = older_and_newer(&folder, &("x".repeat(9) + "\n").repeat(1000));

        // Held once its first line arrives, and archived while held.
        let fingerprint = fingerprint_at(&older);
        std::fs::create_dir_all(home.path().join("archived")).expect("creates");
        let mut sent = poll_lines(&mut tailer, &mut read, |line| {
            if line.fingerprint == fingerprint && line.start == 0 {
                held_sender.send_modify(|held| {
                    held.insert(fingerprint);
                });
                std::fs::rename(&older, home.path().join("archived/older.jsonl")).expect("renames");
            }
        })
        .await;
        assert_eq!(with_handles(&tailer).len(), 1);
        sent.extend(poll_lines(&mut tailer, &mut read, |_| {}).await);
        assert_eq!(with_handles(&tailer).len(), 1);

        // Released, it drains through the handle it took.
        held_sender.send_modify(Held::clear);
        for _ in 0..2 {
            sent.extend(poll_lines(&mut tailer, &mut read, |_| {}).await);
            assert_eq!(with_handles(&tailer).len(), 1);
        }
        let offsets: Vec<u64> = sent
            .iter()
            .filter(|line| line.fingerprint == fingerprint)
            .map(|line| line.start)
            .collect();
        assert_eq!(offsets, (0..1000).map(|line| line * 10).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn a_held_file_without_a_handle_takes_one_from_a_more_recently_modified_file() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let (held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 1);
        let (older, newer) = older_and_newer(&folder, "one\n");
        assert_eq!(poll(&mut tailer, &mut read).await.len(), 2);
        assert_eq!(with_handles(&tailer), std::slice::from_ref(&newer));

        // Held after its lines were read, it takes the handle of `newer`, which isn't held.
        held_sender.send_modify(|held| {
            held.insert(fingerprint_at(&older));
        });
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        assert_eq!(with_handles(&tailer), std::slice::from_ref(&older));

        // Written to and archived while held, it drains through that handle once released.
        append(&older, "two\n");
        std::fs::create_dir_all(home.path().join("archived")).expect("creates");
        std::fs::rename(&older, home.path().join("archived/older.jsonl")).expect("renames");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        held_sender.send_modify(Held::clear);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("two", 4)]));
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
    }

    #[tokio::test]
    async fn a_held_file_takes_a_handle_in_the_poll_a_more_recently_written_file_is_read() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let (held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 1);
        let (older, newer) = older_and_newer(&folder, "one\n");
        assert_eq!(poll(&mut tailer, &mut read).await.len(), 2);

        // Held, then both written to, `newer` last: `newer` is read, and `older` takes its
        // handle.
        held_sender.send_modify(|held| {
            held.insert(fingerprint_at(&older));
        });
        for (second, file) in [(1_000_000_002, &older), (1_000_000_003, &newer)] {
            append(file, "two\n");
            set_modified(file, second);
        }
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("two", 4)]));
        assert_eq!(with_handles(&tailer), std::slice::from_ref(&older));

        // Archived while held, it drains through that handle once released.
        std::fs::create_dir_all(home.path().join("archived")).expect("creates");
        std::fs::rename(&older, home.path().join("archived/older.jsonl")).expect("renames");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        held_sender.send_modify(Held::clear);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("two", 4)]));
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
    }

    #[tokio::test]
    async fn a_file_held_while_its_last_line_is_sent_takes_a_handle_and_drains_once_released() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let (held_sender, _held) = watch::channel(Held::default());
        let (older, newer) = older_and_newer(&folder, "held\n");
        let (mut tailer, mut read) =
            tailer_holding(home.path(), &held_sender, b"held", older.clone());

        // Held while its only line is sent, `older` takes the handle `newer` took first.
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("one", 0), ("held", 0)])
        );
        assert_eq!(with_handles(&tailer), std::slice::from_ref(&older));

        // Written to and archived while held, it drains through that handle once released.
        append(&older, "two\n");
        std::fs::create_dir_all(home.path().join("archived")).expect("creates");
        std::fs::rename(&older, home.path().join("archived/older.jsonl")).expect("renames");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        held_sender.send_modify(Held::clear);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("two", 5)]));
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        assert_eq!(with_handles(&tailer), std::slice::from_ref(&newer));
    }

    #[tokio::test]
    async fn a_file_held_mid_read_goes_without_a_handle_when_every_handle_is_held() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let (held_sender, _held) = watch::channel(Held::default());
        let newer = folder.join("newer.jsonl");
        let older = folder.join("older.jsonl");
        let (mut tailer, mut read) =
            tailer_holding(home.path(), &held_sender, b"held", older.clone());
        append(&newer, "one\n");
        set_modified(&newer, 1_000_000_001);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("one", 0)]));
        held_sender.send_modify(|held| {
            held.insert(fingerprint_at(&newer));
        });

        // Its only handle held, the tailer reads `older` and holds it at its first line: with
        // no slot to take, `older` goes without a handle.
        append(&older, "held\nnext\n");
        set_modified(&older, 1_000_000_000);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("held", 0)]));
        assert_eq!(with_handles(&tailer), std::slice::from_ref(&newer));

        // Released, it goes on from its offset.
        held_sender.send_modify(Held::clear);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("next", 5)]));
        assert_eq!(with_handles(&tailer), std::slice::from_ref(&newer));
    }

    #[tokio::test]
    async fn a_file_held_mid_drain_and_released_within_the_poll_drains_on_the_next() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("held.jsonl");
        let (held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 64);
        append(&file, "one\n");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("one", 0)]));
        let fingerprint = fingerprint_at(&file);

        // Files drain in hash order, where an entry in the map's last bucket stays last until
        // the map grows, so the search below can open more files than the cap. The cap closes
        // the least recently modified handle, so the file, modified latest, keeps its own.
        set_modified(&file, 4_102_444_800); // 2100-01-01.

        // Other files, until one of them is drained after the file.
        let mut others = Vec::new();
        let last = loop {
            let other = folder.join(format!("other-{}.jsonl", others.len()));
            append(&other, "x\n");
            assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("x", 0)]));
            others.push(other);
            let last = tailer.files.keys().last().copied();
            if last != Some(fingerprint) {
                break last;
            }
        };

        // Written to and archived, held once its first new line arrives, then released once
        // the last other file's first line arrives, while the poll waits on the full queue.
        append(&file, &("x".repeat(9) + "\n").repeat(1000));
        std::fs::create_dir_all(home.path().join("archived")).expect("creates");
        std::fs::rename(&file, home.path().join("archived/held.jsonl")).expect("renames");
        for other in &others {
            append(other, &"y\n".repeat(100));
        }
        let mut sent = poll_lines(&mut tailer, &mut read, |line| {
            if line.fingerprint == fingerprint && line.start == 4 {
                held_sender.send_modify(|held| {
                    held.insert(fingerprint);
                });
            } else if Some(line.fingerprint) == last {
                held_sender.send_modify(Held::clear);
            }
        })
        .await;
        sent.extend(poll_lines(&mut tailer, &mut read, |_| {}).await);
        let offsets: Vec<u64> = sent
            .iter()
            .filter(|line| line.fingerprint == fingerprint)
            .map(|line| line.start)
            .collect();
        assert_eq!(
            offsets,
            (0..1000).map(|line| 4 + line * 10).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn a_held_file_released_mid_poll_drains_on_the_next() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("held.jsonl");
        let (held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 64);
        append(&file, "one\n");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("one", 0)]));
        let fingerprint = fingerprint_at(&file);
        held_sender.send_modify(|held| {
            held.insert(fingerprint);
        });

        // Other files, until one of them is drained after the held file.
        let mut others = Vec::new();
        let last = loop {
            let other = folder.join(format!("other-{}.jsonl", others.len()));
            append(&other, "x\n");
            assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("x", 0)]));
            others.push(other);
            let last = tailer.files.keys().last().copied();
            if last != Some(fingerprint) {
                break last;
            }
        };

        // Written to and archived while held, then released once the last other file's first
        // line arrives: the held file was passed over, and the poll still waits on the full
        // queue, within that file's 100 lines.
        append(&file, "two\n");
        std::fs::create_dir_all(home.path().join("archived")).expect("creates");
        std::fs::rename(&file, home.path().join("archived/held.jsonl")).expect("renames");
        for other in &others {
            append(other, &"y\n".repeat(100));
        }
        let mut sent = poll_lines(&mut tailer, &mut read, |line| {
            if Some(line.fingerprint) == last {
                held_sender.send_modify(Held::clear);
            }
        })
        .await;
        sent.extend(poll_lines(&mut tailer, &mut read, |_| {}).await);
        let bodies: Vec<&[u8]> = sent.iter().map(|line| line.body.as_slice()).collect();
        assert_eq!(bodies.iter().filter(|body| **body == b"two").count(), 1);
        assert_eq!(bodies.len(), 100 * others.len() + 1);
    }

    #[test]
    fn a_pattern_descends_into_matching_folders_only() {
        let root = tempfile::tempdir().expect("tempdir");
        for path in [
            "a/x.jsonl",
            "b/x.jsonl.zst",
            "b/y.txt",
            "c.jsonl/x.jsonl",
            "e.zst/y/x.jsonl",
            "z.txt",
        ] {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("creates");
            std::fs::write(&path, b"").expect("writes");
        }
        std::fs::create_dir_all(root.path().join("d.jsonl")).expect("creates");
        let Matched { files, unreadable } =
            list(root.path(), &surface("*/x.jsonl")).expect("lists");
        assert_eq!(unreadable, [] as [PathBuf; 0]);
        let mut names: Vec<_> = files
            .iter()
            .map(|path| path.strip_prefix(root.path()).expect("under the root"))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                Path::new("a/x.jsonl"),
                Path::new("b/x.jsonl.zst"),
                Path::new("c.jsonl/x.jsonl")
            ]
        );
        let nothing = Matched {
            files: Vec::new(),
            unreadable: Vec::new(),
        };
        assert_eq!(
            list(root.path(), &surface("*.jsonl")).expect("lists"),
            nothing
        );
        assert_eq!(
            list(&root.path().join("missing"), &surface("*")).expect("lists"),
            nothing
        );
    }

    #[tokio::test]
    async fn a_link_loop_and_a_pipe_cannot_block_the_next_transcript() {
        use rustix::fs::{CWD, Mode, mkfifoat};
        use std::os::unix::fs::symlink;

        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let cycle = folder.join("loop.jsonl");
        symlink(&cycle, &cycle).expect("links");
        let pipe = folder.join("pipe");
        mkfifoat(CWD, &pipe, Mode::RUSR).expect("makes a pipe");
        symlink(&pipe, folder.join("linked.jsonl")).expect("links");
        append(&folder.join("ok.jsonl"), "one\n");
        let (mut tailer, mut read) = tailer(home.path());
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("one", 0)]));
        assert_eq!(
            tailer.unread.list().get(&cycle).map(|u| u.reason),
            Some(UnreadPathReason::Unreadable)
        );
    }

    #[tokio::test]
    async fn a_link_is_followed_inside_the_root_and_named_when_it_leads_out() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().expect("tempdir");
        let root = home.path().join("transcripts");
        let elsewhere = home.path().join("elsewhere");
        for file in [root.join("a/real.jsonl"), root.join("moved/x/old.jsonl")] {
            std::fs::create_dir_all(file.parent().expect("a parent")).expect("creates");
            append(&file, "line\n");
        }
        std::fs::create_dir_all(&elsewhere).expect("creates");
        append(&elsewhere.join("out.jsonl"), "line\n");
        // A folder moved deeper, a file listed twice, a link out of the root and one to nothing.
        symlink(root.join("moved/x"), root.join("b")).expect("links");
        symlink(root.join("a/real.jsonl"), root.join("a/also.jsonl")).expect("links");
        symlink(&elsewhere, root.join("out")).expect("links");
        symlink(root.join("gone"), root.join("dangling")).expect("links");

        let (tailer, mut read) = tailer(home.path());
        let unread = UnreadPaths::default();
        let mut tailer = tailer.reporting_to(unread.clone());
        tailer.surface.pattern = "*/*.jsonl".into();
        let mut paths: Vec<_> = poll_lines(&mut tailer, &mut read, |_| {})
            .await
            .into_iter()
            .map(|line| line.path)
            .collect();
        paths.sort();
        assert_eq!(paths, [root.join("a/real.jsonl"), root.join("b/old.jsonl")]);
        let reasons: Vec<_> = unread
            .list()
            .into_iter()
            .map(|(path, unread)| (path, unread.reason))
            .collect();
        assert_eq!(reasons, [(root.join("out"), UnreadPathReason::LinkOutside)]);

        // The next listing finds the link gone, so nothing is left unread.
        std::fs::remove_file(root.join("out")).expect("removes");
        poll(&mut tailer, &mut read).await;
        assert!(unread.list().is_empty());
    }

    #[tokio::test]
    async fn a_last_line_without_a_newline_is_sent_once_it_is_whole() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl");
        let (mut tailer, mut read) = tailer(home.path());
        append(&file, r#"{"n":1,"text":"}"#);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        append(&file, r#""}"#);
        let whole = r#"{"n":1,"text":"}"}"#;
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[(whole, 0)]));

        // Its newline comes with the next line, or never comes: neither repeats or loses a line.
        append(&file, "\n{\"n\":2}");
        let next = whole.len() as u64 + 1;
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[(r#"{"n":2}"#, next)])
        );
        append(&file, "{\"n\":3}\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[(r#"{"n":3}"#, next + 7)])
        );
    }

    #[tokio::test]
    async fn joined_objects_count_before_the_final_newline_and_a_cut_one_waits() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl");
        let (mut tailer, mut read) = tailer(home.path());
        append(&file, r#"{"n":1} {"n":2}{"n":"#);
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[(r#"{"n":1}"#, 0), (r#" {"n":2}"#, 7)])
        );
        append(&file, "3}{}");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[(r#"{"n":3}"#, 15), ("{}", 22)])
        );
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_opened_is_named_until_it_can_be_read() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl");
        append(&file, "one\n");
        let (mut tailer, mut read) = tailer(home.path());
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).expect("locks");
        let blocked = std::fs::File::open(&file).is_err();
        let mut lines = poll(&mut tailer, &mut read).await;
        let unread = tailer.unread.list();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("unlocks");
        if blocked {
            assert_eq!(
                unread.get(&file).map(|u| u.reason),
                Some(UnreadPathReason::Unreadable)
            );
        }
        lines.extend(poll(&mut tailer, &mut read).await);
        assert!(tailer.unread.list().is_empty());
        assert_eq!(lines, lines_of(&[("one", 0)]));
    }

    #[tokio::test]
    async fn lines_joined_by_a_lost_newline_are_read_apart_as_a_tailer_that_saw_the_first() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let first = r#"{"text":"a}{b"}"#;
        let second = r#"{"n":2}"#;
        let cut = r#"{"n":3,"te"#;
        append(
            &folder.join("s-1.jsonl"),
            &format!("{first}{second}{cut}\n{second}\n"),
        );
        let (mut tailer, mut read) = tailer(home.path());
        let lines = poll_lines(&mut tailer, &mut read, |_| {}).await;
        let third = (first.len() + second.len()) as u64;
        let fourth = third + cut.len() as u64 + 1;
        assert_eq!(
            lines
                .iter()
                .map(|line| (
                    str::from_utf8(&line.body).expect("text"),
                    line.number,
                    line.start
                ))
                .collect::<Vec<_>>(),
            [
                (first, 1, 0),
                (second, 1, first.len() as u64),
                (cut, 1, third),
                (second, 2, fourth),
            ]
        );
    }

    #[tokio::test]
    async fn a_line_keeps_its_number_after_blank_lines_and_a_restart() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl");
        append(&file, "one\n\ntwo\n");
        let numbers = |lines: &[Line]| lines.iter().map(|line| line.number).collect::<Vec<_>>();
        let (mut first, mut read) = tailer(home.path());
        let lines = poll_lines(&mut first, &mut read, |_| {}).await;
        assert_eq!(numbers(&lines), [1, 3]);

        // A cursor keeps the offset alone.
        let mut cursors = SavedCursors::default();
        for line in lines {
            cursors.insert(line.into_cursor());
        }
        append(&file, "three\n");
        let (_held_sender, held) = watch::channel(Held::default());
        let (mut second, mut read) = tailer_with(home.path(), &cursors, &held, 64);
        let lines = poll_lines(&mut second, &mut read, |_| {}).await;
        assert_eq!(numbers(&lines), [4]);
    }

    #[test]
    fn an_unreadable_root_fails_the_listing() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(root.path().join("a")).expect("creates");
        let mode = |bits| std::fs::Permissions::from_mode(bits);
        std::fs::set_permissions(root.path(), mode(0o000)).expect("locks");
        // Root reads the folder anyway, so run as root this checks nothing.
        let locked_out = std::fs::read_dir(root.path()).is_err();
        let listing = list(root.path(), &surface("*/x.jsonl"));
        std::fs::set_permissions(root.path(), mode(0o755)).expect("unlocks");
        if locked_out {
            assert!(listing.is_err(), "{listing:?}");
        }
    }

    #[tokio::test]
    async fn a_folder_unreadable_for_one_poll_forgets_no_file() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl");
        let (mut tailer, mut read) = tailer(home.path());
        append(&file, "one\n");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("one", 0)]));

        // A listing that fails. Root reads the folder anyway, so run as root this checks less.
        let mode = |bits| std::fs::Permissions::from_mode(bits);
        std::fs::set_permissions(&folder, mode(0o000)).expect("locks");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        std::fs::set_permissions(&folder, mode(0o755)).expect("unlocks");

        // The file goes on from its offset, not from 0.
        append(&file, "two\n");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("two", 4)]));

        // A folder listed but not searchable, so the file is found and can't be read. Root
        // reads it anyway, so run as root the listing isn't checked.
        std::fs::set_permissions(&folder, mode(0o600)).expect("locks");
        let unreadable = tailer.listing().await.expect("lists").unreadable;
        let locked_out = std::fs::metadata(&file).is_err();
        let lines = poll(&mut tailer, &mut read).await;
        std::fs::set_permissions(&folder, mode(0o755)).expect("unlocks");
        if locked_out {
            assert_eq!(unreadable, std::slice::from_ref(&file));
        }
        assert_eq!(lines, lines_of(&[]));
        append(&file, "three\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("three", 8)])
        );
    }

    #[tokio::test]
    async fn an_unreadable_folder_stops_only_its_own_files() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().expect("tempdir");
        let root = home.path().join("transcripts");
        let (locked, open) = (root.join("a/x.jsonl"), root.join("b/x.jsonl"));
        for file in [&locked, &open] {
            std::fs::create_dir_all(file.parent().expect("a parent")).expect("creates");
            append(file, "one\n");
        }
        let (mut tailer, mut read) = tailer(home.path());
        tailer.surface.pattern = "*/x.jsonl".into();
        assert_eq!(poll(&mut tailer, &mut read).await.len(), 2);

        // Its folder locked, the tracked file still drains through its handle while the other
        // folder is listed as before. Root reads the folder anyway, so run as root the listing
        // isn't checked.
        let mode = |bits| std::fs::Permissions::from_mode(bits);
        let folder = locked.parent().expect("a parent");
        append(&locked, "two\n");
        std::fs::set_permissions(folder, mode(0o000)).expect("locks");
        append(&open, "two\n");
        std::fs::create_dir_all(root.join("c")).expect("creates");
        append(&root.join("c/x.jsonl"), "new\n");
        let mut lines = poll(&mut tailer, &mut read).await;
        let mut listing = list(&root, &surface("*/x.jsonl")).expect("lists");
        listing.files.sort();
        let locked_out = std::fs::read_dir(folder).is_err();
        std::fs::set_permissions(folder, mode(0o755)).expect("unlocks");
        lines.sort();
        assert_eq!(lines, lines_of(&[("new", 0), ("two", 4), ("two", 4)]));
        if locked_out {
            assert_eq!(
                listing,
                Matched {
                    files: vec![root.join("b/x.jsonl"), root.join("c/x.jsonl")],
                    unreadable: vec![root.join("a")],
                }
            );
        }

        // Unlocked, the file goes on from its offset, not from 0.
        append(&locked, "three\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("three", 8)])
        );
    }

    #[tokio::test]
    async fn a_partial_line_waits_for_its_newline() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl");
        let (mut tailer, mut read) = tailer(home.path());

        append(&file, "one\ntw");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("one", 0)]));
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        append(&file, "o\n\nthree\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("two", 4), ("three", 9)])
        );
        // Files outside the pattern are not read.
        append(&folder.join("notes.txt"), "ignored\n");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
    }

    #[tokio::test]
    async fn a_truncated_file_is_read_again_from_the_start() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl");
        let (mut tailer, mut read) = tailer(home.path());

        append(&file, "version 1.0.0\nfirst line\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("version 1.0.0", 0), ("first line", 14)])
        );
        std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&file)
            .expect("truncates");
        append(&file, "new\n");
        // Its context starts over too: the new content named no version.
        let lines = poll_lines(&mut tailer, &mut read, |_| {}).await;
        let lines: Vec<_> = lines
            .iter()
            .map(|line| {
                let version = line.context.harness_version().map(HarnessVersion::as_str);
                (line.body.as_slice(), line.start, version)
            })
            .collect();
        assert_eq!(lines, [(b"new".as_slice(), 0, None)]);
    }

    #[tokio::test]
    async fn a_rotated_file_is_drained_before_its_successor() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl");
        let (mut tailer, mut read) = tailer(home.path());

        append(&file, "old 1\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("old 1", 0)])
        );
        // Lines written just before the rename, then a new file at the same path.
        append(&file, "old 2\n");
        std::fs::rename(&file, folder.join("s-1.jsonl.1")).expect("renames");
        append(&file, "new 1\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("old 2", 6), ("new 1", 0)])
        );
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
    }

    /// The paths of the tracked files that hold an open handle, sorted.
    fn with_handles(tailer: &Tailer) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = tailer
            .files
            .values()
            .filter(|tracked| tracked.file.is_some())
            .map(|tracked| tracked.path.clone())
            .collect();
        paths.sort();
        paths
    }

    /// Twenty dated files holding one line each, the later the name the more recently
    /// modified, as Codex names its rollouts.
    fn dated_files(folder: &Path) -> Vec<PathBuf> {
        let files: Vec<PathBuf> = (0..20)
            .map(|day| folder.join(format!("rollout-2026-10-{day:02}.jsonl")))
            .collect();
        for (second, file) in (1_000_000_000..).zip(&files) {
            append(file, "one\n");
            set_modified(file, second);
        }
        files
    }

    /// Sets the modification time of `file` to `second` seconds after the epoch.
    fn set_modified(file: &Path, second: u64) {
        std::fs::File::options()
            .write(true)
            .open(file)
            .expect("opens")
            .set_modified(UNIX_EPOCH + Duration::from_secs(second))
            .expect("sets its modification time");
    }

    /// `older.jsonl` holding `older_text` and `newer.jsonl` holding `one`, in `folder` and
    /// modified in that order.
    fn older_and_newer(folder: &Path, older_text: &str) -> (PathBuf, PathBuf) {
        let older = folder.join("older.jsonl");
        let newer = folder.join("newer.jsonl");
        append(&older, older_text);
        append(&newer, "one\n");
        set_modified(&older, 1_000_000_000);
        set_modified(&newer, 1_000_000_001);
        (older, newer)
    }

    /// Writes a last line to `file`, then moves it out of the pattern, as Codex archives a
    /// rollout.
    fn archive(home: &Path, file: &Path) {
        append(file, "last\n");
        std::fs::create_dir_all(home.join("archived")).expect("creates");
        std::fs::rename(file, home.join("archived/x.jsonl")).expect("renames");
    }

    #[tokio::test]
    async fn the_most_recently_modified_files_hold_the_handles_up_to_the_cap() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let files = dated_files(&folder);
        let (_held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 5);

        // A first start reads every file and keeps the newest open, idle or not.
        assert_eq!(poll(&mut tailer, &mut read).await.len(), 20);
        assert_eq!(with_handles(&tailer), files[15..]);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        assert_eq!(with_handles(&tailer), files[15..]);

        // A file written later takes the handle of the least recently modified one.
        append(&files[3], "two\n");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("two", 4)]));
        assert_eq!(with_handles(&tailer), [&files[3..4], &files[16..]].concat());
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        assert_eq!(with_handles(&tailer), [&files[3..4], &files[16..]].concat());

        // The newest file, written and archived within one poll, still drains.
        archive(home.path(), &files[19]);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("last", 4)]));
    }

    #[tokio::test]
    async fn a_restart_over_more_files_than_the_cap_opens_the_newest() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let files = dated_files(&folder);
        let cursors = files
            .iter()
            .map(|path| FileCursor {
                path: path.clone(),
                fingerprint: fingerprint_at(path),
                offset: 4,
                context: FileContext::default(),
                reading: None,
                left: None,
            })
            .collect();
        let (_held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &cursors, &held, 5);

        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        assert_eq!(with_handles(&tailer), files[15..]);
        archive(home.path(), &files[19]);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("last", 4)]));
    }

    #[tokio::test]
    async fn an_idle_file_renamed_away_right_after_a_write_is_drained() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl");
        let (mut tailer, mut read) = tailer(home.path());

        append(&file, "old 1\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("old 1", 0)])
        );
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        // A last line, then the file moves out of the pattern (as Codex archives a rollout).
        append(&file, "old 2\n");
        std::fs::create_dir_all(home.path().join("archived")).expect("creates");
        std::fs::rename(&file, home.path().join("archived/s-1.jsonl")).expect("renames");
        append(&file, "new 1\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("old 2", 6), ("new 1", 0)])
        );
    }

    #[test]
    fn the_open_file_budget_is_half_the_soft_limit_from_1_to_512() {
        let cases = [
            (Some(0), 1),
            (Some(1), 1),
            (Some(2), 1),
            (Some(255), 127),
            (Some(1000), 500),
            (Some(1024), 512),
            (Some(4096), 512),
            (Some(u64::MAX), 512),
            (None, 512),
        ];
        for (soft, budget) in cases {
            assert_eq!(budget_for(soft), budget, "soft limit {soft:?}");
        }
    }

    #[test]
    fn a_soft_limit_of_256_is_raised_to_a_budget_of_512_where_the_hard_limit_allows_1024() {
        for hard in [Some(1024), Some(10_240), None] {
            assert_eq!(raised(Some(256), hard), Some(1024), "hard limit {hard:?}");
            assert_eq!(
                budget_for(raised(Some(256), hard)),
                512,
                "hard limit {hard:?}"
            );
        }
        let cases = [
            (Some(256), Some(300), Some(300)),
            (Some(256), Some(256), None),
            (Some(1024), Some(4096), None),
            (Some(4096), Some(8192), None),
            (None, None, None),
        ];
        for (soft, hard, raise) in cases {
            assert_eq!(raised(soft, hard), raise, "soft {soft:?}, hard {hard:?}");
        }
    }

    #[test]
    fn raising_the_open_file_limit_raises_the_soft_limit_and_keeps_the_hard_limit() {
        use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
        // Safe only because cargo-nextest, which `just test` uses, runs each test in its own
        // process: no other test shares the limit this one lowers.
        let before = getrlimit(Resource::Nofile);
        let low = Rlimit {
            current: Some(256),
            maximum: before.maximum,
        };
        setrlimit(Resource::Nofile, low).expect("lowers the soft limit");
        let soft = raise_open_file_limit();
        let after = getrlimit(Resource::Nofile);
        setrlimit(Resource::Nofile, before).expect("restores the limits");

        let raised = before.maximum.map_or(1024, |hard| hard.min(1024));
        assert_eq!(soft, Some(raised));
        assert_eq!(after.current, Some(raised));
        assert_eq!(after.maximum, before.maximum);
        assert_eq!(budget_for(soft), budget_for(Some(raised)));
    }

    #[tokio::test]
    async fn a_file_renamed_within_the_pattern_keeps_its_offset() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl");
        let (mut tailer, mut read) = tailer(home.path());

        // Renamed right after a write, with a new file at its old name.
        append(&file, "old 1\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("old 1", 0)])
        );
        append(&file, "old 2\n");
        std::fs::rename(&file, folder.join("s-1.1.jsonl")).expect("renames");
        append(&file, "new 1\n");
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("old 2", 6), ("new 1", 0)])
        );

        // Renamed again once idle, then written to: it goes on under its new name.
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
        let renamed = folder.join("s-1.2.jsonl");
        std::fs::rename(folder.join("s-1.1.jsonl"), &renamed).expect("renames");
        append(&renamed, "old 3\n");
        assert!(tailer.poll().await.is_ok());
        let line = read.try_recv().expect("one line");
        assert_eq!((line.path.as_path(), line.start), (renamed.as_path(), 12));
        assert!(read.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_file_held_mid_read_stops_at_once() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl");
        let text = "x".repeat(9) + "\n";
        append(&file, &text.repeat(1000));
        let (held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &SavedCursors::default(), &held, 64);

        // Hold the file once its first line arrives, while the tailer waits on a full queue.
        let fingerprint = fingerprint_at(&file);
        let sent = poll_lines(&mut tailer, &mut read, |line| {
            if line.start == 0 {
                held_sender.send_modify(|held| {
                    held.insert(fingerprint);
                });
            }
        })
        .await;
        // At most the queue's 64 lines and the one being sent when the hold came.
        assert!(sent.len() <= 66, "{} lines sent after the hold", sent.len());

        // Released, it resumes right after the last line sent.
        held_sender.send_modify(Held::clear);
        let rest = poll_lines(&mut tailer, &mut read, |_| {}).await;
        assert_eq!(
            rest.first().map(|line| line.start),
            sent.last().map(|line| line.end)
        );
        assert_eq!(sent.len() + rest.len(), 1000);
    }

    #[tokio::test]
    async fn a_compressed_file_is_read_once_and_kept_closed() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        // Two frames, as concatenated compressed streams are, and a file that doesn't decode.
        let file = folder.join("s-1.jsonl.zst");
        std::fs::write(&file, [compress("one\n"), compress("two\n")].concat()).expect("writes");
        let undecodable = folder.join("s-2.jsonl.zst");
        std::fs::write(&undecodable, b"not zstd\n").expect("writes");
        let (mut tailer, mut read) = tailer(home.path());
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("one", 0), ("two", 4)])
        );
        assert_eq!(with_handles(&tailer), [] as [PathBuf; 0]);

        // Neither is decoded again, even rewritten in place with more lines.
        std::fs::write(&file, compress("one\ntwo\nthree\n")).expect("writes");
        std::fs::write(&undecodable, compress("one\n")).expect("writes");
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
    }

    #[tokio::test]
    async fn a_compressed_file_caught_while_it_is_written_is_read_on_once_complete() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl.zst");
        let lines: Vec<String> = (0..100_000).map(|line| line.to_string()).collect();
        let text = lines.join("\n") + "\n";
        let compressed = compress(&text);
        std::fs::write(&file, &compressed[..compressed.len() / 2]).expect("writes");
        let (mut tailer, mut read) = tailer(home.path());
        let first = poll(&mut tailer, &mut read).await;
        assert!(first.len() < 100_000, "{} lines", first.len());

        // Written whole in place, as `cp` or the `zstd` tool write, it goes on from there.
        std::fs::write(&file, &compressed).expect("writes");
        let rest = poll(&mut tailer, &mut read).await;
        assert_eq!(first.len() + rest.len(), 100_000);
        assert_eq!(
            rest.last(),
            Some(&("99999".to_owned(), text.len() as u64 - 6))
        );
    }

    #[test]
    fn only_data_that_does_not_decode_gives_a_compressed_file_up() {
        assert!(is_undecodable(&io::Error::other(
            "unknown frame descriptor"
        )));
        assert!(is_undecodable(&io::Error::from(io::ErrorKind::InvalidData)));
        assert!(!is_undecodable(&io::Error::from(
            io::ErrorKind::UnexpectedEof
        )));
        assert!(!is_undecodable(&io::Error::from_raw_os_error(5)));
    }

    #[tokio::test]
    async fn a_compressed_file_whose_cursor_equals_its_size_is_read_without_a_handle_free() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let compressed = folder.join("a.jsonl.zst");
        let text = "x".repeat(99) + "\n";
        std::fs::write(&compressed, compress(&text.repeat(50))).expect("writes");
        let size = std::fs::metadata(&compressed).expect("exists").len();
        // A more recently modified plain file takes the one handle.
        let plain = folder.join("b.jsonl");
        append(&plain, "one\n");
        set_modified(&compressed, 1);
        set_modified(&plain, 2);
        let cursors = std::iter::once(FileCursor {
            path: compressed.clone(),
            fingerprint: fingerprint_at(&compressed),
            offset: size,
            context: FileContext::default(),
            reading: None,
            left: None,
        })
        .collect();
        let (_held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &cursors, &held, 1);

        // Its cursor counts decompressed bytes, so its size says nothing about where it ends.
        let lines = poll(&mut tailer, &mut read).await;
        assert!(lines.contains(&("one".to_owned(), 0)), "{lines:?}");
        assert!(
            lines.contains(&(text[..99].to_owned(), 4900)),
            "the compressed file's last line, after its {size}-byte cursor: {lines:?}"
        );
    }

    #[tokio::test]
    async fn a_compressed_file_resumes_from_its_cursor_in_decompressed_bytes() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let (resumed, longer) = (folder.join("a.jsonl.zst"), folder.join("b.jsonl.zst"));
        // Past the compressed file's length, but within its decompressed lines.
        let text = "x".repeat(99) + "\n";
        std::fs::write(&resumed, compress(&text.repeat(3))).expect("writes");
        std::fs::write(&longer, compress("one\n")).expect("writes");
        let cursor = |path: &Path, offset| {
            let mut context = FileContext::default();
            context.set(MODE.parse().expect("a valid key"), "fast".to_owned());
            FileCursor {
                path: path.to_owned(),
                fingerprint: fingerprint_at(path),
                offset,
                context,
                reading: None,
                left: None,
            }
        };
        let cursors = [cursor(&resumed, 200), cursor(&longer, 100)]
            .into_iter()
            .collect();
        let (_held_sender, held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_with(home.path(), &cursors, &held, 64);
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[(&text[..99], 200)])
        );

        // One that decodes shorter than its cursor isn't the file the cursor was saved for, so
        // its cursor's context goes too.
        let lines = poll_lines(&mut tailer, &mut read, |_| {}).await;
        let mode = MODE.parse().expect("a valid key");
        let read: Vec<(&[u8], u64, Option<&str>)> = lines
            .iter()
            .map(|line| (line.body.as_slice(), line.start, line.context.get(&mode)))
            .collect();
        assert_eq!(read, [(&b"one"[..], 0, None)]);
    }

    #[tokio::test]
    async fn a_compressed_file_held_mid_read_resumes_after_its_last_line_sent() {
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        let file = folder.join("s-1.jsonl.zst");
        std::fs::write(&file, compress("one\ntwo\nthree\n")).expect("writes");
        let (held_sender, _held) = watch::channel(Held::default());
        let (mut tailer, mut read) = tailer_holding(home.path(), &held_sender, b"two", file);
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("one", 0), ("two", 4)])
        );

        // Released, it decodes again, goes on from the line after and gives up its handle.
        held_sender.send_modify(Held::clear);
        assert_eq!(
            poll(&mut tailer, &mut read).await,
            lines_of(&[("three", 8)])
        );
        assert_eq!(with_handles(&tailer), [] as [PathBuf; 0]);
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[]));
    }

    #[tokio::test]
    async fn a_path_that_is_not_utf8_is_skipped() {
        use std::os::unix::ffi::OsStrExt;
        let home = tempfile::tempdir().expect("tempdir");
        let folder = home.path().join("transcripts");
        std::fs::create_dir_all(&folder).expect("creates");
        append(
            &folder.join(std::ffi::OsStr::from_bytes(b"\xff.jsonl")),
            "x\n",
        );
        append(&folder.join("s-1.jsonl"), "y\n");
        let (mut tailer, mut read) = tailer(home.path());
        assert_eq!(poll(&mut tailer, &mut read).await, lines_of(&[("y", 0)]));
    }
}
