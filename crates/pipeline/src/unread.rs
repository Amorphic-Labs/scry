//! The files and folders the agent found and can't read, which it shares with the server of its
//! process: what is missing from the store says so nowhere else.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use scry_schema::StreamName;

/// A file or folder the agent found and doesn't read, so nothing in it is counted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadPath {
    /// The stream its lines would be on.
    pub stream: StreamName,
    /// Why the agent doesn't read it.
    pub reason: UnreadPathReason,
}

/// Why the agent doesn't read a file or folder it found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnreadPathReason {
    /// The system refuses to open or list it, as without the permission to.
    Unreadable,
    /// It is a link that leads out of the harness's folder.
    LinkOutside,
    /// Its name isn't UTF-8, which the agent's cursors can't hold.
    NameNotUtf8,
}

/// The paths each surface's latest listing couldn't read. Clones share them.
#[derive(Clone, Debug, Default)]
pub struct UnreadPaths(Arc<Mutex<BTreeMap<SurfaceKey, BTreeMap<PathBuf, UnreadPath>>>>);

/// A surface: the root its files are under, and their pattern.
type SurfaceKey = (PathBuf, Box<str>);

impl UnreadPaths {
    /// Puts `paths`, what the latest listing of `pattern` under `root` couldn't read, in place of
    /// what the one before couldn't.
    pub fn replace(&self, root: &Path, pattern: &str, paths: BTreeMap<PathBuf, UnreadPath>) {
        self.lock().insert((root.to_owned(), pattern.into()), paths);
    }

    /// Every path that can't be read now, once each, by path.
    pub fn list(&self) -> BTreeMap<PathBuf, UnreadPath> {
        self.lock()
            .values()
            .flatten()
            .map(|(path, unread)| (path.clone(), unread.clone()))
            .collect()
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<SurfaceKey, BTreeMap<PathBuf, UnreadPath>>> {
        self.0
            .lock()
            .expect("no listing panics while holding the lock")
    }
}
