//! Tailer notifications carry only the latest length and path. A slow state read
//! can skip intermediate sizes without losing lines or delaying delivery.

use std::io::{self, BufRead as _, Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::FileExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use scry_pipeline::{FileFingerprint, Harness, TurnFold, is_compressed};
use scry_schema::NativeId;
use tokio::sync::watch;

use super::{FileMetadata, Tailer, Tracked, is_recent};
use crate::SessionStates;

static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Clone)]
pub(super) struct Write {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

impl Tailer {
    pub(super) fn observe(&self, fingerprint: FileFingerprint, tracked: &mut Tracked, len: u64) {
        let Some(modified) = tracked.modified else {
            return;
        };
        if is_compressed(&tracked.path) {
            return;
        }
        if !is_recent(Some(modified)) {
            match self.states.tracks(self.harness.as_ref(), &tracked.path) {
                Some(true) => {}
                Some(false) => {
                    tracked.session = None;
                    return;
                }
                None => return,
            }
        }
        if let Some(sender) = &tracked.session {
            sender.send_if_modified(|last| {
                if (last.len, last.modified) == (len, modified) && last.path == tracked.path {
                    return false;
                }
                last.path.clone_from(&tracked.path);
                last.len = len;
                last.modified = modified;
                true
            });
            return;
        }
        let Some(native) = self.harness.file_session(&tracked.path) else {
            return;
        };
        let (sender, writes) = watch::channel(Write {
            path: tracked.path.clone(),
            len,
            modified,
        });
        tracked.session = Some(sender);
        // Dropping the tracked file closes the channel, including on shutdown.
        tokio::spawn(follow(
            Arc::clone(&self.states),
            Arc::clone(&self.harness),
            native,
            fingerprint,
            writes,
            self.initial.clone(),
        ));
    }
}

async fn follow(
    states: Arc<SessionStates>,
    harness: Arc<dyn Harness>,
    mut native: NativeId,
    fingerprint: FileFingerprint,
    mut writes: watch::Receiver<Write>,
    mut initial: Option<tokio_util::task::task_tracker::TaskTrackerToken>,
) {
    let kind = &harness.def().kind;
    let mut cursor = Cursor::default();
    loop {
        let permit = READS
            .acquire()
            .await
            .expect("the file read limit never closes");
        let write = writes.borrow_and_update().clone();
        if writes.has_changed().is_err() {
            break;
        }
        if let Some(next) = harness.file_session(&write.path)
            && next != native
        {
            states.removed(kind, &native, fingerprint);
            native = next;
        }
        let reader = Arc::clone(&harness);
        let closed = writes.clone();
        let read = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            cursor.read(reader.as_ref(), fingerprint, &write, &closed)?;
            io::Result::Ok((cursor, write.modified))
        })
        .await;
        if let Ok(Ok((next, modified))) = read {
            cursor = next;
            if !writes.has_changed().unwrap_or(true) {
                states.file(kind, &native, fingerprint, &cursor.fold, modified);
            }
        } else {
            tracing::debug!("live transcript unavailable");
            states.removed(kind, &native, fingerprint);
            cursor = Cursor::default();
        }
        drop(initial.take());
        if writes.changed().await.is_err() {
            break;
        }
    }
    states.removed(kind, &native, fingerprint);
}

#[derive(Default)]
struct Cursor {
    fold: Arc<TurnFold>,
    offset: u64,
    boundary: Vec<u8>,
}

impl Cursor {
    fn read(
        &mut self,
        harness: &dyn Harness,
        fingerprint: FileFingerprint,
        write: &Write,
        writes: &watch::Receiver<Write>,
    ) -> io::Result<()> {
        let mut file = std::fs::File::open(&write.path)?;
        let metadata = FileMetadata::of_open(&file)?;
        if metadata.fingerprint != fingerprint || metadata.len < write.len {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // A truncate and refill between polls may grow past the delivery cursor.
        // Check the last complete line's suffix without changing that cursor.
        let mut prior = [0; 128];
        let sample = &mut prior[..self.boundary.len()];
        if self.offset >= write.len
            || file
                .read_exact_at(sample, self.offset - sample.len() as u64)
                .is_err()
            || sample != self.boundary
        {
            *self = Self::default();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader =
            std::io::BufReader::with_capacity(128 * 1024, file.take(write.len - self.offset));
        let mut line = Vec::new();
        let fold = Arc::make_mut(&mut self.fold);
        while writes.has_changed().is_ok() && reader.read_until(b'\n', &mut line)? != 0 {
            let Some(body) = line.strip_suffix(b"\n") else {
                break;
            };
            harness.follow(body, fold);
            self.offset += line.len() as u64;
            self.boundary.clear();
            self.boundary
                .extend_from_slice(&line[line.len().saturating_sub(prior.len())..]);
            line.clear();
        }
        Ok(())
    }
}
