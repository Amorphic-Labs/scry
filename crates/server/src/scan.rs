//! The shared scan: one cursor per owner, a harness or a connector, and raw table. Each pass reads
//! the union of the owner's streams in the table once, maps every record with each normalizer that
//! reads its stream and, for a harness, indexes it by session, so every normalizer of an owner has
//! seen exactly the records up to the scan's cursor, and a harness's session index at least those.
//!
//! What a pass reads is decided by the pure functions of [`blocks`]; this module performs it
//! against the stores.

mod blocks;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::num::NonZeroU64;
use std::sync::Arc;

use scry_feature_sessions::ThreadCursor;
use scry_pipeline::{Connector, Harness, Normalizer, RawRecord};
use scry_schema::{CoreRow, ExtId, RawRef, RawTable, SessionId, StreamName, TableRows, TenantId};
use scry_store::server::purge::PurgeReach;
use scry_store::server::replay::{OwnerStart, RunningNormalizer};
use scry_store::{
    BlockRange, CursorKey, LiveCursorKey, LockedCursor, Plan, PlannedCursor, Postgres,
    RAW_READ_BUDGET_BYTES, RawRead, SourceTable, TableHeads, Written,
};
use tokio::sync::broadcast;
use tracing::{Span, debug, info_span};
use uuid::Uuid;

pub(crate) use self::blocks::PassBlocks;
use self::blocks::{first_half_last, planned_hi, shrunk_hi};
use crate::deletions::Deletions;
use crate::heads::CachedHeads;
use crate::live::{LiveEvent, NormalizerProgress, SessionChange, SessionPart};
use crate::normalize::{
    MappedRange, range_count_rows, run_off_workers, streams_by_table, writers_of,
};
use crate::pipeline::NormalizerInput;
use crate::repeat::{PassError, Progress};
use crate::replay::Readings;
use crate::{ServerError, Stores};

/// One cursor over one raw table and the normalizers that read the table through it: a
/// harness's or a connector's scan.
pub(crate) struct Scan {
    counters: crate::counter::Counters,
    /// The harness whose normalizers these are, whose ids place a record in its session and its
    /// session index, whose replaying sessions the pass leaves to the replay and whose version
    /// ranges say which versions are untested; `None` for a connector's.
    harness: Option<Arc<dyn Harness>>,
    /// Each normalizer that reads the table, in its owner's order.
    normalizers: Box<[Arc<dyn Normalizer>]>,
    key: LiveCursorKey,
    table: RawTable,
    /// Every stream of the table the normalizers read.
    streams: Box<[StreamName]>,
    live: broadcast::Sender<LiveEvent>,
    blocks: PassBlocks,
    /// The deleted sessions, none until [`Self::with_deletions`].
    deletions: Arc<Deletions>,
    /// The files written anew, none until [`Self::with_readings`].
    readings: Arc<Readings>,
}

impl Scan {
    /// `harness`'s scans, one per raw table its normalizers read, each passing over at most
    /// `blocks_max` blocks at once and sending its progress on `live`.
    pub(crate) fn for_harness(
        harness: &Arc<dyn Harness>,
        live: &broadcast::Sender<LiveEvent>,
        blocks_max: NonZeroU64,
    ) -> Vec<Self> {
        let normalizers: Vec<Arc<dyn Normalizer>> = harness
            .storage_normalizers()
            .into_iter()
            .map(Arc::from)
            .collect();
        Self::per_table(
            &ExtId::from(&harness.def().kind),
            Some(harness),
            &normalizers,
            live,
            blocks_max,
        )
    }

    /// `connector`'s scans, one per raw table its normalizers read, each passing over at most
    /// `blocks_max` blocks at once.
    pub(crate) fn for_connector(
        connector: &dyn Connector,
        live: &broadcast::Sender<LiveEvent>,
        blocks_max: NonZeroU64,
    ) -> Vec<Self> {
        let normalizers: Vec<Arc<dyn Normalizer>> =
            connector.normalizers().into_iter().map(Arc::from).collect();
        Self::for_connector_normalizers(connector.id(), &normalizers, live, blocks_max)
    }

    /// `connector`'s scans over its `normalizers`, one per raw table they read, as
    /// [`Self::for_connector`] builds them.
    pub(crate) fn for_connector_normalizers(
        connector: &ExtId,
        normalizers: &[Arc<dyn Normalizer>],
        live: &broadcast::Sender<LiveEvent>,
        blocks_max: NonZeroU64,
    ) -> Vec<Self> {
        Self::per_table(connector, None, normalizers, live, blocks_max)
    }

    /// `owner`'s scans, one per raw table its `normalizers` read, each with `harness`, `None` for
    /// a connector's, the normalizers that read the table and every stream of it they read.
    fn per_table(
        owner: &ExtId,
        harness: Option<&Arc<dyn Harness>>,
        normalizers: &[Arc<dyn Normalizer>],
        live: &broadcast::Sender<LiveEvent>,
        blocks_max: NonZeroU64,
    ) -> Vec<Self> {
        streams_by_table(normalizers)
            .into_iter()
            .map(|(table, streams)| Self {
                harness: harness.cloned(),
                normalizers: normalizers
                    .iter()
                    .filter(|normalizer| {
                        normalizer
                            .inputs()
                            .iter()
                            .any(|input| input.inventory.table() == table)
                    })
                    .cloned()
                    .collect(),
                key: LiveCursorKey::scan(owner.clone(), table),
                table,
                streams,
                live: live.clone(),
                blocks: PassBlocks::new(blocks_max),
                counters: crate::counter::Counters::default(),
                deletions: Arc::default(),
                readings: Arc::default(),
            })
            .collect()
    }

    /// The scan, storing no row of a session `deletions` lists.
    pub(crate) fn with_deletions(self, deletions: &Arc<Deletions>) -> Self {
        Self {
            deletions: Arc::clone(deletions),
            ..self
        }
    }

    /// The scan, telling `readings` the files' lines it passes.
    pub(crate) fn with_readings(self, readings: &Arc<Readings>) -> Self {
        Self {
            readings: Arc::clone(readings),
            ..self
        }
    }

    /// Join each tenant's stored copies before the scan advances.
    pub(crate) fn with_counters(self, counters: &crate::counter::Counters) -> Self {
        Self {
            counters: counters.clone(),
            ..self
        }
    }

    /// The cursor this scan runs.
    pub(crate) const fn key(&self) -> &CursorKey {
        self.key.key()
    }

    // The copy reader shares the stream's inventory and progress. Reporting
    // it again would add a second input and live event for the same records.
    fn reported_normalizers(&self) -> impl Iterator<Item = &dyn Normalizer> {
        self.normalizers
            .iter()
            .map(Arc::as_ref)
            .filter(|n| !n.reads_whole_stream())
    }

    /// Each reported normalizer's inputs in this scan's table, linked to this live cursor.
    pub(crate) fn normalizer_inputs(&self) -> impl Iterator<Item = NormalizerInput> + '_ {
        self.reported_normalizers()
            .map(|normalizer| NormalizerInput {
                id: normalizer.id().to_string().into_boxed_str(),
                version: normalizer.version(),
                table: self.table.as_str().into(),
                streams: normalizer
                    .inputs()
                    .iter()
                    .filter(|input| input.inventory.table() == self.table)
                    .map(|input| input.inventory.stream().to_string().into_boxed_str())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
                scan_consumer: self.key().consumer().into_owned().into_boxed_str(),
                scan_version: self.key().version(),
            })
    }

    /// The raw table this scan reads, with the streams it reads of it.
    pub(crate) fn input_streams(&self) -> impl Iterator<Item = (RawTable, StreamName)> {
        self.streams
            .iter()
            .map(|stream| (self.table, stream.clone()))
    }

    /// The scan's span.
    pub(crate) fn span(&self) -> Span {
        info_span!("scan", cursor = %self.key(), table = %self.table)
    }

    /// Normalizes the next range of at most the scan's `blocks_max` blocks, or reruns a saved
    /// plan exactly: lock, plan, read, map with every normalizer, leave out a connector's rows of
    /// purged sessions, index, existence check, insert per target table, count, finish. A failed
    /// insert fails the pass for every normalizer and the index, and the rerun inserts under the
    /// same tokens.
    pub(crate) async fn pass(
        &self,
        stores: &Stores,
        heads: &CachedHeads,
    ) -> Result<Progress, PassError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        let read = read_pass(
            stores,
            heads,
            &self.key,
            self.table,
            &self.streams,
            &self.blocks,
        )
        .await?;
        let Some(PassRead { plan, records }) = read else {
            return Ok(Progress::Idle);
        };
        let range = plan.range();
        self.readings
            .note(postgres, &records)
            .await
            .map_err(PassError::NoteLines)?;

        // A session purge keeps a connector's record that also names a session still stored, so a
        // connector's pass writes no row of a purged session from a record up to the block its
        // purge reached, as a connector replay stages none. The purge stores its reach under this
        // cursor's lock, so the read finds it.
        let tenants: BTreeSet<TenantId> = records.iter().map(|record| record.tenant_id).collect();
        let mut purge_reach = match &self.harness {
            Some(_) => PurgeReach::default(),
            None => fetch_purge_reach(postgres, self.table, plan.table_uuid(), &tenants).await?,
        };
        self.deletions.withhold(&mut purge_reach, tenants);
        let record_count = records.len();
        let (
            MappedRange {
                tables,
                counts,
                purged_writers,
                session_blocks,
            },
            copies,
        ) = self.map_records(records, purge_reach).await;

        // Index every record of the range before any row of it lands, a replaying session's
        // included: a replay and a purge find a session's records through the index whatever its
        // mark, and a run lists the sessions of every block whose rows a failed try landed.
        if let Some(session_blocks) = session_blocks {
            clickhouse
                .insert_session_blocks(&session_blocks, &plan)
                .await
                .map_err(PassError::InsertSessionBlocks)?;
            // The index names them from here on, so the purge the sweep queues finds them.
            self.deletions.note_returned(&session_blocks);
        }

        // A session a replay is rewriting gets its rows and counts from the replay alone, which
        // maps the records this pass skips once the pass releases the cursor. The marks are read
        // under the lock, after the replay waited out every pass that read them before it marked
        // the session.
        let replaying = self.read_replaying_sessions(postgres).await?;

        // The first message of each session's rows in the range, from which its open pages read
        // the transcript again.
        let transcripts = first_messages(&tables, &replaying);

        // Insert what isn't in core yet, each table under the plan's tokens for it, and learn
        // which records first wrote each row.
        let mapped: usize = tables.iter().map(|rows| rows.rows().len()).sum();
        let Written {
            row_count: written,
            first_writers,
        } = insert_tables(tables, purged_writers, |rows| async {
            let table = rows.table();
            clickhouse
                .insert_new_core(rows, &plan, &replaying)
                .await
                .map_err(|source| PassError::InsertCore { table, source })
        })
        .await?;

        // Count the range's records per normalizer and kind, in one insert under the plan's
        // token, before the plan is done.
        let versions = self.harness.as_ref().map(|harness| &harness.def().versions);
        let range_counts = range_count_rows(
            counts,
            &self.normalizers,
            versions,
            self.table,
            &first_writers,
            |normalizer| {
                let (normalizer, plan) = (normalizer.id().clone(), &plan);
                move |key| plan.range_count_id(&normalizer, key)
            },
        );
        let kind_count = range_counts.len();
        clickhouse
            .insert_range_counts(range_counts, &plan, &replaying)
            .await
            .map_err(PassError::InsertCounts)?;

        self.counters
            .join(postgres, copies, replaying)
            .await
            .map_err(PassError::JoinCopies)?;

        // Mark the plan done and report it, once per normalizer, which the live views follow.
        plan.finish()
            .await
            .map_err(PassError::Finish)?
            .release()
            .await
            .map_err(PassError::Release)?;
        debug!(
            lo = range.lo(),
            hi = range.hi(),
            read = record_count,
            written,
            existing = mapped - written,
            kinds = kind_count,
            "range normalized"
        );
        self.announce(range.hi(), transcripts);
        Ok(Progress::Advanced)
    }
}

impl Scan {
    /// The harness's sessions a replay is rewriting.
    async fn read_replaying_sessions(
        &self,
        postgres: &Postgres,
    ) -> Result<BTreeSet<(TenantId, SessionId)>, PassError> {
        let Some(harness) = &self.harness else {
            return Ok(BTreeSet::new());
        };
        postgres
            .read_replaying_sessions(&harness.def().kind)
            .await
            .map_err(PassError::ReadReplaying)
    }

    /// Drops the raw records on the blocking thread before the pass starts writing.
    async fn map_records(
        &self,
        records: Vec<RawRecord>,
        purge_reach: PurgeReach,
    ) -> (MappedRange, Vec<scry_schema::CallCopyRow>) {
        let counters = self.counters.clone();
        let (normalizers, harness) = (self.normalizers.clone(), self.harness.clone());
        run_off_workers(move || {
            let mapped =
                MappedRange::from_records(&normalizers, harness.as_deref(), &records, &purge_reach);
            let copies = counters.copies(&mapped.tables);
            (mapped, copies)
        })
        .await
    }

    /// Tells the live views that each normalizer is done up to `done_hi`, and which sessions'
    /// transcripts changed from which message, `transcripts`.
    fn announce(&self, done_hi: u64, transcripts: BTreeMap<(TenantId, SessionId), ThreadCursor>) {
        // No subscriber is fine: the events are only for live views.
        for normalizer in self.reported_normalizers() {
            let _ = self
                .live
                .send(LiveEvent::NormalizerProgress(NormalizerProgress {
                    normalizer: normalizer.id().to_string(),
                    raw_table: self.table.to_string(),
                    done_hi,
                }));
        }
        for ((tenant_id, session_id), first) in transcripts {
            let _ = self.live.send(LiveEvent::SessionChanged(SessionChange {
                tenant_id,
                session_id,
                part: SessionPart::Transcript {
                    from: first.before().to_string(),
                },
            }));
        }
    }
}

// Each table has independent tokens. Two at a time bounds the extra insert buffers per scan.
async fn insert_tables<F: Future<Output = Result<Written, PassError>> + Send>(
    tables: Vec<TableRows>,
    mut first_writers: BTreeSet<RawRef>,
    insert: impl Fn(TableRows) -> F + Send,
) -> Result<Written, PassError> {
    let mut row_count = 0;
    let mut count = |table, inserted: Written| {
        row_count += inserted.row_count;
        first_writers.extend(writers_of(table, inserted));
    };
    let mut inserts = tables
        .into_iter()
        .map(move |rows| (rows.table(), insert(rows)));
    while let Some((table, first)) = inserts.next() {
        let Some((other, second)) = inserts.next() else {
            count(table, first.await?);
            break;
        };
        // Even on error, finish both before releasing the cursor lock to a retry or replay.
        let (first, second) = tokio::join!(first, second);
        count(table, first?);
        count(other, second?);
    }
    Ok(Written {
        row_count,
        first_writers,
    })
}

/// The first message in thread order of each session `tables` hold message rows of, except the
/// `replaying` sessions, whose rows the pass leaves to their replay.
fn first_messages(
    tables: &[TableRows],
    replaying: &BTreeSet<(TenantId, SessionId)>,
) -> BTreeMap<(TenantId, SessionId), ThreadCursor> {
    let mut first: BTreeMap<(TenantId, SessionId), ThreadCursor> = BTreeMap::new();
    let messages = tables
        .iter()
        .flat_map(TableRows::rows)
        .filter_map(|row| match row {
            CoreRow::Message(message) => Some(message),
            _ => None,
        });
    for message in messages {
        let session = (message.header.tenant_id, message.session_id);
        if replaying.contains(&session) {
            continue;
        }
        let place = ThreadCursor::from(message.as_ref());
        first
            .entry(session)
            .and_modify(|first| *first = (*first).min(place))
            .or_insert(place);
    }
    first
}

/// How far each of `tenants` had its session purges reach in `table` at `table_uuid`.
async fn fetch_purge_reach(
    postgres: &Postgres,
    table: RawTable,
    table_uuid: Uuid,
    tenants: &BTreeSet<TenantId>,
) -> Result<PurgeReach, PassError> {
    let mut purge_reach = PurgeReach::default();
    for &tenant in tenants {
        let reach = postgres
            .read_purge_reach(tenant, table, table_uuid)
            .await
            .map_err(PassError::ReadPurgeReach)?;
        purge_reach.merge(reach);
    }
    Ok(purge_reach)
}

/// What a start compares and creates for the scans of each of `harnesses` and `connectors`
/// ([`Postgres::start_scans`](scry_store::Postgres::start_scans)): its normalizers' running
/// versions and streams, and the head in `heads` of each raw table they read. Fails when the database has no
/// such table.
pub(crate) fn owner_starts(
    harnesses: &[Arc<dyn Harness>],
    connectors: &[Box<dyn Connector>],
    heads: &TableHeads,
) -> Result<Vec<OwnerStart>, ServerError> {
    let owned = harnesses.iter().map(|harness| {
        (
            ExtId::from(&harness.def().kind),
            harness.storage_normalizers(),
        )
    });
    let connected = connectors
        .iter()
        .map(|connector| (connector.id().clone(), connector.normalizers()));
    owned
        .chain(connected)
        .map(|(owner, normalizers)| {
            let heads = streams_by_table(&normalizers)
                .into_keys()
                .map(|table| {
                    let head = heads
                        .get(SourceTable::Raw(table))
                        .ok_or(ServerError::MissingRawTable(table))?;
                    Ok((table, head))
                })
                .collect::<Result<_, _>>()?;
            Ok(OwnerStart {
                owner,
                normalizers: running_normalizers(&normalizers),
                heads,
            })
        })
        .collect()
}

/// `normalizers` at their running versions, with the streams each reads.
pub(crate) fn running_normalizers(normalizers: &[Box<dyn Normalizer>]) -> Vec<RunningNormalizer> {
    normalizers
        .iter()
        .map(|normalizer| RunningNormalizer {
            normalizer: normalizer.id().clone(),
            version: normalizer.version(),
            streams: normalizer
                .inputs()
                .iter()
                .map(|input| (input.inventory.table(), input.inventory.stream().clone()))
                .collect(),
        })
        .collect()
}

/// A pass's plan, its cursor locked, and the records of its range.
pub(crate) struct PassRead {
    pub(crate) plan: PlannedCursor,
    /// In block order.
    pub(crate) records: Vec<RawRecord>,
}

/// Locks `key`, a scan's cursor over `table`,
/// reruns its saved plan or plans the next range of as many blocks as `blocks` says, and reads
/// the range's records of `streams` within the read budget ([`read_fitting`]), unless the heads
/// prove it holds none. A plan whose read had to halve shrinks to the part read, before anything
/// of it is inserted. `None`, having released the lock, when the table has nothing past the
/// cursor.
pub(crate) async fn read_pass(
    stores: &Stores,
    heads: &CachedHeads,
    key: &LiveCursorKey,
    table: RawTable,
    streams: &[StreamName],
    blocks: &PassBlocks,
) -> Result<Option<PassRead>, PassError> {
    let Some(plan) = plan_pass(stores, heads, key, blocks.count()).await? else {
        return Ok(None);
    };
    if heads
        .is_proven_empty(table, plan.table_uuid(), plan.range(), streams)
        .await
    {
        return Ok(Some(PassRead {
            plan,
            records: Vec::new(),
        }));
    }
    let read = read_fitting(
        plan.range(),
        blocks,
        RAW_READ_BUDGET_BYTES,
        |range, budget_bytes| {
            stores
                .clickhouse
                .read_raw(table, range, streams, &|_| true, budget_bytes)
        },
    )
    .await
    .map_err(PassError::ReadRaw)?;
    // Shrinking is safe: nothing of the plan has been inserted, and a rerun's read halves the
    // same range the same way.
    let plan = match shrunk_hi(plan.range(), read.range) {
        Some(hi) => plan.shrink(hi).await.map_err(PassError::ShrinkPlan)?,
        None => plan,
    };
    Ok(Some(PassRead {
        plan,
        records: read.records,
    }))
}

/// A read that fitted the read budget: the range it read, `range` or a first part of it, and
/// the records it kept, or what a secret purge's find kept of them.
pub(crate) struct FittedRead<R = RawRecord> {
    pub(crate) range: BlockRange,
    /// In block order, for records.
    pub(crate) records: Vec<R>,
}

/// Reads `range` with `read`, which reads a range within the budget it is given, `budget_bytes`,
/// and gives `None` for a read that streamed more, halving the range to its first half
/// ([`first_half_last`]) and reading again until a read fits; a single block always does. Each
/// halving halves `blocks`, and a read of under a quarter of the budget, with no halving before
/// it, doubles it up to its max unless it only shrinks ([`PassBlocks::new_shrinking`]). The live
/// pass, a replay's range reads, and a secret purge's tag check and find all read this way.
pub(crate) async fn read_fitting<R, E, F>(
    range: BlockRange,
    blocks: &PassBlocks,
    budget_bytes: usize,
    mut read: impl FnMut(BlockRange, usize) -> F,
) -> Result<FittedRead<R>, E>
where
    F: Future<Output = Result<Option<RawRead<R>>, E>>,
{
    let mut range = range;
    let mut halved = false;
    loop {
        let Some(RawRead {
            records,
            streamed_bytes,
        }) = read(range, budget_bytes).await?
        else {
            blocks.halve(range);
            range = BlockRange::new(range.lo(), first_half_last(range))
                .expect("the first half of a range starts at its first block");
            halved = true;
            continue;
        };
        // A read that halved keeps the halved count, the size that last fitted.
        if !halved {
            blocks.grow_after(streamed_bytes, budget_bytes);
        }
        return Ok(FittedRead { range, records });
    }
}

/// Returns `None` without locking if the shared read found `key` caught up. Otherwise locks it
/// to rerun a saved plan or plan at most `blocks` blocks ([`planned_hi`]), releasing the lock
/// and returning `None` if the cursor is already there.
async fn plan_pass(
    stores: &Stores,
    heads: &CachedHeads,
    key: &LiveCursorKey,
    blocks: NonZeroU64,
) -> Result<Option<PlannedCursor>, PassError> {
    let Some(head) = heads.read_for(stores, key.key()).await? else {
        return Ok(None);
    };
    let locked = stores
        .postgres
        .lock_live_cursor(key.clone(), head.uuid)
        .await
        .map_err(PassError::LockCursor)?;
    let idle = match locked {
        LockedCursor::Planned(plan) => return Ok(Some(plan)),
        LockedCursor::Idle(idle) => idle,
    };
    let Some(hi) = planned_hi(idle.done_hi(), head.block_max, blocks) else {
        idle.release().await.map_err(PassError::Release)?;
        heads.note_caught_up(key.key(), head).await;
        return Ok(None);
    };
    // A live cursor ignores the backfill cap.
    let planned = idle
        .plan(hi, NonZeroU64::MIN)
        .await
        .map_err(PassError::PlanRange)?;
    match planned {
        Plan::Planned(plan) => Ok(Some(plan)),
        Plan::UpToDate(idle) => {
            idle.release().await.map_err(PassError::Release)?;
            heads.note_caught_up(key.key(), head).await;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use scry_schema::{EventId, MessageRole, MessageRow, NormalizerId, RowHeader};

    use super::*;
    use crate::fixtures::SessionEnds;

    #[tokio::test(start_paused = true)]
    async fn a_failed_insert_waits_for_its_peer_before_the_scan_retries() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::Duration;

        let tables = (1..=3)
            .flat_map(|id| TableRows::group([message(1, 1, id, None, 0)]))
            .collect();
        let started = AtomicUsize::new(0);
        let is_peer_done = AtomicBool::new(false);
        let result = insert_tables(tables, BTreeSet::new(), |_| async {
            if started.fetch_add(1, Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
                assert_eq!(started.load(Ordering::Relaxed), 2, "the writes overlap");
                return Err(PassError::MissingTable);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            is_peer_done.store(true, Ordering::Relaxed);
            Ok(Written::default())
        })
        .await;
        assert!(matches!(result, Err(PassError::MissingTable)));
        assert_eq!(
            started.load(Ordering::Relaxed),
            2,
            "no new inserts after the failed pair"
        );
        assert!(
            is_peer_done.load(Ordering::Relaxed),
            "the peer finished before the error returned"
        );
    }

    /// A message of `tenant`'s `session`, `id`, at `offset` in its file (none for an OTel prompt)
    /// and `second` past a fixed minute.
    fn message(tenant: u128, session: u8, id: u8, offset: Option<u64>, second: u32) -> CoreRow {
        let at: DateTime<Utc> = "2026-11-12T00:00:00Z".parse().expect("a time");
        CoreRow::Message(Box::new(MessageRow {
            header: RowHeader {
                tenant_id: TenantId::from_uuid(Uuid::from_u128(tenant)),
                event_id: EventId::from_bytes([id; 16]),
                ts: at + chrono::TimeDelta::seconds(second.into()),
                host: None,
                stream: "synthetic.transcript".parse().expect("a valid stream"),
                harness_version: None,
                normalizer_version: 1,
                raw_ref: RawRef {
                    table: RawTable::Logs,
                    block: 1,
                    offset: 0,
                },
                attributes: BTreeMap::new(),
            },
            session_id: SessionId::from_bytes([session; 16]),
            turn_id: None,
            native_id: format!("m-{id}").parse().expect("a valid native id"),
            parent_event_id: None,
            role: MessageRole::User,
            is_injected: None,
            claude_code_is_sidechain: None,
            claude_code_is_api_error: None,
            claude_code_agent_id: None,
            source_offset: offset,
            llm_call_id: None,
            withheld: None,
        }))
    }

    #[test]
    fn a_pass_reads_each_sessions_transcript_from_its_first_message_in_thread_order() {
        let tables = TableRows::group([
            message(1, 1, 3, Some(300), 0),
            message(1, 1, 2, Some(200), 9),
            // An OTel prompt has no offset, so it sorts after every line of the file.
            message(1, 1, 1, None, 0),
            message(1, 2, 4, None, 5),
            message(1, 2, 5, None, 1),
            // Another tenant's session of the same id is its own, and a replaying one is left out.
            message(2, 1, 6, Some(900), 0),
            message(1, 3, 7, Some(1), 0),
        ]);
        let replaying = BTreeSet::from([(
            TenantId::from_uuid(Uuid::from_u128(1)),
            SessionId::from_bytes([3; 16]),
        )]);
        let first: Vec<(u128, u8, u8)> = first_messages(&tables, &replaying)
            .into_iter()
            .map(|((tenant, session), first)| {
                (
                    tenant.as_uuid().as_u128(),
                    session.as_bytes()[0],
                    first.id.as_bytes()[0],
                )
            })
            .collect();
        assert_eq!(first, [(1, 1, 2), (1, 2, 5), (2, 1, 6)]);
    }

    fn table_normalizers() -> [Arc<dyn Normalizer>; 2] {
        let stream = |name: &str| -> StreamName { name.parse().expect("a valid stream") };
        let id = |name: &str| -> NormalizerId { name.parse().expect("a valid id") };
        let mut both = SessionEnds::new(id("test.both"), stream("synthetic.x"));
        both.version = 7;
        both.inputs.push(SessionEnds::input(
            id("test.both"),
            RawTable::Traces,
            stream("synthetic.y"),
        ));
        let mut logs = SessionEnds::new(id("test.logs"), stream("synthetic.z"));
        logs.version = 3;
        logs.inputs.push(SessionEnds::input(
            id("test.logs"),
            RawTable::Logs,
            stream("synthetic.x"),
        ));
        [Arc::new(both), Arc::new(logs)]
    }

    #[test]
    fn keeping_copies_adds_no_second_input_or_progress_event() {
        let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
        let (live, mut events) = broadcast::channel(64);
        let scans = Scan::for_harness(&harness, &live, NonZeroU64::MIN);
        let scan = scans
            .iter()
            .find(|s| s.table == RawTable::Logs)
            .expect("a log scan");
        assert!(scan.normalizers.iter().any(|n| n.reads_whole_stream()));
        let expected: Vec<_> = harness
            .normalizers()
            .iter()
            .filter(|n| {
                n.inputs()
                    .iter()
                    .any(|i| i.inventory.table() == RawTable::Logs)
            })
            .map(|n| n.id().to_string())
            .collect();
        let inputs: Vec<_> = scan
            .normalizer_inputs()
            .map(|i| i.id.into_string())
            .collect();
        assert_eq!(inputs, expected);
        scan.announce(17, BTreeMap::new());
        let mut progress = Vec::new();
        while let Ok(LiveEvent::NormalizerProgress(p)) = events.try_recv() {
            progress.push(p.normalizer);
        }
        assert_eq!(progress, expected);
    }

    #[test]
    fn a_scan_announces_each_readers_progress_then_the_changed_transcript() {
        let (live, mut events) = broadcast::channel(4);
        let owner = "test-replay".parse().expect("a valid id");
        let scans = Scan::per_table(&owner, None, &table_normalizers(), &live, NonZeroU64::MIN);
        let scan = scans
            .iter()
            .find(|scan| scan.table == RawTable::Logs)
            .expect("a log scan");
        let tables = TableRows::group([message(1, 2, 3, Some(40), 0)]);
        let transcripts = first_messages(&tables, &BTreeSet::new());
        let from = transcripts
            .values()
            .next()
            .expect("one message")
            .before()
            .to_string();
        scan.announce(17, transcripts);

        for normalizer in ["test.both", "test.logs"] {
            assert_eq!(
                events.try_recv().expect("progress"),
                LiveEvent::NormalizerProgress(NormalizerProgress {
                    normalizer: normalizer.to_owned(),
                    raw_table: "raw_otel_logs".to_owned(),
                    done_hi: 17,
                })
            );
        }
        assert_eq!(
            events.try_recv().expect("transcript change"),
            LiveEvent::SessionChanged(SessionChange {
                tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
                session_id: SessionId::from_bytes([2; 16]),
                part: SessionPart::Transcript { from },
            })
        );
        assert!(events.is_empty());
    }

    // A table's scan reads it with every normalizer of that table and no other, and every
    // stream of it they read, once.
    #[test]
    fn a_harness_scans_each_raw_table_once_with_the_normalizers_that_read_it() {
        let normalizers = table_normalizers();
        let owner: ExtId = "test-replay".parse().expect("a valid id");
        let (live, _) = broadcast::channel(1);

        let scans = Scan::per_table(&owner, None, &normalizers, &live, NonZeroU64::MIN);
        let tables: Vec<(RawTable, Vec<&str>, Vec<&str>)> = scans
            .iter()
            .map(|scan| {
                let ids = scan.normalizers.iter().map(|n| n.id().as_str()).collect();
                let streams = scan.streams.iter().map(StreamName::as_str).collect();
                (scan.table, ids, streams)
            })
            .collect();
        assert_eq!(
            tables,
            [
                (
                    RawTable::Logs,
                    vec!["test.both", "test.logs"],
                    vec!["synthetic.x", "synthetic.z"]
                ),
                (RawTable::Traces, vec!["test.both"], vec!["synthetic.y"]),
            ]
        );
    }

    #[test]
    fn declared_inputs_keep_each_reader_and_link_to_the_shared_harness_scan() {
        let normalizers = table_normalizers();
        let owner: ExtId = "test-replay".parse().expect("a valid id");
        let (live, _) = broadcast::channel(1);
        let scans = Scan::per_table(&owner, None, &normalizers, &live, NonZeroU64::MIN);
        let inputs: Vec<_> = scans.iter().flat_map(Scan::normalizer_inputs).collect();
        assert_eq!(
            inputs,
            [
                NormalizerInput {
                    id: "test.both".into(),
                    version: 7,
                    table: "raw_otel_logs".into(),
                    streams: ["synthetic.x".into()].into(),
                    scan_consumer: "test-replay/scan".into(),
                    scan_version: None,
                },
                NormalizerInput {
                    id: "test.logs".into(),
                    version: 3,
                    table: "raw_otel_logs".into(),
                    streams: ["synthetic.x".into(), "synthetic.z".into()].into(),
                    scan_consumer: "test-replay/scan".into(),
                    scan_version: None,
                },
                NormalizerInput {
                    id: "test.both".into(),
                    version: 7,
                    table: "raw_otel_traces".into(),
                    streams: ["synthetic.y".into()].into(),
                    scan_consumer: "test-replay/scan".into(),
                    scan_version: None,
                },
            ]
        );
    }

    #[test]
    fn connector_inputs_keep_the_normalizer_version_and_link_to_the_shared_connector_scan() {
        let normalizers = table_normalizers();
        let owner: ExtId = "test.connector".parse().expect("a valid id");
        let (live, _) = broadcast::channel(1);
        let scans =
            Scan::for_connector_normalizers(&owner, &normalizers[..1], &live, NonZeroU64::MIN);
        let inputs: Vec<_> = scans.iter().flat_map(Scan::normalizer_inputs).collect();
        assert_eq!(inputs.len(), 2);
        assert_eq!(inputs[0].table.as_ref(), "raw_otel_logs");
        assert_eq!(
            inputs[0].streams.as_ref(),
            [Box::<str>::from("synthetic.x")]
        );
        assert_eq!(inputs[1].table.as_ref(), "raw_otel_traces");
        assert_eq!(
            inputs[1].streams.as_ref(),
            [Box::<str>::from("synthetic.y")]
        );
        for input in inputs {
            assert_eq!(input.id.as_ref(), "test.both");
            assert_eq!(input.version, 7);
            assert_eq!(input.scan_consumer.as_ref(), "test.connector/scan");
            assert_eq!(input.scan_version, None);
        }
    }
}
