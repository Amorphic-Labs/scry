//! Claude Code leaves session files behind after a crash. Verify the process on every poll.

use rustix::fs::{AtFlags, CWD, Dir, FileType, Mode, OFlags, openat, statat};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::DateTime;
use scry_pipeline::{LiveReader, LiveReading, LiveStatus, async_trait};
use scry_schema::NativeId;
use serde::Deserialize;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub(crate) struct Sessions(pub(crate) PathBuf);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registration {
    pid: u32,
    session_id: NativeId,
    proc_start: String,
    pid_domain: Option<String>,
    kind: Option<String>,
    entrypoint: Option<String>,
    status: Option<String>,
    waiting_for: Option<String>,
    status_updated_at: Option<i64>,
}

impl Registration {
    fn reading(&self, modified: SystemTime, auto_continue: bool) -> LiveReading {
        let status = match self.status.as_deref() {
            Some("busy") => LiveStatus::Working,
            Some("idle") => LiveStatus::Idle,
            Some("waiting") => match self.waiting_for.as_deref() {
                Some("permission prompt" | "sandbox request" | "worker request") => {
                    LiveStatus::NeedsApproval
                }
                Some("dialog open") => LiveStatus::Alive,
                _ => LiveStatus::AskedQuestion,
            },
            _ => LiveStatus::Alive,
        };
        let terminal = self.entrypoint.as_deref() == Some("cli");
        LiveReading {
            session: self.session_id.clone(),
            status,
            at: self
                .status_updated_at
                .and_then(DateTime::from_timestamp_millis)
                .unwrap_or_else(|| modified.into()),
            // An SDK host may ask a person without changing the session's status.
            can_see_waits: terminal && status != LiveStatus::Alive,
            continues_at_limit: terminal
                && self.kind.as_deref() == Some("interactive")
                && auto_continue,
        }
    }

    fn is_current(&self, namespace: &str) -> io::Result<bool> {
        if self
            .pid_domain
            .as_deref()
            .is_some_and(|domain| !domain.ends_with(namespace))
        {
            return Ok(false);
        }
        let file = match File::open(format!("/proc/{}/stat", self.pid)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        let stat = bounded(file, 8192)?;
        Ok(process_start(&stat) == Some(self.proc_start.as_str()))
    }
}

fn process_start(stat: &[u8]) -> Option<&str> {
    // The command in field 2 can contain spaces, parentheses and non-UTF-8 bytes.
    let close = stat.iter().rposition(|&b| b == b')')?;
    let mut fields = std::str::from_utf8(&stat[close + 1..])
        .ok()?
        .split_ascii_whitespace();
    if matches!(fields.next()?, "Z" | "X") {
        return None;
    }
    fields.nth(18)
}

fn priority(reading: &LiveReading) -> u8 {
    match reading.status {
        LiveStatus::NeedsApproval | LiveStatus::AskedQuestion => 3,
        LiveStatus::Working => 2,
        LiveStatus::Idle => 1,
        LiveStatus::Alive => 0,
    }
}

// Reject oversized files even when they grow between the stat and the read.
fn bounded(file: File, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn regular(folder: &File, name: &str) -> io::Result<File> {
    // A numeric name can still be a link to a credential or a pipe. Pin the directory
    // and check the opened file too, in case the entry changed after the stat.
    let stat = statat(folder, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = File::from(openat(folder, name, flags, Mode::empty())?);
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.ino() != stat.st_ino {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

struct Cached {
    meta: std::fs::Metadata,
    record: Registration,
}

impl Cached {
    fn load(folder: &File, name: &str, old: Option<&Self>) -> io::Result<Option<Self>> {
        let file = regular(folder, name)?;
        let meta = file.metadata()?;
        if old.is_some_and(|c| {
            c.meta.ino() == meta.ino()
                && c.meta.ctime() == meta.ctime()
                && c.meta.ctime_nsec() == meta.ctime_nsec()
                && c.meta.len() == meta.len()
        }) {
            return Ok(None);
        }
        let record = serde_json::from_slice(&bounded(file, 64 * 1024)?)?;
        Ok(Some(Self { meta, record }))
    }
}

impl Sessions {
    fn auto_continue(root: &File) -> bool {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Settings {
            auto_continue_at_usage_limit: Option<bool>,
        }
        match regular(root, "settings.json").and_then(|file| bounded(file, 1024 * 1024)) {
            Ok(bytes) => serde_json::from_slice::<Settings>(&bytes)
                .is_ok_and(|s| s.auto_continue_at_usage_limit != Some(false)),
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        }
    }

    async fn snapshot(&self, cache: &mut BTreeMap<u32, Cached>) -> io::Result<Arc<[LiveReading]>> {
        let root = self.0.clone();
        let mut records = std::mem::take(cache);
        let (records, snapshot) = tokio::task::spawn_blocking(move || {
            let snapshot = Self::read(&root, &mut records);
            (records, snapshot)
        })
        .await
        .map_err(io::Error::other)?;
        *cache = records;
        snapshot
    }

    fn read(path: &Path, cache: &mut BTreeMap<u32, Cached>) -> io::Result<Arc<[LiveReading]>> {
        let namespace = std::fs::read_link("/proc/self/ns/pid")?;
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY;
        let root = File::from(openat(CWD, path, flags, Mode::empty())?);
        let folder = File::from(openat(&root, "sessions", flags, Mode::empty())?);
        let auto_continue = Self::auto_continue(&root);
        let mut present = std::collections::BTreeSet::new();
        let mut readings = BTreeMap::new();
        for entry in Dir::read_from(&folder)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            let Some(pid) = name
                .strip_suffix(".json")
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            if name != format!("{pid}.json") {
                continue;
            }
            let previous = cache.get(&pid);
            let cached = match Cached::load(&folder, name, previous) {
                Ok(Some(row)) => cache.entry(pid).insert_entry(row).into_mut(),
                Ok(None) => previous.expect("only a cached registration can be unchanged"),
                // Never publish a disappearance on a partial rewrite of a known registration.
                Err(error) if previous.is_some() => return Err(error),
                Err(_) => continue,
            };
            present.insert(pid);
            let record = &cached.record;
            if record.pid == pid && record.is_current(&namespace.to_string_lossy())? {
                let reading = record.reading(cached.meta.modified()?, auto_continue);
                let key =
                    |r: &LiveReading| (priority(r), r.at, r.status == LiveStatus::NeedsApproval);
                if readings
                    .get(&reading.session)
                    .is_none_or(|(previous, old)| (key(&reading), pid) > (key(old), *previous))
                {
                    // The snapshot owns its session id independently of the lookup key.
                    readings.insert(reading.session.clone(), (pid, reading));
                }
            }
        }
        cache.retain(|pid, _| present.contains(pid));
        Ok(readings.into_values().map(|(_, r)| r).collect())
    }
}

#[async_trait]
impl LiveReader for Sessions {
    async fn run(
        &self,
        live: watch::Sender<Option<Arc<[LiveReading]>>>,
        cancel: CancellationToken,
    ) {
        let mut cache = BTreeMap::new();
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let snapshot = tokio::select! {
                () = cancel.cancelled() => return,
                () = live.closed() => return,
                snapshot = async {
                    tick.tick().await;
                    self.snapshot(&mut cache).await.ok()
                } => snapshot,
            };
            if *live.borrow() != snapshot {
                live.send_replace(snapshot);
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
