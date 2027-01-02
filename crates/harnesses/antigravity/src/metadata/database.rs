//! The summary and the conversation commit independently. Check the database and
//! WAL modification times too, so a late generator doesn't need another prompt.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use scry_pipeline::{
    AgentCursor, Captured, Position, Source, SourceCtx, SourceDescriptor, SourceError, async_trait,
};
use serde::{Deserialize, Serialize};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{STREAM, Snapshot, Workspace, generation, workspace};

const POLL: Duration = Duration::from_secs(15);
// Even escaped model names (at most 1024 bytes each) fit well below the 8 MiB record limit.
const CHUNK: usize = 256;

/// One CLI root, never the editor's or Gemini CLI's databases.
pub(crate) struct Database {
    root: PathBuf,
    descriptor: SourceDescriptor,
}

impl Database {
    /// Read-only source under the configured Antigravity CLI directory.
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            descriptor: SourceDescriptor {
                streams: Box::new([STREAM.parse().expect("valid stream")]),
            },
        }
    }

    // One checkpoint covers the entire summary index, including pending conversations.
    fn watermark(&self, ctx: &SourceCtx) -> Box<str> {
        let stream = &self.descriptor.streams[0];
        ctx.resume()
            .iter()
            .find_map(|position| match position {
                AgentCursor::Database(db) if db.stream == *stream && db.partition.is_none() => {
                    Some(db.watermark.clone())
                }
                _ => None,
            })
            .unwrap_or_default()
    }
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    // WAL can contain the newest completed generation, so never use immutable.
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_millis(500))?;
    Ok(db)
}

/// Summary and file state observed before opening the conversation.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(super) struct Revision {
    /// The CLI's modification timestamp, which can be shared by two edits.
    pub(super) summary: DateTime<Utc>,
    fields: u64,
    database: Option<SystemTime>,
    wal: Option<SystemTime>,
}

impl Revision {
    /// Whether the conversation changed since `cutoff`. The WAL doesn't count: a read of the
    /// database can create it.
    fn is_since(&self, cutoff: SystemTime) -> bool {
        let summary = SystemTime::from(self.summary);
        self.database
            .map_or(summary, |database| database.max(summary))
            >= cutoff
    }
}

// The index can commit a change with an earlier timestamp than the last poll.
// Resume only an identical set of observed revisions. A different hash (including
// a change to the hash implementation) costs one idempotent rescan.
#[derive(Default, Deserialize, Serialize)]
struct Checkpoint {
    fingerprint: u64,
    pending: BTreeSet<Uuid>,
}

#[derive(Default)]
struct Scan {
    revisions: BTreeMap<Uuid, Revision>,
    changed: Vec<Conversation>,
    fingerprint: u64,
}

struct Conversation {
    path: PathBuf,
    revision: Revision,
    snapshot: Snapshot,
}

fn read_modified_time(path: &Path) -> Option<SystemTime> {
    path.symlink_metadata().ok()?.modified().ok()
}

fn summary(
    row: &rusqlite::Row<'_>,
    observed_at: DateTime<Utc>,
) -> rusqlite::Result<Option<Snapshot>> {
    let session: String = row.get(1)?;
    let Ok(id) = session.parse::<Uuid>() else {
        return Ok(None);
    };
    let Ok(modified) = row.get::<_, String>(0)?.parse::<DateTime<Utc>>() else {
        return Ok(None);
    };
    if id.to_string() != session || modified.timestamp_nanos_opt().is_none() {
        return Ok(None);
    }
    let title = row.get::<_, Option<Box<str>>>(2)?;
    let workspace = match row.get::<_, Option<String>>(3) {
        Ok(None) => Workspace::Cleared,
        Ok(Some(text)) => match serde_json::from_str::<Option<Vec<String>>>(&text) {
            Ok(uris) => uris
                .as_deref()
                .and_then(workspace)
                .map_or(Workspace::Cleared, Workspace::Local),
            Err(_) => Workspace::Unreadable,
        },
        Err(_) => Workspace::Unreadable,
    };
    Ok(Some(Snapshot {
        conversation_id: id,
        modified,
        observed_at,
        title,
        workspace,
        generations: Vec::new(),
    }))
}

/// Rebuild the small index on each scan, opening only changed conversations.
/// A broken row cannot poison the next scan's position or clear a previous title.
fn scan_changes(
    root: &Path,
    previous: &BTreeMap<Uuid, Revision>,
    resume: Option<&Checkpoint>,
    now: DateTime<Utc>,
    cancel: &CancellationToken,
) -> rusqlite::Result<Scan> {
    let db = open(&root.join("conversation_summaries.db"))?;
    let mut query = db.prepare(
        "SELECT last_modified_time, conversation_id, title,
                CASE WHEN length(CAST(workspace_uris AS BLOB)) > 65536 THEN X'' ELSE workspace_uris END
         FROM conversation_summaries
         WHERE (length(CAST(title AS BLOB)) <= 65536 OR title IS NULL)
         ORDER BY conversation_id",
    )?;
    let folder = root.join("conversations");
    let mut rows = query.query([])?;
    let mut scan = Scan::default();
    while !cancel.is_cancelled() {
        let Some(row) = rows.next()? else { break };
        let Ok(Some(snapshot)) = summary(row, now) else {
            continue;
        };
        let id = snapshot.conversation_id;
        let path = folder.join(format!("{id}.db"));
        let mut fields = DefaultHasher::new();
        snapshot.title.hash(&mut fields);
        snapshot.workspace.hash(&mut fields);
        let revision = Revision {
            summary: snapshot.modified,
            fields: fields.finish(),
            database: read_modified_time(&path),
            wal: read_modified_time(&folder.join(format!("{id}.db-wal"))),
        };
        if revision.summary > now {
            continue;
        }
        scan.revisions.insert(id, revision);
        if previous.get(&id) == Some(&revision) {
            continue;
        }
        scan.changed.push(Conversation {
            path,
            revision,
            snapshot,
        });
    }
    let mut hasher = DefaultHasher::new();
    scan.revisions.hash(&mut hasher);
    scan.fingerprint = hasher.finish();
    if let Some(saved) = resume.filter(|saved| saved.fingerprint == scan.fingerprint) {
        scan.changed
            .retain(|c| saved.pending.contains(&c.snapshot.conversation_id));
    }
    Ok(scan)
}

fn is_transient(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(
            ErrorCode::DatabaseBusy
                | ErrorCode::DatabaseLocked
                | ErrorCode::SystemIoFailure
                | ErrorCode::CannotOpen
        )
    )
}

impl Conversation {
    async fn project(
        self,
        history: generation::History,
        stop: CancellationToken,
    ) -> Result<Projection, SourceError> {
        tokio::task::spawn_blocking(move || self.load_projection(history, &stop))
            .await
            .map_err(SourceError::new)?
    }

    fn read(
        &self,
        history: &mut generation::History,
        cancel: &CancellationToken,
    ) -> rusqlite::Result<Vec<super::Generation>> {
        if self.revision.database.is_none() {
            *history = generation::History::default();
            return Ok(Vec::new());
        }
        let mut db = open(&self.path)?;
        let transaction = db.transaction()?;
        transaction.query_row(
            "SELECT 1 FROM trajectory_meta WHERE cascade_id = ?1",
            [self.snapshot.conversation_id.to_string()],
            |_| Ok(()),
        )?;
        history.read(&transaction, self.revision, cancel)
    }

    fn load_projection(
        mut self,
        mut history: generation::History,
        cancel: &CancellationToken,
    ) -> Result<Projection, SourceError> {
        let mut should_retry = false;
        let generations = match self.read(&mut history, cancel) {
            Ok(rows) => rows,
            Err(error) => {
                should_retry = is_transient(&error);
                if !should_retry {
                    history = generation::History::default();
                }
                tracing::debug!(code = ?error.sqlite_error_code(), "cannot read Antigravity conversation; keeping summary only");
                Vec::new()
            }
        };
        let mut projection = Projection {
            history,
            should_retry,
            records: Vec::new(),
        };
        let mut remaining = generations.into_iter();
        while !cancel.is_cancelled() {
            self.snapshot
                .generations
                .extend(remaining.by_ref().take(CHUNK));
            projection
                .records
                .push(serde_json::to_vec(&self.snapshot).map_err(SourceError::new)?);
            if remaining.len() == 0 {
                break;
            }
            self.snapshot.generations.clear();
        }
        Ok(projection)
    }
}

struct Projection {
    history: generation::History,
    records: Vec<Vec<u8>>,
    should_retry: bool,
}

#[async_trait]
impl Source for Database {
    fn descriptor(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    async fn run(&self, ctx: SourceCtx) -> Result<(), SourceError> {
        let stream = &self.descriptor.streams[0];
        let mut watermark = self.watermark(&ctx);
        let mut resume: Option<Checkpoint> = serde_json::from_str(&watermark).ok();
        let mut previous = BTreeMap::new();
        let mut unavailable = BTreeMap::new();
        let mut histories = BTreeMap::new();
        let index = self.root.join("conversation_summaries.db");
        let mut ticks = tokio::time::interval(POLL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let cancel = ctx.cancellation();
        loop {
            tokio::select! {
                () = cancel.cancelled() => return Ok(()),
                _ = ticks.tick() => {}
            }
            // An index that can't be checked now is checked again on the next scan.
            if !tokio::fs::try_exists(&index).await.unwrap_or(false) {
                continue;
            }
            #[expect(
                clippy::disallowed_methods,
                reason = "stamp the live observation once before delivery and defer future-dated summaries"
            )]
            let now = DateTime::<Utc>::from(SystemTime::now());
            // Each blocking scan owns its path and a handle to the source's cancellation.
            let root = self.root.clone();
            let stop = cancel.clone();
            let (seen, saved, changed) = tokio::task::spawn_blocking(move || {
                let changed = scan_changes(&root, &previous, resume.as_ref(), now, &stop);
                (previous, resume, changed)
            })
            .await
            .map_err(SourceError::new)?;
            let Ok(mut scan) = changed else {
                // SQLite creates the index before the first schema transaction commits.
                tracing::debug!("Antigravity summary index unavailable; retrying on the next scan");
                previous = seen;
                resume = saved;
                continue;
            };
            if let Some(expiry) = ctx.expiry() {
                let cutoff = expiry.cutoff(now.into());
                scan.changed.retain(|c| c.revision.is_since(cutoff));
            }
            resume = None;
            previous = scan.revisions;
            histories.retain(|id, _| previous.contains_key(id));
            // Retry unreadable files first. They needn't repeat an unchanged
            // summary or hold back a healthy sibling's checkpoint.
            unavailable.retain(|id, _| previous.contains_key(id));
            scan.changed
                .sort_by_key(|c| unavailable.get(&c.snapshot.conversation_id) != Some(&c.revision));
            let mut checkpoint = Checkpoint {
                fingerprint: scan.fingerprint,
                pending: BTreeSet::new(),
            };
            let mut pending = scan.changed.into_iter();
            while let Some(conversation) = pending.next() {
                let id = conversation.snapshot.conversation_id;
                let revision = conversation.revision;
                let history = histories.remove(&id).unwrap_or_default();
                // A large conversation must also stop inside the blocking read.
                let projection = conversation.project(history, cancel.clone()).await?;
                if cancel.is_cancelled() {
                    return Ok(());
                }
                if projection.should_retry || projection.history.needs_reconciliation() {
                    previous.remove(&id);
                    checkpoint.pending.insert(id);
                }
                histories.insert(id, projection.history);
                if projection.should_retry {
                    if unavailable.insert(id, revision) == Some(revision) {
                        continue;
                    }
                } else {
                    unavailable.remove(&id);
                }
                let mut records = projection.records.into_iter();
                while let Some(body) = records.next() {
                    // Only the last delivery of a complete scan may advance the
                    // durable watermark. An interrupted scan can safely repeat.
                    if records.len() == 0 && pending.len() == 0 {
                        watermark = serde_json::to_string(&checkpoint)
                            .map_err(SourceError::new)?
                            .into();
                    }
                    // The spool owns each record; the source retains the stream and checkpoint.
                    let record = Captured {
                        stream: stream.clone(),
                        body: body.into(),
                        position: Position::Database {
                            partition: None,
                            watermark: watermark.clone(),
                        },
                        attributes: BTreeMap::new(),
                    };
                    tokio::select! {
                        () = cancel.cancelled() => return Ok(()),
                        emitted = ctx.emit(record) => emitted.map_err(SourceError::new)?,
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_reconciles_a_late_rename_and_retries_only_unavailable_files() {
        let root = tempfile::tempdir().expect("temporary directory");
        let index = Connection::open(root.path().join("conversation_summaries.db")).expect("index");
        let now = "2026-01-02T00:00:05Z".parse().expect("fixture time");
        let poll = |saved: Option<&Checkpoint>| {
            scan_changes(
                root.path(),
                &BTreeMap::new(),
                saved,
                now,
                &CancellationToken::new(),
            )
        };
        assert!(poll(None).is_err());
        index.execute_batch(
            "CREATE TABLE conversation_summaries (last_modified_time TEXT, conversation_id TEXT, title TEXT, workspace_uris TEXT);"
        ).expect("index initialized");
        let missing = Uuid::from_u128(1);
        for id in [missing, Uuid::from_u128(2)] {
            index.execute("INSERT INTO conversation_summaries VALUES ('2026-01-02T00:00:00Z', ?1, 'first', 'null')", [id.to_string()]).expect("summary");
        }
        let first = poll(None).expect("first scan");
        assert_eq!(first.changed.len(), 2);
        let mut saved = Checkpoint {
            fingerprint: first.fingerprint,
            pending: BTreeSet::from([missing]),
        };
        let resumed = poll(Some(&saved)).expect("retry");
        assert_eq!(resumed.changed.len(), 1);
        assert_eq!(resumed.changed[0].snapshot.conversation_id, missing);
        saved.pending.clear();
        assert!(poll(Some(&saved)).expect("unchanged").changed.is_empty());
        index.execute(
            "UPDATE conversation_summaries SET title = 'second', last_modified_time = '2026-01-02T00:00:04Z' WHERE conversation_id = ?1",
            [missing.to_string()],
        ).expect("rename committed after the scan");
        assert!(poll(Some(&saved)).expect("rename").changed.iter().any(|c| {
            c.snapshot.title.as_deref() == Some("second")
                && matches!(c.snapshot.workspace, Workspace::Cleared)
        }));
    }

    #[test]
    fn a_failed_check_of_the_index_is_retried_on_the_next_scan() {
        let home = tempfile::tempdir().expect("temporary directory");
        let root = home.path().join("antigravity-cli");
        // Checking a path under a file fails, where a missing folder only reads as absent.
        std::fs::write(&root, "").expect("a file in the folder's place");
        let source = Database::new(root.clone());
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
                tokio::time::sleep(POLL / 2).await;

                std::fs::remove_file(&root).expect("removes the file");
                std::fs::create_dir(&root).expect("creates the folder");
                Connection::open(root.join("conversation_summaries.db"))
                    .expect("index")
                    .execute_batch(
                        "CREATE TABLE conversation_summaries (last_modified_time TEXT, conversation_id TEXT, title TEXT, workspace_uris TEXT);
                         INSERT INTO conversation_summaries VALUES ('2026-01-01T00:00:00Z', '00000000-0000-4000-8000-000000000001', 'first', NULL);",
                    )
                    .expect("a summary");
                receiver.recv().await.expect("the source still runs");
                cancel.cancel();
                task.await.expect("source joined").expect("read succeeded");
            });
    }

    #[test]
    fn an_expired_conversation_is_not_read() {
        let root = tempfile::tempdir().expect("temporary directory");
        Connection::open(root.path().join("conversation_summaries.db"))
            .expect("index")
            .execute_batch(
                "CREATE TABLE conversation_summaries (last_modified_time TEXT, conversation_id TEXT, title TEXT, workspace_uris TEXT);
                 INSERT INTO conversation_summaries VALUES ('2026-01-01T00:00:00Z', '00000000-0000-4000-8000-000000000001', 'expired', NULL),
                   ('2026-01-01T00:00:00Z', '00000000-0000-4000-8000-000000000002', 'written just now', NULL);",
            )
            .expect("summaries");
        let folder = root.path().join("conversations");
        std::fs::create_dir(&folder).expect("conversation directory");
        std::fs::write(
            folder.join("00000000-0000-4000-8000-000000000001.db-wal"),
            "",
        )
        .expect("the log a read creates");
        let recent = folder.join("00000000-0000-4000-8000-000000000002.db");
        std::fs::write(&recent, "unreadable").expect("a conversation");
        // Recent under any clock the test runs with.
        let modified: DateTime<Utc> = "2100-01-01T00:00:00Z".parse().expect("a time");
        std::fs::File::options()
            .write(true)
            .open(&recent)
            .expect("opens")
            .set_modified(modified.into())
            .expect("a recent conversation");
        let source = Database::new(root.path().to_owned());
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
                let read = receiver.recv().await.expect("the source runs");
                let body: serde_json::Value = serde_json::from_slice(&read.body).expect("JSON");
                assert_eq!(body["title"], "written just now");
                tokio::time::timeout(POLL * 2, receiver.recv())
                    .await
                    .expect_err("the expired conversation is left out");
                cancel.cancel();
                task.await.expect("source joined").expect("read succeeded");
            });
    }

    #[test]
    fn late_generators_are_read_even_if_the_summary_did_not_change() {
        let root = tempfile::tempdir().expect("temporary directory");
        let index = Connection::open(root.path().join("conversation_summaries.db")).expect("index");
        index.execute_batch(
            "CREATE TABLE conversation_summaries (last_modified_time TEXT, conversation_id TEXT, title TEXT, workspace_uris TEXT);
             INSERT INTO conversation_summaries VALUES ('2026-01-01T00:00:00Z', CAST(X'FF' AS TEXT), NULL, NULL),
             ('2026-01-01T00:00:00Z', '00000000-0000-4000-8000-000000000001', X'FF', NULL),
             ('unknown', '00000000-0000-4000-8000-000000000002', NULL, NULL),
             ('2099-01-01T00:00:00Z', '00000000-0000-4000-8000-000000000003', NULL, NULL);",
        ).expect("invalid summaries");
        let id = Uuid::from_u128(4);
        index.execute("INSERT INTO conversation_summaries VALUES ('2026-01-02T00:00:00Z', ?1, NULL, '[\"file:///work/with%20spaces\"]')", [id.to_string()]).expect("summary");
        let folder = root.path().join("conversations");
        std::fs::create_dir(&folder).expect("conversation directory");
        let db = Connection::open(folder.join(format!("{id}.db"))).expect("conversation");
        db.execute_batch(
            "CREATE TABLE trajectory_meta (cascade_id TEXT);
             CREATE TABLE steps (idx INTEGER, step_type INTEGER, status INTEGER, metadata BLOB);
             CREATE TABLE gen_metadata (idx INTEGER, data BLOB);
             INSERT INTO gen_metadata VALUES (0, X'ff');",
        )
        .expect("truncated generator");
        db.execute("INSERT INTO trajectory_meta VALUES (?1)", [id.to_string()])
            .expect("identity");
        let cancel = CancellationToken::new();
        let now = "2026-01-02T00:00:05Z".parse().expect("fixture time");
        let poll = |seen: &BTreeMap<_, _>| {
            scan_changes(root.path(), seen, None, now, &cancel)
                .expect("scan")
                .changed
        };
        let mut batch = poll(&BTreeMap::new());
        assert_eq!(batch.len(), 1);
        let initial = batch.pop().expect("summary");
        let seen = BTreeMap::from([(id, initial.revision)]);
        assert!(
            initial
                .read(&mut generation::History::default(), &cancel)
                .expect("early read")
                .is_empty()
        );
        assert!(poll(&seen).is_empty());
        // A write to the WAL is independent of both the index and the main file.
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             INSERT INTO steps VALUES (1, 15, 3, X'0a0b0880f2d6ca061080e1eb173a0c0880f2d6ca061080cee4cd024a041828480c620474657374');
             INSERT INTO gen_metadata VALUES (1, X'12030102032204746573740a175a07080010809c9c399a010b67656d696e692d746573742a0670726f6d7074');"
        ).expect("completed generation with an unrelated prompt field");
        let updated = poll(&seen).pop().expect("changed conversation");
        let before = BTreeMap::from([(id, updated.revision)]);
        let bodies = updated
            .load_projection(generation::History::default(), &cancel)
            .expect("export");
        let body: serde_json::Value = serde_json::from_slice(&bodies.records[0]).expect("JSON");
        assert_eq!(
            body,
            serde_json::json!({
                "conversation_id": id, "modified": "2026-01-02T00:00:00Z",
                "observed_at": "2026-01-02T00:00:05Z",
                "title": null, "workspace": "/work/with spaces",
                "generations": [{"step_index":1,"start":"2026-01-01T00:00:00.050Z",
                    "end":"2026-01-01T00:00:00.700Z","ttft_ms":120,"output_reasoning":12,
                    "response_model":"gemini-test"}]
            })
        );

        // An unreadable field is not evidence of a cleared folder.
        index.execute("UPDATE conversation_summaries SET title = 'still readable', workspace_uris = 'broken' WHERE conversation_id = ?1", [id.to_string()]).expect("bad workspace");
        let broken = poll(&before).pop().expect("readability changed");
        let retry = BTreeMap::from([(id, broken.revision)]);
        let exported = broken
            .load_projection(generation::History::default(), &cancel)
            .expect("partial summary");
        let partial: serde_json::Value =
            serde_json::from_slice(&exported.records[0]).expect("JSON");
        assert!(partial.get("workspace").is_none());
        assert_eq!(partial["title"], "still readable");
        assert_eq!(partial["generations"], body["generations"]);
        index.execute("UPDATE conversation_summaries SET workspace_uris = '[]' WHERE conversation_id = ?1", [id.to_string()]).expect("explicit clear");
        let cleared = poll(&retry).pop().expect("workspace readable again");
        assert!(matches!(cleared.snapshot.workspace, Workspace::Cleared));
    }

    #[test]
    fn only_a_single_local_workspace_leaves_the_host() {
        for uris in [
            vec!["file:///one", "file:///two"],
            vec!["file://remote/work"],
            vec!["file:///one?query"],
            vec!["file:///one%00two"],
            vec!["https://example.org/work"],
            vec![],
        ] {
            assert_eq!(
                workspace(&uris.into_iter().map(String::from).collect::<Vec<_>>()),
                None
            );
        }
    }
}
