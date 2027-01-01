//! Codex tries to acquire the writer lock without blocking. Even a brief test lock
//! would prevent it from opening a thread, so only inspect the kernel's lock table.

use std::path::PathBuf;
use std::sync::Arc;

use scry_pipeline::{LiveReader, LiveReading, async_trait};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub(crate) struct Locks(pub(crate) PathBuf);

#[cfg(not(target_os = "linux"))]
#[async_trait]
impl LiveReader for Locks {
    async fn run(
        &self,
        live: watch::Sender<Option<Arc<[LiveReading]>>>,
        _cancel: CancellationToken,
    ) {
        live.send_replace(None);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeSet;
    use std::fs;
    use std::io::{self, Read};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, openat, statat};
    use scry_pipeline::LiveStatus;
    use scry_schema::NativeId;

    use super::{Arc, CancellationToken, LiveReader, LiveReading, Locks, async_trait, watch};

    fn writer(line: &str) -> Option<(u64, u64)> {
        let mut fields = line.split_ascii_whitespace();
        // Blocked requests have an extra arrow before the lock class.
        if fields.nth(1)? != "FLOCK" || fields.nth(1)? != "WRITE" {
            return None;
        }
        let mut file = fields.nth(1)?.split(':');
        let major = u32::from_str_radix(file.next()?, 16).ok()?;
        let minor = u32::from_str_radix(file.next()?, 16).ok()?;
        let inode = file.next()?.parse().ok()?;
        Some((rustix::fs::makedev(major, minor), inode))
    }

    fn held(home: &Path) -> io::Result<BTreeSet<NativeId>> {
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY;
        let root = openat(CWD, home, flags, Mode::empty())?;
        let folder = openat(&root, "thread-writer-locks", flags, Mode::empty())?;
        // A partial table could make an active writer appear to have exited.
        let mut locks = String::new();
        let mut table = fs::File::open("/proc/locks")?.take(8 * 1024 * 1024);
        table.read_to_string(&mut locks)?;
        if table.limit() == 0 || (!locks.is_empty() && !locks.ends_with('\n')) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let writers: BTreeSet<_> = locks.lines().filter_map(writer).collect();
        let mut ids = BTreeSet::new();
        for entry in Dir::read_from(&folder)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(thread) = name.to_str().ok().and_then(|s| s.strip_suffix(".lock")) else {
                continue;
            };
            let meta = match statat(&folder, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(meta) => meta,
                Err(rustix::io::Errno::NOENT) => continue,
                Err(error) => return Err(error.into()),
            };
            if FileType::from_raw_mode(meta.st_mode) == FileType::RegularFile
                && meta.st_nlink == 1
                && writers.contains(&(meta.st_dev, meta.st_ino))
                && let Ok(id) = thread.parse()
            {
                ids.insert(id);
            }
        }
        Ok(ids)
    }

    fn readings(ids: BTreeSet<NativeId>, previous: &[LiveReading]) -> Arc<[LiveReading]> {
        // Lock files survive the writer. Their modification times cannot date an acquisition.
        #[expect(
            clippy::disallowed_methods,
            reason = "timestamp a newly observed live writer at the capture boundary"
        )]
        let now = SystemTime::now().into();
        ids.into_iter()
            .map(|session| {
                let at = previous
                    .binary_search_by(|r| r.session.cmp(&session))
                    .map_or(now, |i| previous[i].at);
                LiveReading {
                    session,
                    status: LiveStatus::Alive,
                    at,
                    can_see_waits: false,
                    continues_at_limit: false,
                }
            })
            .collect()
    }

    #[async_trait]
    impl LiveReader for Locks {
        async fn run(
            &self,
            live: watch::Sender<Option<Arc<[LiveReading]>>>,
            cancel: CancellationToken,
        ) {
            let mut tick = tokio::time::interval(Duration::from_millis(500));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = live.closed() => return,
                    _ = tick.tick() => {}
                }
                // A home can contain thousands of old locks. Batch the stats on a blocking thread.
                let home = self.0.clone();
                let snapshot = tokio::task::spawn_blocking(move || held(&home))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .map(|ids| readings(ids, live.borrow().as_deref().unwrap_or_default()));
                if *live.borrow() != snapshot {
                    live.send_replace(snapshot);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::process::Stdio;

        use proptest::prelude::*;
        use scry_pipeline::{Harness, Roots};
        use tokio::process::Command;
        use tokio::time::timeout;

        use super::*;
        use crate::Codex;

        #[test]
        fn a_linked_directory_cannot_report_an_outside_writer() {
            let dir = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let folder = dir.path().join("thread-writer-locks");
            std::os::unix::fs::symlink(outside.path(), &folder).unwrap();
            let file = fs::File::create(outside.path().join("other.lock")).unwrap();
            file.lock().unwrap();
            assert!(held(dir.path()).is_err());
        }

        #[test]
        fn a_second_name_for_an_unrelated_lock_is_not_a_writer() {
            let dir = tempfile::tempdir().unwrap();
            let file = fs::File::create(dir.path().join("other")).unwrap();
            file.lock().unwrap();
            let folder = dir.path().join("thread-writer-locks");
            fs::create_dir(&folder).unwrap();
            fs::hard_link(dir.path().join("other"), folder.join("alias.lock")).unwrap();
            assert!(held(dir.path()).unwrap().is_empty());
        }

        #[test]
        fn only_held_exclusive_flocks_identify_writers() {
            assert_eq!(
                writer("1: FLOCK ADVISORY WRITE 7 103:0a:23 0 EOF"),
                Some((rustix::fs::makedev(0x103, 10), 23))
            );
            for other in [
                "2: -> FLOCK ADVISORY WRITE 7 08:01:23 0 EOF",
                "3: POSIX ADVISORY WRITE 7 08:01:23 0 EOF",
                "4: FLOCK ADVISORY READ 7 08:01:23 0 EOF",
            ] {
                assert_eq!(writer(other), None);
            }
        }

        proptest! {
            #[test]
            fn any_lock_record_is_safe(line in any::<String>()) {
                let _ = writer(&line);
            }
        }

        #[tokio::test]
        async fn a_thread_disappears_with_its_writer_even_if_the_file_remains() {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().join(".codex/thread-writer-locks");
            fs::create_dir_all(&folder).unwrap();
            let path = folder.join("thread.lock");
            fs::write(folder.join("stale.lock"), []).unwrap();
            let mut child = Command::new("flock")
                .arg("--no-fork")
                .arg(&path)
                .args(["sleep", "30"])
                .kill_on_drop(true)
                .stdin(Stdio::null())
                .spawn()
                .unwrap();
            let roots = Roots::new(dir.path().to_owned(), |_| None, None);
            let reader = Codex::default().live_readers(&roots).pop().unwrap();
            let cancel = CancellationToken::new();
            let stop = cancel.clone();
            let (tx, mut rx) = watch::channel(None);
            let task = tokio::spawn(async move { reader.run(tx, stop).await });
            let deadline = Duration::from_secs(2);
            {
                let seen = timeout(
                    deadline,
                    rx.wait_for(|s| s.as_ref().is_some_and(|r| !r.is_empty())),
                )
                .await
                .unwrap()
                .unwrap();
                let sessions = Arc::clone(seen.as_ref().unwrap());
                drop(seen);
                assert_eq!(sessions.len(), 1);
                assert_eq!(sessions[0].session.as_str(), "thread");
                assert_eq!(sessions[0].status, LiveStatus::Alive);
                assert!(!sessions[0].can_see_waits);
            }
            child.kill().await.unwrap();
            timeout(deadline, rx.changed()).await.unwrap().unwrap();
            assert!(rx.borrow().as_ref().unwrap().is_empty());
            assert!(path.is_file());
            cancel.cancel();
            task.await.unwrap();
        }
    }
}
