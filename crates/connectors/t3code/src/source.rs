//! The `t3code.state` source: polls T3 Code's state database, `statev2.sqlite`, strictly read
//! only, and emits each thread whose events moved past the watermark.
//!
//! The database belongs to the running T3 Code, which writes it in WAL mode, so the source opens
//! it read-only (no `immutable`, which would skip the WAL's newer pages), reads in short
//! transactions and never writes. It reads only these tables and columns, and from a `payload_json`
//! only the paths named here, so message content and credentials never leave the file:
//!
//! - `orchestration_v2_projection_metadata`: `last_sequence` of `thread-projections`, the highest
//!   event the thread tables hold.
//! - `orchestration_events`: `sequence` and `stream_id` of version 2 thread events, and the
//!   `event_id` of each event a watermark names.
//! - `orchestration_v2_projection_threads`: the thread's columns but `project_id` and
//!   `default_provider`, and its payload's `createdBy`, `creationSource`, `modelSelection.model`,
//!   `branch`, `worktreePath`, `lineage`, `pinnedAt`, `settledOverride`, `settledAt`,
//!   `snoozedUntil` and each `pullRequests` entry's `url`, `repository`, `number`,
//!   `snapshot.title`, `source` and `linkedAt`.
//! - `orchestration_v2_projection_provider_threads`: `provider_thread_id`, `thread_id`, `driver`
//!   and the payload's `nativeThreadRef.nativeId`.
//! - `orchestration_v2_projection_subagents`: `child_thread_id`, `origin`, `driver` and the
//!   payload's `nativeTaskRef.nativeId`.
//! - `orchestration_v2_projection_messages`: the thread's first message's `senderThreadId`.
//!
//! Table and key names are T3 Code's at v0.1.7-nightly.20261103.4138 (78 migrations), under
//! `apps/server/src/persistence/Migrations/`; `tests/fixtures/state-schema.sql` holds the tables
//! and columns. A read fails when a table or column is gone, or when a JSON key read here that T3
//! Code's schema requires is missing, so a rename upstream fails every poll rather than reading
//! nulls. A key that may hold null must still be present: the thread payload's `createdBy`,
//! `creationSource`, `modelSelection.model`, `branch`, `worktreePath` and `lineage`'s
//! `parentThreadId`, `relationshipToParent` and `rootThreadId`; a pull request's `snapshot` and
//! the snapshot's `title`; and a provider thread's `nativeThreadRef` and a subagent's
//! `nativeTaskRef`, each ref's `nativeId` too. A pull request's `url`, `repository`, `number`,
//! `source` and `linkedAt` never hold null, so a missing one fails as a null does. The other keys
//! may be missing and read as null: `lineage.sideChat`, `pinnedAt`, `snoozedUntil` and
//! `senderThreadId` are optional, and T3 Code reads a missing `settledOverride` or `settledAt` as
//! null (`orchestrationV2.ts:478-483`).

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::ParseIntError;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};
use scry_pipeline::{
    Captured, DatabaseCursor, Position, Source, SourceCtx, SourceDescriptor, SourceError,
    async_trait,
};
use scry_schema::StreamName;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::thread::{ProviderThread, PullRequest, RelatedThread, Subagent, Thread, ThreadRecord};

/// How long a read waits on a lock T3 Code holds before it fails, to be tried again next poll.
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);

/// The most events one poll reads past the watermark, so a read after a long stop stays short.
const EVENTS_PER_POLL: i64 = 50_000;

/// The most threads one read transaction snapshots, so no read holds back T3 Code's WAL
/// checkpoints for long.
const THREADS_PER_TRANSACTION: usize = 128;

/// A position in T3 Code's event log: a sequence and the `event_id` of the event there, which
/// tells this log from one T3 Code restarted, whose sequences repeat with other events. Written
/// `<sequence>:<event_id>`, or `<sequence>` alone where no event has the sequence, as at 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Watermark {
    pub(crate) sequence: i64,
    pub(crate) event_id: Option<Box<str>>,
}

impl fmt::Display for Watermark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.event_id {
            Some(event_id) => write!(f, "{}:{event_id}", self.sequence),
            None => write!(f, "{}", self.sequence),
        }
    }
}

impl FromStr for Watermark {
    type Err = ParseIntError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (sequence, event_id) = match text.split_once(':') {
            Some((sequence, event_id)) => (sequence, Some(event_id.into())),
            None => (text, None),
        };
        Ok(Self {
            sequence: sequence.parse()?,
            event_id,
        })
    }
}

/// Polls T3 Code's state database at `path` every `every`, emitting each changed thread on
/// `t3code.state`.
pub(crate) struct StateSource {
    path: PathBuf,
    every: Duration,
    stream: StreamName,
    descriptor: SourceDescriptor,
}

impl StateSource {
    pub(crate) fn new(path: PathBuf, every: Duration, stream: StreamName) -> Self {
        Self {
            path,
            every,
            descriptor: SourceDescriptor {
                streams: Box::new([stream.clone()]),
            },
            stream,
        }
    }

    /// The acknowledged watermark; `None` to read every thread, as on a first start. A watermark
    /// of 0 is the first start's too: only threads without events have it, and the event range
    /// above 0 is the whole log.
    fn resumed_watermark(&self, ctx: &SourceCtx) -> Option<Watermark> {
        ctx.resume().iter().find_map(|cursor| match cursor {
            scry_pipeline::AgentCursor::Database(DatabaseCursor {
                stream,
                watermark,
                partition: None,
            }) if *stream == self.stream => watermark
                .parse::<Watermark>()
                .ok()
                .filter(|watermark| watermark.sequence > 0),
            _ => None,
        })
    }
}

#[async_trait]
impl Source for StateSource {
    fn descriptor(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    async fn run(&self, ctx: SourceCtx) -> Result<(), SourceError> {
        let mut after = self.resumed_watermark(&ctx);
        // What each thread's last emitted record held, so a thread whose events changed nothing
        // read here (most events only move `updatedAt`) emits nothing.
        let mut emitted: HashMap<Box<str>, u64> = HashMap::new();
        // The previous poll's failure, so a failure that persists warns once.
        let mut failure: Option<rusqlite::Error> = None;
        let mut ticks = tokio::time::interval(self.every);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = ctx.cancellation().cancelled() => return Ok(()),
                _ = ticks.tick() => {}
            }
            if !tokio::fs::try_exists(&self.path).await.unwrap_or(false) {
                continue;
            }
            let path = self.path.clone();
            let cancel = ctx.cancellation().clone();
            let read_after = after.clone();
            let read = tokio::task::spawn_blocking(move || {
                read_threads(&path, read_after.as_ref(), &cancel)
            });
            // A stop doesn't wait for the read: it ends at its next chunk and emits nothing.
            let poll = tokio::select! {
                () = ctx.cancellation().cancelled() => return Ok(()),
                joined = read => joined.map_err(SourceError::new)?,
            };
            let poll = match poll {
                Ok(Some(poll)) => {
                    failure = None;
                    poll
                }
                Ok(None) => return Ok(()),
                // A locked or changed database waits for the next poll. A table or key T3 Code
                // renamed fails every poll, until the module follows it: it warns on the first
                // and logs each repeat at debug.
                Err(error) => {
                    if failure.as_ref() == Some(&error) {
                        debug!(
                            error = &error as &dyn std::error::Error,
                            "cannot read T3 Code's state"
                        );
                    } else {
                        warn!(
                            error = &error as &dyn std::error::Error,
                            "cannot read T3 Code's state"
                        );
                    }
                    failure = Some(error);
                    continue;
                }
            };
            // A full read after a restarted log emits every thread again, at its new watermark.
            if poll.is_full_read {
                emitted.clear();
            }
            for record in poll.records {
                let content = content_hash(&record);
                if emitted.get(&record.thread.id) == Some(&content) {
                    continue;
                }
                let watermark = Watermark {
                    sequence: record.sequence,
                    event_id: record.event_id.clone(),
                };
                let captured = Captured {
                    stream: self.stream.clone(),
                    body: serde_json::to_vec(&record)
                        .expect("a thread record serializes")
                        .into(),
                    position: Position::Database {
                        partition: None,
                        watermark: watermark.to_string().into(),
                    },
                    attributes: BTreeMap::new(),
                };
                if ctx.emit(captured).await.is_err() {
                    return Ok(());
                }
                emitted.insert(record.thread.id, content);
            }
            after = Some(poll.watermark);
        }
    }
}

/// What a record says beside its watermark and `updatedAt`, which every event moves.
fn content_hash(record: &ThreadRecord) -> u64 {
    let mut content = record.clone();
    content.sequence = 0;
    content.thread.updated_at = "".into();
    let mut hasher = DefaultHasher::new();
    serde_json::to_vec(&content)
        .expect("a thread record serializes")
        .hash(&mut hasher);
    hasher.finish()
}

/// The threads one poll read, in watermark order, and the watermark the next poll reads after.
#[derive(Debug)]
pub(crate) struct ThreadPoll {
    pub(crate) records: Vec<ThreadRecord>,
    pub(crate) watermark: Watermark,
    /// Whether the poll read every thread, as on a first start: the watermark may then be below
    /// the one it was asked to read after.
    pub(crate) is_full_read: bool,
}

/// Reads the threads with an event after watermark `after`, up to the thread tables' last applied
/// event and at most `EVENTS_PER_POLL` events past `after`. Reads every thread (`is_full_read`)
/// when `after` is `None`, lies above that event, or names another event than the log holds at
/// its sequence; a watermark whose event the log no longer holds reads on after it. `None` when
/// `cancel` fires between thread chunks.
pub(crate) fn read_threads(
    path: &Path,
    after: Option<&Watermark>,
    cancel: &CancellationToken,
) -> rusqlite::Result<Option<ThreadPoll>> {
    // Each poll opens the file anew, so no handle stays on T3 Code's file between polls and a
    // file T3 Code replaced, such as a restored backup, is read as it is now.
    let mut connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.pragma_update(None, "query_only", true)?;

    let transaction = connection.transaction()?;
    let Some(projected) = transaction
        .query_row(
            "SELECT last_sequence FROM orchestration_v2_projection_metadata \
             WHERE projection_name = 'thread-projections'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
    else {
        return Ok(Some(ThreadPoll {
            records: Vec::new(),
            watermark: after.cloned().unwrap_or_default(),
            is_full_read: false,
        }));
    };
    // T3 Code restarts its log when it restores a backup (`serviceLauncher.ts:312-335`) or the
    // file is recreated, and the new log's sequences, below the watermark or past it, belong to
    // other events. One log never reuses a sequence (`AUTOINCREMENT`), so a watermark whose event
    // compaction deleted (`ProjectionMaintenance.ts`) is still this log's, and only another event
    // at its sequence, or a log that ends below it, is a restarted one. A restarted log whose own
    // event at that sequence was compacted too reads as the same log.
    let same_log_after = match after {
        Some(after) if after.sequence <= projected => {
            let held = read_event_id(&transaction, after.sequence)?;
            (held.is_none() || held == after.event_id).then_some(after.sequence)
        }
        _ => None,
    };
    let (thread_ids, sequence, is_full_read) = if let Some(after_sequence) = same_log_after {
        let sequence = projected.min(after_sequence.saturating_add(EVENTS_PER_POLL));
        let mut statement = transaction.prepare(
            "SELECT DISTINCT stream_id FROM orchestration_events \
             WHERE application_event_version = 2 AND sequence > ?1 AND sequence <= ?2 \
                AND aggregate_kind = 'thread'",
        )?;
        let ids = statement
            .query_map(params![after_sequence, sequence], |row| {
                row.get::<_, Box<str>>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        (ids, sequence, false)
    } else {
        // A first start, or a restarted log.
        let mut statement =
            transaction.prepare("SELECT thread_id FROM orchestration_v2_projection_threads")?;
        let ids = statement
            .query_map([], |row| row.get::<_, Box<str>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        (ids, projected, true)
    };
    let watermark = Watermark {
        sequence,
        event_id: read_event_id(&transaction, sequence)?,
    };
    transaction.finish()?;

    let mut records = Vec::with_capacity(thread_ids.len());
    for chunk in thread_ids.chunks(THREADS_PER_TRANSACTION) {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let transaction = connection.transaction()?;
        for id in chunk {
            if let Some(record) = read_thread(&transaction, id, sequence)? {
                records.push(record);
            }
        }
        transaction.finish()?;
    }
    // Each event belongs to one thread, so only threads without events share a watermark.
    records.sort_by(|a, b| (a.sequence, &a.thread.id).cmp(&(b.sequence, &b.thread.id)));
    Ok(Some(ThreadPoll {
        records,
        watermark,
        is_full_read,
    }))
}

/// The `event_id` of the event at `sequence`; `None` where the log holds none.
fn read_event_id(
    transaction: &Transaction<'_>,
    sequence: i64,
) -> rusqlite::Result<Option<Box<str>>> {
    transaction
        .prepare_cached("SELECT event_id FROM orchestration_events WHERE sequence = ?1")?
        .query_row([sequence], |row| row.get(0))
        .optional()
}

/// Thread `id` as of now, with its latest event at or below `last_sequence`; `None` for a thread
/// the thread table no longer holds.
fn read_thread(
    transaction: &Transaction<'_>,
    id: &str,
    last_sequence: i64,
) -> rusqlite::Result<Option<ThreadRecord>> {
    let Some(thread) = read_thread_row(transaction, id)? else {
        return Ok(None);
    };
    let (sequence, event_id) = transaction
        .prepare_cached(
            "SELECT sequence, event_id FROM orchestration_events \
             WHERE aggregate_kind = 'thread' AND stream_id = ?1 AND sequence <= ?2 \
             ORDER BY sequence DESC LIMIT 1",
        )?
        .query_row(params![id, last_sequence], |row| {
            Ok((row.get(0)?, Some(row.get(1)?)))
        })
        .optional()?
        .unwrap_or((0, None));
    let subagent = transaction
        .prepare_cached(
            "SELECT origin, coalesce(driver, provider), \
                json_extract(payload_json, '$.nativeTaskRef.nativeId'), \
                CASE json_type(payload_json, '$.nativeTaskRef') WHEN 'object' \
                    THEN json_type(payload_json, '$.nativeTaskRef.nativeId') \
                    ELSE json_type(payload_json, '$.nativeTaskRef') \
                END AS \"$.nativeTaskRef\" \
             FROM orchestration_v2_projection_subagents WHERE child_thread_id = ?1 \
             ORDER BY subagent_id LIMIT 1",
        )?
        .query_row([id], |row| {
            // A subagent's task ref is required, even when null, and a ref's `nativeId` too
            // (`orchestrationV2.ts:147, 896`).
            row.get::<_, Box<str>>(3)?;
            Ok(Subagent {
                origin: row.get(0)?,
                driver: row.get(1)?,
                native_task_id: row.get(2)?,
            })
        })
        .optional()?;
    let sender_id = transaction
        .prepare_cached(
            "SELECT json_extract(payload_json, '$.senderThreadId') \
             FROM orchestration_v2_projection_messages WHERE thread_id = ?1 \
             ORDER BY created_at, message_id LIMIT 1",
        )?
        .query_row([id], |row| row.get::<_, Option<Box<str>>>(0))
        .optional()?
        .flatten();
    let parent = match &thread.parent_thread_id {
        Some(parent) => read_related_thread(transaction, parent)?,
        None => None,
    };
    let sender = match sender_id {
        Some(sender) => read_related_thread(transaction, &sender)?,
        None => None,
    };
    Ok(Some(ThreadRecord {
        sequence,
        event_id,
        provider_threads: read_provider_threads(transaction, id)?,
        pull_requests: read_pull_requests(transaction, id)?,
        thread,
        subagent,
        parent,
        sender,
    }))
}

/// Thread `id`'s own columns and payload fields; `None` for a thread the thread table no longer
/// holds.
fn read_thread_row(transaction: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<Thread>> {
    transaction
        .prepare_cached(
            "SELECT title, provider_instance_id, runtime_mode, interaction_mode, created_at, \
                updated_at, archived_at, deleted_at, \
                json_extract(payload_json, '$.createdBy'), \
                json_extract(payload_json, '$.creationSource'), \
                json_extract(payload_json, '$.modelSelection.model'), \
                json_extract(payload_json, '$.branch'), \
                json_extract(payload_json, '$.worktreePath'), \
                json_extract(payload_json, '$.lineage.parentThreadId'), \
                json_extract(payload_json, '$.lineage.relationshipToParent'), \
                json_extract(payload_json, '$.lineage.rootThreadId'), \
                json_extract(payload_json, '$.lineage.sideChat'), \
                json_extract(payload_json, '$.pinnedAt'), \
                json_extract(payload_json, '$.settledOverride'), \
                json_extract(payload_json, '$.settledAt'), \
                json_extract(payload_json, '$.snoozedUntil'), \
                json_type(payload_json, '$.createdBy') AS \"$.createdBy\", \
                json_type(payload_json, '$.creationSource') AS \"$.creationSource\", \
                json_type(payload_json, '$.modelSelection.model') AS \"$.modelSelection.model\", \
                json_type(payload_json, '$.branch') AS \"$.branch\", \
                json_type(payload_json, '$.worktreePath') AS \"$.worktreePath\", \
                json_type(payload_json, '$.lineage.parentThreadId') \
                    AS \"$.lineage.parentThreadId\", \
                json_type(payload_json, '$.lineage.relationshipToParent') \
                    AS \"$.lineage.relationshipToParent\", \
                json_type(payload_json, '$.lineage.rootThreadId') AS \"$.lineage.rootThreadId\" \
             FROM orchestration_v2_projection_threads WHERE thread_id = ?1",
        )?
        .query_row([id], |row| {
            // `json_extract` reads a missing key as null, so each key read above that T3 Code's
            // schema requires, even when null (`orchestrationV2.ts:104-107, 154-159, 445-517`),
            // must have a JSON type: a key T3 Code renamed fails the read. Those types are the
            // columns aliased by their JSON path.
            for index in 0..row.as_ref().column_count() {
                if row.as_ref().column_name(index)?.starts_with("$.") {
                    row.get::<_, Box<str>>(index)?;
                }
            }
            Ok(Thread {
                id: id.into(),
                title: row.get(0)?,
                provider_instance_id: row.get(1)?,
                runtime_mode: row.get(2)?,
                interaction_mode: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
                archived_at: row.get(6)?,
                deleted_at: row.get(7)?,
                created_by: row.get(8)?,
                creation_source: row.get(9)?,
                model: row.get(10)?,
                branch: row.get(11)?,
                worktree_path: row.get(12)?,
                parent_thread_id: row.get(13)?,
                relationship_to_parent: row.get(14)?,
                root_thread_id: row.get(15)?,
                side_chat: row.get(16)?,
                pinned_at: row.get(17)?,
                settled_override: row.get(18)?,
                settled_at: row.get(19)?,
                snoozed_until: row.get(20)?,
            })
        })
        .optional()
}

/// Thread `id`'s active provider thread and every provider thread it ran on; `None` when the
/// thread table no longer holds it.
fn read_related_thread(
    transaction: &Transaction<'_>,
    id: &str,
) -> rusqlite::Result<Option<RelatedThread>> {
    let Some(active_provider_thread_id) = transaction
        .prepare_cached(
            "SELECT active_provider_thread_id FROM orchestration_v2_projection_threads \
             WHERE thread_id = ?1",
        )?
        .query_row([id], |row| row.get::<_, Option<Box<str>>>(0))
        .optional()?
    else {
        return Ok(None);
    };
    Ok(Some(RelatedThread {
        id: id.into(),
        active_provider_thread_id,
        provider_threads: read_provider_threads(transaction, id)?,
    }))
}

/// The provider threads thread `id` ran on, by id.
fn read_provider_threads(
    transaction: &Transaction<'_>,
    id: &str,
) -> rusqlite::Result<Vec<ProviderThread>> {
    transaction
        .prepare_cached(
            "SELECT provider_thread_id, coalesce(driver, provider), \
                json_extract(payload_json, '$.nativeThreadRef.nativeId'), \
                CASE json_type(payload_json, '$.nativeThreadRef') WHEN 'object' \
                    THEN json_type(payload_json, '$.nativeThreadRef.nativeId') \
                    ELSE json_type(payload_json, '$.nativeThreadRef') \
                END AS \"$.nativeThreadRef\" \
             FROM orchestration_v2_projection_provider_threads WHERE thread_id = ?1 \
             ORDER BY provider_thread_id",
        )?
        .query_map([id], |row| {
            // A provider thread's native ref is required, even when null, and a ref's `nativeId`
            // too (`orchestrationV2.ts:147, 1081`).
            row.get::<_, Box<str>>(3)?;
            Ok(ProviderThread {
                id: row.get(0)?,
                driver: row.get(1)?,
                native_id: row.get(2)?,
            })
        })?
        .collect()
}

/// The pull requests linked to thread `id`.
fn read_pull_requests(
    transaction: &Transaction<'_>,
    id: &str,
) -> rusqlite::Result<Vec<PullRequest>> {
    transaction
        .prepare_cached(
            "SELECT json_extract(value, '$.url'), json_extract(value, '$.repository'), \
                json_extract(value, '$.number'), json_extract(value, '$.snapshot.title'), \
                json_extract(value, '$.source'), json_extract(value, '$.linkedAt'), \
                CASE json_type(value, '$.snapshot') WHEN 'object' \
                    THEN json_type(value, '$.snapshot.title') ELSE json_type(value, '$.snapshot') \
                END AS \"$.pullRequests[].snapshot\" \
             FROM orchestration_v2_projection_threads, \
                json_each(orchestration_v2_projection_threads.payload_json, '$.pullRequests') \
             WHERE thread_id = ?1",
        )?
        .query_map([id], |row| {
            // A pull request's snapshot is required, even when null, and a snapshot's title too
            // (`threadPullRequest.ts:38-41, 113`); every other key read here holds a value, so a
            // missing one fails as a null would.
            row.get::<_, Box<str>>(6)?;
            Ok(PullRequest {
                url: row.get(0)?,
                repository: row.get(1)?,
                number: row.get(2)?,
                title: row.get(3)?,
                source: row.get(4)?,
                linked_at: row.get(5)?,
            })
        })?
        .collect()
}
