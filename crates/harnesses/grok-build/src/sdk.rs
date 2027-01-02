//! Local `@cursor/sdk` SQLite stores, including T3 Code's. The `runs` ledger
//! has timestamps and turn totals even with run-event retention disabled.
//! Never open the checkpoint stores or select agent metadata or resume data.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, params};
use scry_pipeline::{
    AgentCursor, Captured, Field, MapOutcome, NativeIds, Position, RawLog, RootSpec, Roots,
    RowContext, Source, SourceCtx, SourceDescriptor, SourceError, async_trait,
};
use scry_schema::{
    CoreRow, CoreTable, EventId, HarnessKind, MessageRole, ModelId, NativeId, SessionEndRow,
    StepStatus, StreamName,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::rows::{Attributes, Place, Usage};
use crate::{LogRows, OWNER, Reader, SDK, session_id, session_row};

// Match the T3 connector's cadence. Keep transactions short, but let a backlog
// drain between polls without an active writer starving newly discovered stores.
const POLL: Duration = Duration::from_secs(5);
const BATCH_ROWS_MAX: i32 = 32;
const BATCH_BYTES_MAX: usize = 4 * 1024 * 1024;
const BATCHES_PER_STORE_MAX: usize = 8;
// An outage is reported again every hour, so a day's scorecard counts one that began before it.
const FAILED_POLLS_PER_REPORT: u64 = 60 * 60 / POLL.as_secs();
// What the source sends when it can't read a store. It is no run, so it counts as malformed; the
// data-health scorecard finds it by this body (deploy/data-health/source-faults.sql).
const READ_ERROR: &str = r#"{"read_error":"sdk_index"}"#;

pub(super) fn source(roots: &Roots) -> Box<dyn Source> {
    let home = roots.resolve(
        &(&HarnessKind::GrokBuild).into(),
        &RootSpec {
            env: "SCRY_CURSOR_HOME".into(),
            default: ".cursor".into(),
        },
    );
    Box::new(Stores {
        projects: home.join("projects"),
        descriptor: SourceDescriptor {
            streams: Box::new([SDK.parse().expect("declared stream")]),
        },
    })
}

struct Stores {
    projects: PathBuf,
    descriptor: SourceDescriptor,
}

// A run gets its row before it starts. A different agent can complete first,
// so a high-water mark alone would permanently skip the earlier run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Watermark {
    last: i64,
    run: String,
    pending: BTreeSet<i64>,
}

/// The size, inode and modification time of a store's database and of its write-ahead log, `None`
/// for a log that doesn't exist. Every commit changes one of them, and the inode tells another file
/// put in the store's place.
type Revision = [Option<Stamp>; 2];
type Stamp = (u64, u64, i64, i64);

fn stamp(metadata: &fs::Metadata) -> Stamp {
    let (seconds, nanos) = (metadata.mtime(), metadata.mtime_nsec());
    (metadata.len(), metadata.ino(), seconds, nanos)
}

/// Whether a commit changed the store since `cutoff`. An empty log doesn't count: the first read of
/// a closed store creates one.
fn is_since(revision: &Revision, cutoff: DateTime<Utc>) -> bool {
    revision
        .iter()
        .flatten()
        .any(|&(len, _, seconds, _)| len > 0 && seconds >= cutoff.timestamp())
}

#[derive(Default)]
struct Discovery {
    /// Each store's database and its revision, taken before any read of the store.
    stores: Vec<(PathBuf, Revision)>,
    failed: bool,
}

impl Discovery {
    // An absent optional directory is normal. An unreadable one must be visible
    // without cutting off sibling projects or leaking the path in a log.
    fn optional<T>(&mut self, read: io::Result<T>) -> Option<T> {
        match read {
            Ok(entry) => Some(entry),
            Err(error) => {
                self.failed |= error.kind() != io::ErrorKind::NotFound;
                None
            }
        }
    }

    fn directories(&mut self, root: &Path) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(entries) = self.optional(fs::read_dir(root)) {
            for entry in entries {
                if let Some(entry) = self.optional(entry)
                    && self
                        .optional(entry.file_type())
                        .is_some_and(|kind| kind.is_dir())
                {
                    paths.push(entry.path());
                }
            }
        }
        paths
    }

    fn scan(projects: &Path) -> Self {
        let mut scan = Self::default();
        for project in scan.directories(projects) {
            let stores = project.join("sdk-agent-store");
            if !scan
                .optional(stores.symlink_metadata())
                .is_some_and(|meta| meta.is_dir())
            {
                continue;
            }
            for store in scan.directories(&stores) {
                let path = store.join("index.db");
                if let Some(database) = scan
                    .optional(path.symlink_metadata())
                    .filter(fs::Metadata::is_file)
                {
                    let log = scan.optional(store.join("index.db-wal").symlink_metadata());
                    let revision = [Some(stamp(&database)), log.as_ref().map(stamp)];
                    scan.stores.push((path, revision));
                }
            }
        }
        scan
    }
}

fn partition(path: &Path) -> Box<str> {
    // Unix paths are arbitrary bytes. Lossy UTF-8 could merge two cursor keys.
    url::form_urlencoded::byte_serialize(path.as_os_str().as_encoded_bytes())
        .collect::<String>()
        .into()
}

struct Batch {
    records: Vec<Captured>,
    after: Watermark,
    is_full: bool,
}

/// The store's next finished runs after `after`, without those of an agent, a session here, that has
/// done nothing since `cutoff`, in Unix seconds: one store holds many agents' runs.
fn read_batch(
    path: &Path,
    mut after: Watermark,
    stream: &StreamName,
    cutoff: Option<i64>,
    cancel: &CancellationToken,
) -> rusqlite::Result<Batch> {
    // Release the handle before waiting on delivery or another store. Keeping
    // connections in the ready queue would pin one file per backlogged project.
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_millis(300))?;
    let transaction = db.transaction()?;
    // A replaced store can reuse SQLite row numbers. Re-read if the anchor
    // disappeared: session and run ids deduplicate every surviving fact.
    if after.last != 0
        && transaction
            .query_row(
                "SELECT hex(run_id) FROM runs WHERE rowid = ?1",
                [after.last],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .as_ref()
            != Some(&after.run)
    {
        after = Watermark::default();
    }
    if !after.pending.is_empty() {
        let pending = serde_json::to_string(&after.pending).expect("integer keys serialize");
        after.pending = transaction
            .prepare("SELECT rowid FROM runs WHERE rowid IN (SELECT value FROM json_each(?1))")?
            .query_map([pending], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
    }
    // Merge pending completions and new rows by rowid. An OR with ORDER BY
    // scans the entire acknowledged prefix even when there are no new rows.
    // SQLite allows BLOBs in text columns. json_object would stop the whole
    // statement on one such cell, so emit a malformed projection for that row.
    let mut statement = transaction.prepare(
        "SELECT rowid, hex(run_id), coalesce(finished_at,cancelled_at,expired_at) IS NOT NULL,
                CASE WHEN 'blob' IN (typeof(run_id),typeof(agent_id),typeof(turn_number),typeof(status),
                    typeof(model),typeof(usage_json),typeof(result),typeof(started_at),
                    typeof(coalesce(finished_at,cancelled_at,expired_at)))
                THEN json_object('invalid_row', rowid)
                ELSE json_object('run_id',run_id, 'agent_id',agent_id, 'turn_number',turn_number,
                    'status',status, 'model',model, 'usage_json',usage_json, 'result',result,
                    'started_at',started_at, 'finished_at',coalesce(finished_at,cancelled_at,expired_at)) END,
                ifnull(agent_id IN (SELECT agent_id FROM runs GROUP BY agent_id HAVING
                    max(unixepoch(coalesce(finished_at,cancelled_at,expired_at,started_at))) < ?4), FALSE)
           FROM runs
          WHERE rowid IN (
              SELECT rowid FROM runs WHERE rowid IN (SELECT value FROM json_each(?2))
                AND coalesce(finished_at,cancelled_at,expired_at) IS NOT NULL
              UNION ALL SELECT rowid FROM runs WHERE rowid > ?1
              ORDER BY 1 LIMIT ?3)
          ORDER BY rowid"
    )?;
    let pending = serde_json::to_string(&after.pending).expect("integer keys serialize");
    // Without a cutoff the comparison to it is null, so no agent is idle.
    let mut rows = statement.query(params![after.last, pending, BATCH_ROWS_MAX, cutoff])?;
    let mut records = Vec::new();
    let mut bytes = 0;
    let mut rows_read = 0;
    let key = partition(path);
    while !cancel.is_cancelled()
        && let Some(row) = rows.next()?
    {
        rows_read += 1;
        let index = row.get(0)?;
        if index > after.last {
            after.last = index;
            after.run = row.get(1)?;
        }
        if !row.get::<_, bool>(2)? {
            after.pending.insert(index);
            continue;
        }
        after.pending.remove(&index);
        // Passed for good: an agent that goes on later brings its later runs alone, as a session
        // deleted before it goes on does.
        if row.get(4)? {
            continue;
        }
        let body = row.get_ref(3)?.as_bytes().map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
        // A pathological backlog must not inflate every exported record. A
        // restart before it clears safely backfills from the start of the store.
        let watermark = if after.pending.len() > 256 {
            serde_json::to_string(&Watermark::default())
        } else {
            serde_json::to_string(&after)
        }
        .expect("watermark serializes");
        bytes += body.len() + watermark.len();
        records.push(Captured {
            stream: stream.clone(),
            body: body.into(),
            position: Position::Database {
                // Each queued row owns the local key until acknowledgement.
                partition: Some(key.clone()),
                watermark: watermark.into(),
            },
            attributes: BTreeMap::new(),
        });
        if bytes >= BATCH_BYTES_MAX {
            break;
        }
    }
    Ok(Batch {
        records,
        after,
        is_full: rows_read == BATCH_ROWS_MAX || bytes >= BATCH_BYTES_MAX,
    })
}

#[async_trait]
impl Source for Stores {
    fn descriptor(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    async fn run(&self, ctx: SourceCtx) -> Result<(), SourceError> {
        let stream = &self.descriptor.streams[0];
        let mut cursors: HashMap<Box<str>, Watermark> = ctx
            .resume()
            .iter()
            .filter_map(|cursor| {
                let AgentCursor::Database(cursor) = cursor else {
                    return None;
                };
                if &cursor.stream != stream {
                    return None;
                }
                Some((
                    cursor.partition.clone()?,
                    serde_json::from_str(&cursor.watermark).ok()?,
                ))
            })
            .collect();
        let mut ticks = tokio::time::interval(POLL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failed_polls: u64 = 0;
        // Opening a store reads its whole write-ahead log, so read only those that changed.
        let mut read: HashMap<PathBuf, Revision> = HashMap::new();
        loop {
            tokio::select! {
                () = ctx.cancellation().cancelled() => return Ok(()),
                _ = ticks.tick() => {}
            }
            let projects = self.projects.clone();
            let scan = tokio::task::spawn_blocking(move || Discovery::scan(&projects))
                .await
                .map_err(SourceError::new)?;
            let mut failed = scan.failed;
            #[expect(
                clippy::disallowed_methods,
                reason = "expiry compares the stores' modification times to the clock"
            )]
            let cutoff = ctx
                .expiry()
                .map(|expiry| DateTime::<Utc>::from(expiry.cutoff(SystemTime::now())));
            let mut ready: VecDeque<_> = scan
                .stores
                .into_iter()
                .filter(|(path, revision)| read.get(path) != Some(revision))
                .filter(|(_, revision)| cutoff.is_none_or(|cutoff| is_since(revision, cutoff)))
                .map(|(path, revision)| (path, revision, 1))
                .collect();
            while let Some((path, revision, batch_number)) = ready.pop_front() {
                if ctx.cancellation().is_cancelled() {
                    return Ok(());
                }
                // Each short blocking read owns its path and a copy of the last
                // emitted position. A failed read must not advance the cursor.
                let key = partition(&path);
                let after = cursors.get(&key).cloned().unwrap_or_default();
                let cancel = ctx.cancellation().clone();
                let stream = stream.clone();
                let (path, batch) = tokio::task::spawn_blocking(move || {
                    let cutoff = cutoff.map(|cutoff| cutoff.timestamp());
                    let batch = read_batch(&path, after, &stream, cutoff, &cancel);
                    (path, batch)
                })
                .await
                .map_err(SourceError::new)?;
                let batch = match batch {
                    Ok(batch) => batch,
                    Err(error) => {
                        failed = true;
                        tracing::debug!(code = ?error.sqlite_error_code(), "cannot read Grok Build SDK index; retrying next poll");
                        continue;
                    }
                };
                for record in batch.records {
                    tokio::select! {
                        () = ctx.cancellation().cancelled() => return Ok(()),
                        sent = ctx.emit(record) => if sent.is_err() { return Ok(()); }
                    }
                }
                cursors.insert(key, batch.after);
                if !batch.is_full {
                    read.insert(path, revision);
                } else if batch_number < BATCHES_PER_STORE_MAX {
                    ready.push_back((path, revision, batch_number + 1));
                }
            }
            failed_polls = if failed { failed_polls + 1 } else { 0 };
            // The next poll reads whatever one failed poll left, so only a second in a row is
            // reported. A source failure has no database position.
            if failed_polls % FAILED_POLLS_PER_REPORT == 2 {
                let error = Captured {
                    stream: stream.clone(),
                    body: READ_ERROR.as_bytes().into(),
                    position: Position::Live,
                    attributes: BTreeMap::new(),
                };
                tokio::select! {
                    () = ctx.cancellation().cancelled() => return Ok(()),
                    sent = ctx.emit(error) => if sent.is_err() { return Ok(()); }
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct Completed {
    run_id: NativeId,
    agent_id: NativeId,
    turn_number: u64,
    status: Status,
    model: Option<ModelId>,
    usage_json: Option<Box<str>>,
    result: Option<Box<str>>,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Status {
    Finished,
    Failed,
    Cancelled,
    Expired,
    #[serde(other)]
    Unknown,
}

impl Completed {
    fn parse(log: &RawLog) -> Result<Self, MapOutcome> {
        let mut run: Self = serde_json::from_str(&log.body).map_err(|_| MapOutcome::Malformed)?;
        if matches!(run.status, Status::Unknown) {
            return Err(MapOutcome::Unmapped);
        }
        if run.finished_at < run.started_at
            || run.started_at.timestamp_nanos_opt().is_none()
            || run.finished_at.timestamp_nanos_opt().is_none()
        {
            return Err(MapOutcome::Malformed);
        }
        run.result = run.result.filter(|text| !text.is_empty());
        Ok(run)
    }
}

pub(super) fn ids(log: &RawLog) -> NativeIds {
    let Ok(run) = Completed::parse(log) else {
        return NativeIds::default();
    };
    NativeIds {
        session: Some(run.agent_id),
        message: run.result.map(|_| run.run_id.clone()),
        turn: Some(run.run_id),
        ..NativeIds::default()
    }
}

pub(super) fn reader() -> Reader {
    let fields: Box<[Field]> = Box::new([
        Field::column("run_id", "core_turn.native_id"),
        Field::column("agent_id", "core_session.native_id"),
        Field::column("turn_number", "core_turn_end.attributes"),
        Field::column("model", "core_turn_end.attributes"),
        Field::column("status", "core_turn_end.status"),
        Field::column("started_at", "core_turn.start_time"),
        Field::column("finished_at", "core_turn_end.end_time"),
        Field::column("usage_json", "core_turn_end.attributes"),
        Field::column("result", "core_content_messages.text"),
    ]);
    Reader::new(SDK, |_| "run".parse().ok(), [("run", fields)], &[], map)
}

fn map(record: RowContext<'_>, log: &RawLog) -> LogRows {
    let run = Completed::parse(log)?;
    let (label, status) = match run.status {
        Status::Finished => ("FINISHED", StepStatus::Ok),
        Status::Failed => ("FAILED", StepStatus::Error),
        Status::Expired => ("EXPIRED", StepStatus::Error),
        Status::Cancelled => ("CANCELLED", StepStatus::Cancelled),
        Status::Unknown => return Err(MapOutcome::Unmapped),
    };
    let turn_number = ("grok-build.turn_number".into(), run.turn_number.to_string());
    let mut attributes = Attributes::from([
        turn_number.clone(),
        ("grok-build.run_status".into(), label.into()),
    ]);
    if let Some(model) = run.model {
        attributes.insert("grok-build.model".into(), model.to_string());
    }
    if let Some(json) = run.usage_json {
        let usage: Usage = serde_json::from_str(&json).map_err(|_| MapOutcome::Malformed)?;
        usage.record(&mut attributes)?;
    }
    let mut place = Place {
        record,
        session: run.agent_id,
        turn: Some(run.run_id.clone()),
        at: run.started_at,
    };
    let mut rows = vec![
        place
            .start(None, Attributes::new())
            .expect("the run names its turn"),
    ];
    place.at = run.finished_at;
    rows.push(place.end(status, attributes)?);
    // A resumed SDK session has one end per run. Without an end, a cancelled
    // run with no response would appear active and contribute no elapsed time.
    let end_id = EventId::derive_in(CoreTable::SessionEnd, OWNER, &[&place.session, &run.run_id]);
    rows.push(CoreRow::SessionEnd(Box::new(SessionEndRow {
        header: record.header(end_id, run.finished_at, Attributes::from([turn_number])),
        session_id: session_id(&place.session),
        end_time: run.finished_at,
        status,
        reason: Some(label.into()),
    })));
    if let Some(text) = run.result {
        rows.extend(place.message(
            run.run_id,
            MessageRole::Assistant,
            None,
            Attributes::new(),
            json!({"type":"text","text":text}),
        ));
    }
    rows.push(session_row(
        &record,
        place.session,
        run.started_at,
        Some("cursor-sdk".parse().expect("declared entrypoint")),
        None,
    ));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn create_index(path: &Path) -> Connection {
        let writer = Connection::open(path).expect("database");
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE runs (run_id TEXT PRIMARY KEY, agent_id TEXT, turn_number INTEGER,
                    status TEXT, model TEXT, result TEXT, usage_json TEXT, started_at TEXT,
                    finished_at TEXT, cancelled_at TEXT, expired_at TEXT, resume TEXT);",
            )
            .expect("runs table");
        writer
    }

    #[test]
    fn a_poll_reads_past_unfinished_runs_and_shares_the_page_budget_fairly() {
        let home = tempfile::tempdir().expect("temporary SDK home");
        let page = usize::try_from(BATCH_ROWS_MAX).expect("positive page size");
        let limit = page * BATCHES_PER_STORE_MAX;
        for store in ["one", "two"] {
            let dir = home
                .path()
                .join(".cursor/projects/test/sdk-agent-store")
                .join(store);
            fs::create_dir_all(&dir).expect("store directory");
            create_index(&dir.join("index.db"))
                .execute(
                    "WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n < ?1)
                     INSERT INTO runs(run_id,agent_id,finished_at)
                     SELECT 'run-' || n, ?2, CASE WHEN n > ?3 THEN '2026-01-01T00:05:00Z' END FROM ids",
                    params![i64::try_from(limit + 1).expect("fixture size"), store, BATCH_ROWS_MAX],
                )
                .expect("unfinished first page and a backlog longer than a poll");
        }
        let source = source(&Roots::new(home.path().into(), |_| None, None));
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("test runtime")
            .block_on(async {
                let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
                let cancel = CancellationToken::new();
                let ctx = SourceCtx::new(Box::default(), sender, cancel.clone());
                let task = tokio::spawn(async move { source.run(ctx).await });
                let expected = (limit - page) * 2;
                let mut stores = Vec::with_capacity(expected);
                while let Ok(record) = tokio::time::timeout(POLL / 2, receiver.recv()).await {
                    let record = record.expect("source still running");
                    let row: serde_json::Value = serde_json::from_slice(&record.body).expect("run");
                    stores.push(row["agent_id"].as_str().expect("store").to_owned());
                }
                assert_eq!(stores.len(), expected);
                for pair in stores.chunks_exact(2 * page) {
                    assert_ne!(pair[0], pair[page]);
                }
                // The ninth page in each store waits for rediscovery.
                for _ in 0..2 {
                    let next = receiver.recv().await.expect("next poll");
                    let row: serde_json::Value = serde_json::from_slice(&next.body).expect("run");
                    assert_eq!(row["run_id"], format!("run-{}", limit + 1));
                }
                cancel.cancel();
                task.await.expect("source joined").expect("read succeeded");
            });
    }

    // Two polls in a row that open an unreadable store report a read error, so silence over three
    // shows no two in a row opened it. No connection stays open meanwhile, since SQLite would reuse
    // its file descriptor.
    #[test]
    fn a_store_is_opened_again_only_once_a_commit_changes_it() {
        let home = tempfile::tempdir().expect("temporary SDK home");
        let dir = home
            .path()
            .join(".cursor/projects/test/sdk-agent-store/one");
        fs::create_dir_all(&dir).expect("store directory");
        let path = dir.join("index.db");
        let finish = |writer: &Connection, run: &str| {
            writer
                .execute(
                    "INSERT INTO runs(run_id,finished_at) VALUES (?1,'2026-01-01T00:05:00Z')",
                    [run],
                )
                .expect("a finished run");
        };
        let set_mode = |mode| {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("sets the mode");
        };
        finish(&create_index(&path), "a");
        let source = source(&Roots::new(home.path().into(), |_| None, None));
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("test runtime")
            .block_on(async {
                let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
                let cancel = CancellationToken::new();
                let ctx = SourceCtx::new(Box::default(), sender, cancel.clone());
                let task = tokio::spawn(async move { source.run(ctx).await });
                let run_of = |record: Option<Captured>| {
                    let record = record.expect("source still running");
                    let row: serde_json::Value = serde_json::from_slice(&record.body).expect("run");
                    row["run_id"].as_str().map(str::to_owned)
                };
                assert_eq!(run_of(receiver.recv().await).as_deref(), Some("a"));

                // The first read of a closed store creates its log, so the next poll reads it too.
                tokio::time::sleep(POLL * 2).await;
                set_mode(0o000);
                assert!(
                    tokio::time::timeout(POLL * 3, receiver.recv())
                        .await
                        .is_err()
                );
                set_mode(0o600);

                // Only the write-ahead log changes, while the writer stays open.
                let writer = Connection::open(&path).expect("database");
                finish(&writer, "b");
                assert_eq!(run_of(receiver.recv().await).as_deref(), Some("b"));
                cancel.cancel();
                task.await.expect("source joined").expect("read succeeded");
            });
    }

    #[test]
    fn an_expired_store_or_agent_is_not_read() {
        let home = tempfile::tempdir().expect("temporary SDK home");
        for store in ["expired", "kept"] {
            let dir = home
                .path()
                .join(".cursor/projects/test/sdk-agent-store")
                .join(store);
            fs::create_dir_all(&dir).expect("store directory");
            create_index(&dir.join("index.db"))
                .execute_batch(&format!(
                    "INSERT INTO runs (run_id,agent_id,finished_at) VALUES
                        ('{store}-idle','idle','2026-01-01T00:00:02Z'),
                        ('{store}-first','active','2026-01-01T00:00:02Z'),
                        ('{store}-last','active',strftime('%Y-%m-%dT%H:%M:%fZ','now'));"
                ))
                .expect("three finished runs");
        }
        let stores = home.path().join(".cursor/projects/test/sdk-agent-store");
        fs::write(stores.join("expired/index.db-wal"), "").expect("the log a read creates");
        // 1970 and 2100-01-01, old and recent under any clock the test runs with.
        for (store, second) in [("expired", 0), ("kept", 4_102_444_800)] {
            fs::File::options()
                .write(true)
                .open(stores.join(store).join("index.db"))
                .expect("opens")
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(second))
                .expect("dates the store");
        }
        let source = source(&Roots::new(home.path().into(), |_| None, None));
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("test runtime")
            .block_on(async {
                let (sender, mut receiver) = tokio::sync::mpsc::channel(8);
                let cancel = CancellationToken::new();
                let ctx = SourceCtx::new(Box::default(), sender, cancel.clone())
                    .with_expiry(Some(1.try_into().expect("a valid expiry")));
                let task = tokio::spawn(async move { source.run(ctx).await });
                for run in ["kept-first", "kept-last"] {
                    let read = receiver.recv().await.expect("the source runs");
                    let body: serde_json::Value = serde_json::from_slice(&read.body).expect("run");
                    assert_eq!(body["run_id"], run);
                }
                tokio::time::timeout(POLL * 2, receiver.recv())
                    .await
                    .expect_err("the expired store and the idle agent are left out");
                cancel.cancel();
                task.await.expect("source joined").expect("read succeeded");
            });
    }

    #[test]
    fn an_unreadable_store_is_reported_on_its_second_failed_poll_in_a_row_then_hourly() {
        let home = tempfile::tempdir().expect("temporary SDK home");
        let dir = home
            .path()
            .join(".cursor/projects/test/sdk-agent-store/one");
        fs::create_dir_all(&dir).expect("store directory");
        let index = dir.join("index.db");
        fs::write(&index, "not a database").expect("unreadable index");
        let source = source(&Roots::new(home.path().into(), |_| None, None));
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("test runtime")
            .block_on(async {
                let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
                let cancel = CancellationToken::new();
                let ctx = SourceCtx::new(Box::default(), sender, cancel.clone());
                let task = tokio::spawn(async move { source.run(ctx).await });
                tokio::time::timeout(POLL / 2, receiver.recv())
                    .await
                    .expect_err("one failed poll reports nothing");

                fs::remove_file(&index).expect("index removed");
                create_index(&index)
                    .execute(
                        "INSERT INTO runs (run_id,finished_at) VALUES ('a','2026-01-01T00:00:02Z')",
                        [],
                    )
                    .expect("one finished run");
                let run = receiver.recv().await.expect("the next poll reads");
                assert!(run.body.starts_with(br#"{"run_id":"a""#));

                fs::write(&index, "not a database").expect("unreadable index");
                tokio::time::timeout(POLL + POLL / 2, receiver.recv())
                    .await
                    .expect_err("the good poll started the count again");
                let failure = receiver.recv().await.expect("the second failed poll");
                assert_eq!(failure.body.as_ref(), br#"{"read_error":"sdk_index"}"#);
                tokio::time::timeout(Duration::from_mins(59), receiver.recv())
                    .await
                    .expect_err("an outage is reported once an hour");
                let failure = receiver.recv().await.expect("the outage's second hour");
                assert_eq!(failure.body.as_ref(), br#"{"read_error":"sdk_index"}"#);
                cancel.cancel();
                task.await.expect("source joined").expect("read succeeded");
            });
    }

    #[test]
    fn a_late_finish_survives_restart_without_repeating_the_later_run() {
        let dir = tempfile::tempdir().expect("temporary SDK home");
        let path = dir.path().join("index.db");
        let writer = create_index(&path);
        writer
            .execute_batch(
                "INSERT INTO runs (run_id,status,resume) VALUES ('a','RUNNING','private');
                 INSERT INTO runs (run_id,status,finished_at,resume) VALUES
                    ('b','FINISHED','2026-01-01T00:00:02Z','private'),
                    ('c','FINISHED','2026-01-01T00:00:03Z','private');",
            )
            .expect("three concurrent runs");
        let stream = SDK.parse().expect("stream");
        let cancel = CancellationToken::new();
        let read = |after| read_batch(&path, after, &stream, None, &cancel).expect("read only");
        let first = read(Watermark::default());
        let names = |batch: &Batch| {
            batch
                .records
                .iter()
                .map(|record| {
                    let body: serde_json::Value =
                        serde_json::from_slice(&record.body).expect("run");
                    assert!(body.get("resume").is_none());
                    body["run_id"].as_str().expect("id").to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&first), ["b", "c"]);
        let Position::Database {
            watermark,
            partition,
        } = &first.records[0].position
        else {
            panic!("expected a database position");
        };
        assert_eq!(partition.as_ref(), Some(&super::partition(&path)));
        writer.execute("UPDATE runs SET status='FINISHED', finished_at='2026-01-01T00:00:04Z' WHERE run_id='a'", []).expect("late finish");
        // Only b was acknowledged. Both a and c still have to land.
        let resumed = read(serde_json::from_str(watermark).expect("resume key"));
        assert_eq!(names(&resumed), ["a", "c"]);
        assert_eq!(read(resumed.after).records, Vec::<Captured>::new());
        let late = read(first.after);
        assert_eq!(names(&late), ["a"]);
        let idle = read(late.after);
        assert_eq!(idle.records, Vec::<Captured>::new());

        writer
            .execute_batch(
                "INSERT INTO runs (run_id,status,finished_at,result) VALUES
                ('d','FINISHED','2026-01-01T00:00:05Z',X'626164'),
                ('e','FINISHED','2026-01-01T00:00:06Z','ok');",
            )
            .expect("one corrupt result followed by a valid one");
        let recovered = read(idle.after);
        let [bad, good] = recovered.records.as_slice() else {
            panic!("both records must land")
        };
        let body = |record: &Captured| {
            serde_json::from_slice::<serde_json::Value>(&record.body).expect("projection")
        };
        assert_eq!(body(bad)["invalid_row"], 4);
        assert_eq!(body(good)["result"], "ok");
        assert_eq!(read(recovered.after).records, Vec::<Captured>::new());
    }
}
