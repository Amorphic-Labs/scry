//! Compares what scry counted of this machine's session files with a count of its own. `just
//! verify-totals` runs it as `verify-totals <when the rows were read> <Claude Code's folder> <Codex's
//! folder>`, the time in seconds since the Unix epoch, with the rows of `scry-calls.sql` on standard
//! input. It prints both totals for each harness and, for each session they part on, the file and
//! line of the first call that differs, and fails when there is one.

use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use chrono::{DateTime, TimeDelta};
use scry_known_totals::{Comparison, CountedFiles, Harness, HistoryFile, StoredCall};

/// How many sessions are printed whole before the rest are only counted.
const PRINTED_MAX: usize = 20;

/// How long before the rows were read a call must have been made to be compared. scry adds up a
/// running session's calls within four minutes by default.
const STORING_MAX: TimeDelta = TimeDelta::minutes(10);

#[expect(clippy::print_stdout, reason = "the command's output")]
fn main() -> Result<ExitCode, Box<dyn Error>> {
    const USAGE: &str = "usage: verify-totals <when the rows were read, in Unix seconds> \
        <Claude Code's folder> <Codex's folder>";
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let [read_at, claude_code, codex] = arguments.as_slice() else {
        return Err(USAGE.into());
    };
    let read_at = read_at.to_str().and_then(|seconds| seconds.parse().ok());
    let read_at = read_at.and_then(|seconds| DateTime::from_timestamp(seconds, 0));
    let end = read_at.ok_or(USAGE)? - STORING_MAX;
    let rows = io::read_to_string(io::stdin())?;
    let mut has_parted = false;
    for (harness, folder, kinds) in [
        (Harness::ClaudeCode, claude_code, ["projects"].as_slice()),
        (Harness::Codex, codex, &["sessions", "archived_sessions"]),
    ] {
        let stored = rows
            .lines()
            .filter_map(|row| row.strip_prefix(harness.as_str())?.strip_prefix('\t'))
            .map(str::parse)
            .collect::<Result<Vec<StoredCall>, _>>()?;
        let mut paths = Vec::new();
        for kind in kinds {
            add_session_files(&mut paths, &Path::new(folder).join(kind))?;
        }
        // Each file is read when its turn comes, so only one is held at a time.
        let mut unread = None;
        let files = paths.iter().map_while(|path| match read(path) {
            Ok(file) => Some(file),
            Err(error) => {
                unread = Some(format!("cannot read {}: {error}", path.display()));
                None
            }
        });
        let found = CountedFiles::of(harness, files);
        if let Some(error) = unread {
            return Err(error.into());
        }

        let comparison = Comparison::new(&found, &stored, end);
        println!("{}, {} files", harness.as_str(), paths.len());
        println!(
            "  files: {}\n  scry:  {}",
            comparison.files, comparison.scry
        );
        println!(
            "  {} sessions part; {} of scry's have no file, and {} calls are too new to compare",
            comparison.partings.len(),
            comparison.fileless_sessions,
            comparison.new_calls
        );
        for parting in comparison.partings.iter().take(PRINTED_MAX) {
            println!("{parting}");
        }
        has_parted |= !comparison.partings.is_empty();
    }
    Ok(if has_parted {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// Adds the session files under `folder` to `paths`; a missing folder holds none.
fn add_session_files(paths: &mut Vec<PathBuf>, folder: &Path) -> io::Result<()> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            add_session_files(paths, &path)?;
        } else if is_session_file(&path) {
            paths.push(path);
        }
    }
    Ok(())
}

/// Whether `path` names a session file, compressed or not. A workflow's journal only repeats its
/// agents' files.
fn is_session_file(path: &Path) -> bool {
    let name = if is_compressed(path) {
        path.file_stem()
    } else {
        path.file_name()
    };
    name.map(Path::new).is_some_and(|name| {
        name.extension() == Some(OsStr::new("jsonl")) && name != Path::new("journal.jsonl")
    })
}

/// Whether the file at `path` is a rollout Codex compressed after a week.
fn is_compressed(path: &Path) -> bool {
    path.extension() == Some(OsStr::new("zst"))
}

/// The file at `path`, decompressed when it needs to be.
fn read(path: &Path) -> io::Result<HistoryFile> {
    let bytes = fs::read(path)?;
    let bytes = if is_compressed(path) {
        zstd::decode_all(&*bytes)?
    } else {
        bytes
    };
    Ok(HistoryFile {
        path: path.to_owned(),
        bytes,
    })
}
