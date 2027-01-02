//! Finding that a file was written anew, so that its lines can be told from the ones read before.
//!
//! A file's first reading needs no name: its host and file id name its lines. A file written again
//! in place, or replaced by another under its name, begins a [`FileReading`] with an id of its own
//! and the list of every earlier reading. Nothing of those is hidden before the delivery says that
//! all of the new one arrived.
//!
//! In doubt a file replaces nothing. One that was moved still exists in a folder the harness's
//! tailers read, and one that was deleted keeps its history: once its name was seen without a file,
//! what comes there is another file. One that comes back after another took its place is read
//! again. A compressed file never changes, so none begins a reading.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};
use scry_pipeline::{
    FileContext, FileCursor, FileFingerprint, FileReading, Left, LineFile, ReadingId,
    ReplacedReading, is_compressed,
};
use tokio::fs::File;
use tokio::io::AsyncReadExt as _;
use tokio::sync::OnceCell;
use uuid::Uuid;

use super::{HistoryFile, HistoryFiles, Tailer, Tracked, unix_nanos_now};
use crate::state::{FileId, SavedCursors};

/// The most earlier readings a new one lists, the latest: each older one was listed by the
/// readings between.
const REPLACED_MAX: usize = 100;

/// Files that no longer have their names.
pub(crate) type LeftFiles = Vec<(PathBuf, FileFingerprint)>;

/// The last [`REPLACED_MAX`] of `replaces`.
pub(crate) fn latest(mut replaces: Vec<ReplacedReading>) -> Arc<[ReplacedReading]> {
    replaces.drain(..replaces.len().saturating_sub(REPLACED_MAX));
    replaces.into()
}

/// The reading that begins now and replaces `replaces`.
pub(super) fn begin(replaces: Vec<ReplacedReading>) -> FileReading {
    #[expect(
        clippy::disallowed_methods,
        reason = "a reading's id is random by design, so state put back from a copy can't repeat one"
    )]
    let id = ReadingId::from_uuid(Uuid::new_v4());
    FileReading {
        id,
        began_unix_nanos: unix_nanos_now(),
        replaces: latest(replaces),
        is_closed: false,
    }
}

/// What names the lines of `file` at `path` beside their reading.
fn line_file(path: &Path, file: FileFingerprint) -> LineFile {
    FileId::of(file).map_or_else(
        || LineFile::Path(path.to_owned()),
        |id| LineFile::FileId(id.to_string().into()),
    )
}

/// The file whose lines are named by `file`, unless only its path names it.
pub(crate) fn named(file: &LineFile) -> Option<FileId> {
    match file {
        LineFile::FileId(id) => id.parse().ok(),
        LineFile::Path(_) => None,
    }
}

/// The readings of a file so far: those `reading` replaced and, unless nothing of it was read,
/// itself up to `end`.
pub(crate) fn readings(
    path: &Path,
    file: FileFingerprint,
    reading: Option<&FileReading>,
    end: u64,
) -> Vec<ReplacedReading> {
    let earlier = reading.map_or_default(|reading| reading.replaces.to_vec());
    let last = (end > 0).then(|| ReplacedReading {
        file: line_file(path, file),
        reading: reading.map(|reading| reading.id),
        end,
    });
    earlier.into_iter().chain(last).collect()
}

/// How far what was read of a cursor's file may reach: past the cursor only in a reading that
/// wasn't closed, whose id names nothing else.
fn end_of(cursor: &FileCursor) -> u64 {
    match &cursor.reading {
        Some(reading) if !reading.is_closed => u64::MAX,
        _ => cursor.offset,
    }
}

/// Where the file `fingerprint` at `path`, `len` bytes long, starts ([`Tailer::start_of`]).
pub(super) fn start_of(
    cursors: &SavedCursors,
    path: &Path,
    fingerprint: FileFingerprint,
    len: u64,
) -> (u64, FileContext, Option<FileReading>) {
    let Some(cursor) = cursors.get(path, fingerprint) else {
        // Without birth times a name is all that tells two files' lines apart.
        let reading = (cursors.has_other_at(path, fingerprint)).then(|| begin(Vec::new()));
        return (0, FileContext::default(), reading);
    };
    // A compressed file's cursor counts decompressed bytes, which its read checks.
    let is_whole = cursor.offset <= len || is_compressed(path);
    let is_open = (cursor.reading.as_ref()).is_some_and(|reading| !reading.is_closed);
    // One that another file had replaced is back, and its records may be marked.
    let is_back = cursor.left == Some(Left::Replaced);
    if is_whole && !is_open && !is_back {
        return (
            cursor.offset,
            cursor.context.clone(),
            cursor.reading.clone(),
        );
    }
    // Without a birth time, a deleted file's inode under its old name is another file.
    let replaces = if cursor.left.is_some() && fingerprint.birth_unix_nanos.is_none() {
        Vec::new()
    } else {
        readings(path, fingerprint, cursor.reading.as_ref(), end_of(cursor))
    };
    (0, FileContext::default(), Some(begin(replaces)))
}

/// Whether a saved cursor still stands after a whole line, of which `before` holds the end and
/// `file` the bytes that follow. Where it doesn't, the file was written anew since.
pub(super) async fn is_after_line(before: &[u8], file: &mut File) -> std::io::Result<bool> {
    if before.last().is_none_or(|&byte| byte == b'\n') {
        return Ok(true);
    }
    // The last line of a file may lack its newline once it is a whole object.
    let mut next = [0];
    let read = file.read(&mut next).await?;
    Ok(before.trim_ascii_end().ends_with(b"}")
        && (read == 0 || next[0] == b'{' || next[0].is_ascii_whitespace()))
}

/// `file` without the device number where its birth time names it, as its cursor is found
/// ([`FileId`]).
pub(crate) fn identity(file: FileFingerprint) -> FileFingerprint {
    FileFingerprint {
        device: file.birth_unix_nanos.map_or(file.device, |_| 0),
        ..file
    }
}

/// A file that lost its name since the last listing.
struct Former {
    path: PathBuf,
    file: FileFingerprint,
    readings: Vec<ReplacedReading>,
    /// Whether its name was seen without a file.
    was_missing: bool,
}

impl Tracked {
    /// Starts the file over as a new reading of `file`, which replaces what was read of it and
    /// `others`, whose last is of the file that had its name.
    pub(super) fn begin_reading(&mut self, file: FileFingerprint, others: Vec<ReplacedReading>) {
        let mut replaces = readings(&self.path, file, self.reading.as_ref(), self.offset);
        replaces.retain(|reading| !others.contains(reading));
        replaces.extend(others);
        self.reset();
        self.reading = Some(begin(replaces));
    }
}

impl Tailer {
    /// Starts each of `files` over that took the name of a file that is gone, and returns what each
    /// other listed file replaces: the readings of the file that had its name until now. `renamed`
    /// are the old names of those of `files` that took another since the last listing. Tells the
    /// delivery which files only lost theirs.
    pub(super) async fn replaced(
        &self,
        files: &mut FxHashMap<FileFingerprint, Tracked>,
        renamed: &FxHashMap<FileFingerprint, PathBuf>,
        listing: &HistoryFiles,
    ) -> FxHashMap<FileFingerprint, Vec<ReplacedReading>> {
        let mut replaced = FxHashMap::default();
        let formers = self.formers(files, listing);
        let mut left = self.old_names(renamed, listing);
        if formers.is_empty() && left.is_empty() {
            return replaced;
        }
        let holders: FxHashMap<&Path, &HistoryFile> = (listing.listed.iter())
            .map(|listed| (listed.path.as_path(), listed))
            .collect();
        let mut claims: FxHashMap<PathBuf, usize> = FxHashMap::default();
        for former in &formers {
            *claims.entry(former.path.clone()).or_default() += 1;
        }
        let elsewhere = OnceCell::new();
        for former in formers {
            let holder = holders.get(former.path.as_path()).filter(|holder| {
                let is_new = match files.get(&holder.fingerprint) {
                    Some(_) => renamed.contains_key(&holder.fingerprint),
                    None => (self.cursors.borrow().get(&holder.path, holder.fingerprint))
                        .is_none_or(|cursor| cursor.path != holder.path || cursor.left.is_some()),
                };
                // The file it replaced is back, which no cursor may say yet.
                let own = line_file(&holder.path, holder.fingerprint);
                let is_back = former.readings.iter().any(|old| old.file == own);
                (is_new || is_back)
                    && !former.was_missing
                    && claims[&former.path] == 1
                    && !is_compressed(&former.path)
            });
            if let Some(holder) = holder
                && let Some(elsewhere) = elsewhere.get_or_init(|| self.elsewhere(listing)).await
                && !elsewhere.contains(&identity(former.file))
            {
                replaced.insert(holder.fingerprint, former.readings);
            } else {
                left.push((former.path, former.file));
            }
        }
        // Nor do the files have it that one of them replaced, which only its first line would say.
        let replaced_before: LeftFiles = (left.iter())
            .filter_map(|(name, file)| Some((name, files.get(file)?.reading.as_ref()?)))
            .flat_map(|(name, reading)| {
                let files = reading.replaces.iter().filter_map(|old| named(&old.file));
                files.map(|file| (name.clone(), file.fingerprint()))
            })
            .collect();
        left.extend(replaced_before);
        if !left.is_empty() {
            // It fails only once the delivery stopped.
            let _ = self.left.send(left).await;
        }
        replaced.retain(|file, readings| match files.get_mut(file) {
            Some(tracked) => {
                tracked.begin_reading(*file, std::mem::take(readings));
                false
            }
            None => true,
        });
        replaced
    }

    /// The names that listed files had before: `renamed`, and at the first listing those a saved
    /// cursor knows.
    fn old_names(
        &self,
        renamed: &FxHashMap<FileFingerprint, PathBuf>,
        listing: &HistoryFiles,
    ) -> LeftFiles {
        let mut names: LeftFiles = renamed
            .iter()
            .map(|(&file, name)| (name.clone(), file))
            .collect();
        if !self.has_listed {
            let cursors = self.cursors.borrow();
            names.extend(listing.listed.iter().filter_map(|listed| {
                let cursor = cursors.get(&listed.path, listed.fingerprint)?;
                (cursor.path != listed.path).then(|| (cursor.path.clone(), listed.fingerprint))
            }));
        }
        names
    }

    /// The files that lost their names: those read before, and at the first listing those a saved
    /// cursor knows. Not one under a path that couldn't be read.
    fn formers(
        &self,
        files: &FxHashMap<FileFingerprint, Tracked>,
        listing: &HistoryFiles,
    ) -> Vec<Former> {
        let is_unread = |path: &Path| {
            let mut unreadable = listing.unreadable.iter();
            unreadable.any(|unread| path.starts_with(unread))
        };
        let mut formers: Vec<Former> = files
            .iter()
            .filter(|(file, tracked)| !listing.present.contains(file) && !is_unread(&tracked.path))
            .map(|(&file, tracked)| Former {
                path: tracked.path.clone(),
                file,
                readings: readings(
                    &tracked.path,
                    file,
                    tracked.reading.as_ref(),
                    tracked.offset,
                ),
                was_missing: tracked.was_missing,
            })
            .collect();
        if self.has_listed {
            return formers;
        }
        let present: FxHashSet<_> = listing.present.iter().copied().map(identity).collect();
        let cursors = self.cursors.borrow();
        formers.extend(
            cursors
                .iter()
                .filter(|cursor| {
                    cursor.left.is_none()
                        && !present.contains(&identity(cursor.fingerprint))
                        && cursor
                            .path
                            .strip_prefix(&self.root)
                            .is_ok_and(|path| self.surface.matches(path))
                        && !is_unread(&cursor.path)
                })
                .map(|cursor| Former {
                    path: cursor.path.clone(),
                    file: cursor.fingerprint,
                    readings: readings(
                        &cursor.path,
                        cursor.fingerprint,
                        cursor.reading.as_ref(),
                        end_of(cursor),
                    ),
                    was_missing: false,
                }),
        );
        formers
    }

    /// The files in the harness's other folders, where one that left this listing may be; `None`
    /// when some folder can't be read.
    async fn elsewhere(&self, listing: &HistoryFiles) -> Option<FxHashSet<FileFingerprint>> {
        if !listing.unreadable.is_empty() {
            return None;
        }
        let siblings = Arc::clone(&self.siblings);
        let read = move || {
            let mut present = FxHashSet::default();
            for (surface, root) in siblings.iter() {
                let files = HistoryFiles::read(root, surface).ok()?;
                if !files.unreadable.is_empty() {
                    return None;
                }
                present.extend(files.present.into_iter().map(identity));
            }
            Some(present)
        };
        tokio::task::spawn_blocking(read)
            .await
            .expect("a listing doesn't panic")
    }
}
