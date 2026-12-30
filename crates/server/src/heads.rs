//! The source tables' heads that every cursor plans against, read once for all the loops.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use rustc_hash::FxHashSet;
use scry_schema::{RawTable, StreamName};
use scry_store::{
    BlockRange, ClickHouse, ClickHouseError, CoveredBlocks, CursorKey, CursorRow, Postgres,
    SourceTable, TableHead, TableHeads,
};
use tokio::sync::{Mutex, Notify, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{Instrument as _, Span, debug};
use uuid::Uuid;

use crate::Stores;
use crate::repeat::PassError;

// The collector acknowledges its queue before inserting into ClickHouse. Give the
// last batch a second chance before the regular poll, without polling faster at idle.
const DELIVERY_DELAY: Duration = Duration::from_millis(75);
const RECHECK_DELAY: Duration = Duration::from_millis(200);

/// With no new block and no delivery for [`QUIET_AFTER`] times `max_age`, a snapshot serves
/// [`QUIET_AGE`] times `max_age`: only rows that reach the collector past the agent then wait
/// longer, such as the collector's own metrics. It also does while no live feed is open, so each
/// pass takes the records of several seconds and writes them as one insert of each table.
const QUIET_AFTER: u32 = 3;
const QUIET_AGE: u32 = 5;

/// All loops share the latest [`TableHeads`] until the snapshot reaches `max_age`, longer while
/// nothing arrives, or a delivery expires it.
#[derive(Debug)]
pub(crate) struct CachedHeads {
    max_age: Duration,
    /// The streams of each raw table whose newest blocks every read tracks.
    tracked_streams: BTreeMap<RawTable, Box<[StreamName]>>,
    /// The loops sharing this read. A cursor outside this set always takes its lock.
    cursors: Arc<[CursorKey]>,
    /// The number of open live feeds.
    open_feeds: watch::Receiver<usize>,
    snapshot: Mutex<Option<Snapshot>>,
    /// A scan may check these while it holds a Postgres connection. Never block that
    /// check on a snapshot waiting for a connection of its own.
    stream_blocks: Mutex<BTreeMap<RawTable, StreamBlocks>>,
}

/// The table heads at one read and the cursors caught up to them.
#[derive(Debug)]
struct Snapshot {
    poll_started: Instant,
    needs_refresh: bool,
    /// When the heads last moved, or a delivery that will move them came.
    changed_at: Instant,
    heads: TableHeads,
    idle: Option<FxHashSet<CursorKey>>,
}

impl Snapshot {
    /// Whether it still serves a caller that arrived at `requested`.
    fn serves(&self, requested: Instant, max_age: Duration, is_watched: bool) -> bool {
        let is_quiet =
            requested.duration_since(self.changed_at) >= max_age.saturating_mul(QUIET_AFTER);
        let age_max = max_age.saturating_mul(if is_quiet || !is_watched {
            QUIET_AGE
        } else {
            1
        });
        requested.duration_since(self.poll_started) < age_max
    }
}

/// The monotonic clock used only to age shared reads.
#[expect(
    clippy::disallowed_methods,
    reason = "no row depends on the cache clock"
)]
fn poll_time() -> Instant {
    Instant::now()
}

/// A saved plan always runs, even if a deletion lowered the table's head. A backfill stops
/// where its live cursor started, regardless of later inserts.
fn is_caught_up(cursor: &CursorRow, head: TableHead) -> bool {
    cursor.table_uuid() == head.uuid
        && cursor.landed_hi() == cursor.done_hi()
        && cursor.done_hi() >= cursor.stop_hi().or(head.block_max).unwrap_or_default()
}

/// A failed read leaves every cursor to check under its lock, as for a missing row.
async fn read_idle_cursors(
    postgres: &Postgres,
    keys: &[CursorKey],
    heads: &TableHeads,
) -> FxHashSet<CursorKey> {
    match postgres.cursors(keys).await {
        Ok(rows) => rows
            .iter()
            .filter(|row| {
                heads
                    .get(row.key().table())
                    .is_some_and(|head| is_caught_up(row, head))
            })
            // Keep only each matching key, borrowed from a row the poll otherwise discards.
            .map(|row| row.key().clone())
            .collect(),
        Err(err) => {
            debug!(error = &err as &dyn Error, "cursor positions read failed");
            FxHashSet::default()
        }
    }
}

/// The newest block of each tracked stream in one raw table, known for every covered block. A
/// stream with no row in those blocks is absent.
type StreamBlocks = CoveredBlocks<BTreeMap<StreamName, u64>>;

/// Extends `blocks` with `streams`' newest blocks of `table` up to `head`'s, read only above the
/// covered ones, so an idle poll sends no query.
async fn refresh(
    blocks: &mut StreamBlocks,
    clickhouse: &ClickHouse,
    table: RawTable,
    head: TableHead,
    streams: &[StreamName],
) {
    let Some(new) = blocks.uncovered(head) else {
        return;
    };
    // A failure keeps the earlier map, still true up to its covered blocks, so the heads still
    // serve every loop and the next read retries only these blocks.
    match clickhouse.read_newest_blocks(table, new, streams).await {
        Ok(newest) => {
            blocks.cover(new, |known| known.extend(newest));
        }
        Err(err) => {
            debug!(table = %table, error = &err as &dyn Error, "stream blocks read failed");
        }
    }
}

impl CachedHeads {
    /// Share heads for up to `max_age`, or [`QUIET_AGE`] times it while nothing arrives, or until
    /// a delivery. Zero reads them on every call.
    /// Each read also tracks the newest block of each (raw table, stream) of `tracked_streams`.
    pub(crate) fn new(
        max_age: Duration,
        tracked_streams: impl IntoIterator<Item = (RawTable, StreamName)>,
    ) -> Self {
        let mut tables: BTreeMap<RawTable, BTreeSet<StreamName>> = BTreeMap::new();
        for (table, stream) in tracked_streams {
            tables.entry(table).or_default().insert(stream);
        }
        Self {
            max_age,
            cursors: Arc::default(),
            open_feeds: watch::Sender::new(1).subscribe(),
            tracked_streams: tables
                .into_iter()
                .map(|(table, streams)| (table, streams.into_iter().collect()))
                .collect(),
            snapshot: Mutex::default(),
            stream_blocks: Mutex::default(),
        }
    }

    /// While none of `open_feeds` is open, also share heads for [`QUIET_AGE`] times `max_age` and
    /// past deliveries. Without this, one counts as open.
    pub(crate) fn with_open_feeds(mut self, open_feeds: watch::Receiver<usize>) -> Self {
        self.open_feeds = open_feeds;
        self
    }

    /// Share a single read of the loops' cursor positions per snapshot.
    pub(crate) fn with_cursors(mut self, keys: Arc<[CursorKey]>) -> Self {
        self.cursors = keys;
        self
    }

    /// Wake idle log scans after a delivery while a live feed is open, and when one opens.
    /// Recheck once during a longer poll interval without postponing its deadline. Regular
    /// polling covers lost signals.
    pub(crate) fn watch_deliveries(
        self: Arc<Self>,
        delivery_notice: Arc<Notify>,
        tracker: &TaskTracker,
        cancel: CancellationToken,
    ) -> watch::Receiver<()> {
        let (wake, changes) = watch::channel(());
        tracker.spawn(
            async move {
                cancel
                    .run_until_cancelled(self.wake_after_deliveries(&delivery_notice, &wake))
                    .await;
            }
            .instrument(Span::current()),
        );
        changes
    }

    async fn wake_after_deliveries(&self, notice: &Notify, wake: &watch::Sender<()>) {
        self.delivered_to_a_feed(notice).await;
        loop {
            // Notify retains one permit for deliveries during the delay.
            tokio::time::sleep(DELIVERY_DELAY).await;
            self.wake_log_scans(wake).await;

            // A new delivery's first read doubles as the previous batch's recheck.
            if self.max_age > RECHECK_DELAY {
                if tokio::time::timeout(RECHECK_DELAY, notice.notified())
                    .await
                    .is_ok()
                    && self.is_watched()
                {
                    continue;
                }
                self.wake_log_scans(wake).await;
            }
            self.delivered_to_a_feed(notice).await;
        }
    }

    /// Waits for a delivery while a live feed is open, else for a feed to open, whose page then
    /// catches up with every delivery before it.
    async fn delivered_to_a_feed(&self, notice: &Notify) {
        while self.is_watched() {
            notice.notified().await;
            if self.is_watched() {
                return;
            }
        }
        let mut open_feeds = self.open_feeds.clone();
        // An error means the server that counts the feeds is stopping.
        let _ = open_feeds.wait_for(|&open| open > 0).await;
    }

    fn is_watched(&self) -> bool {
        *self.open_feeds.borrow() > 0
    }

    async fn wake_log_scans(&self, wake: &watch::Sender<()>) {
        if let Some(snapshot) = self.snapshot.lock().await.as_mut() {
            snapshot.needs_refresh = true;
            snapshot.changed_at = poll_time();
        }
        wake.send_replace(());
    }

    /// The head to check under the cursor lock, or `None` if this snapshot already saw the cursor
    /// caught up. Only the locked path plans or advances a range.
    pub(crate) async fn read_for(
        &self,
        stores: &Stores,
        key: &CursorKey,
    ) -> Result<Option<TableHead>, PassError> {
        // Keep the two reads together. Otherwise a slow positions read can return an old
        // table UUID after another loop has already reopened the cursors for its replacement.
        let requested = poll_time();
        let mut latest = self.snapshot.lock().await;
        let snapshot = self
            .read_snapshot(&mut latest, &stores.clickhouse, requested)
            .await
            .map_err(PassError::ReadHeads)?;
        let head = snapshot
            .heads
            .get(key.table())
            .ok_or(PassError::MissingTable)?;
        if self.cursors.is_empty() || self.max_age.is_zero() {
            return Ok(Some(head));
        }
        let idle = if let Some(idle) = &snapshot.idle {
            idle
        } else {
            let idle = read_idle_cursors(&stores.postgres, &self.cursors, &snapshot.heads).await;
            snapshot.idle.insert(idle)
        };
        let caught_up = idle.contains(key);
        drop(latest);
        Ok((!caught_up).then_some(head))
    }

    /// Notes that `key`, checked under its lock, has nothing up to `head`, so its loop leaves the
    /// lock alone for as long as heads with that one are shared.
    pub(crate) async fn note_caught_up(&self, key: &CursorKey, head: TableHead) {
        if let Some(snapshot) = self.snapshot.lock().await.as_mut()
            && snapshot.heads.get(key.table()) == Some(head)
            && let Some(idle) = &mut snapshot.idle
        {
            idle.insert(key.clone());
        }
    }

    /// Reads a table head for tests that exercise the ClickHouse snapshot without a cursor.
    #[cfg(test)]
    pub(crate) async fn read(
        &self,
        clickhouse: &ClickHouse,
        table: SourceTable,
    ) -> Result<Option<TableHead>, ClickHouseError> {
        let requested = poll_time();
        let mut latest = self.snapshot.lock().await;
        Ok(self
            .read_snapshot(&mut latest, clickhouse, requested)
            .await?
            .heads
            .get(table))
    }

    /// Judge age when the caller arrived, so callers waiting on the same slow read share it
    /// even when it takes longer than a poll. A fresh read also refreshes the tracked
    /// streams' newest blocks. Only a failed read of the heads fails the poll. A failed
    /// refresh of stream blocks leaves the earlier ones in place.
    async fn read_snapshot<'a>(
        &self,
        latest: &'a mut Option<Snapshot>,
        clickhouse: &ClickHouse,
        requested: Instant,
    ) -> Result<&'a mut Snapshot, ClickHouseError> {
        // A delivery refresh must not extend the cache lifetime past the poll
        // that would have fetched new heads without the early wake.
        let poll_started = if let Some(snapshot) = latest
            .as_ref()
            .filter(|snapshot| snapshot.serves(requested, self.max_age, self.is_watched()))
        {
            if !snapshot.needs_refresh {
                return Ok(latest.as_mut().expect("the snapshot is fresh"));
            }
            snapshot.poll_started
        } else {
            poll_time()
        };
        let heads = clickhouse.read_heads().await?;
        let changed_at = latest
            .as_ref()
            .filter(|snapshot| snapshot.heads == heads)
            .map_or_else(poll_time, |snapshot| snapshot.changed_at);
        let mut stream_blocks = self.stream_blocks.lock().await;
        for (&raw, streams) in &self.tracked_streams {
            // Taken out, so a table the heads no longer show, or show with no active part, leaves
            // nothing to skip by.
            let known = stream_blocks.remove(&raw);
            let Some(head) = heads
                .get(SourceTable::Raw(raw))
                .filter(|head| head.block_max.is_some())
            else {
                continue;
            };
            let mut blocks = known.unwrap_or_else(|| StreamBlocks::new(head.uuid));
            refresh(&mut blocks, clickhouse, raw, head, streams).await;
            stream_blocks.insert(raw, blocks);
        }
        drop(stream_blocks);
        Ok(latest.insert(Snapshot {
            poll_started,
            needs_refresh: false,
            changed_at,
            heads,
            idle: None,
        }))
    }

    /// Whether the latest read proves that `range` of `table`, as the table `uuid` names, holds
    /// no row of `streams`; false whenever it can't tell, as for a stream it doesn't track.
    pub(crate) async fn is_proven_empty(
        &self,
        table: RawTable,
        uuid: Uuid,
        range: BlockRange,
        streams: &[StreamName],
    ) -> bool {
        let Some(tracked) = self.tracked_streams.get(&table) else {
            return false;
        };
        if !streams.iter().all(|stream| tracked.contains(stream)) {
            return false;
        }
        let stream_blocks = self.stream_blocks.lock().await;
        stream_blocks.get(&table).is_some_and(|blocks| {
            blocks.covers(uuid, range)
                && streams.iter().all(|stream| {
                    blocks
                        .known()
                        .get(stream)
                        .is_none_or(|&newest| newest < range.lo())
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn expect_wake(changes: &mut watch::Receiver<()>, within: Duration) {
        tokio::time::timeout(within, changes.changed())
            .await
            .expect("wake before the deadline")
            .expect("watcher running");
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_keeps_one_recheck_after_its_last_wake() {
        let heads = Arc::new(CachedHeads::new(Duration::from_secs(1), []));
        let notice = Arc::new(Notify::new());
        let tracker = TaskTracker::new();
        let cancel = CancellationToken::new();
        let mut changes = heads.watch_deliveries(Arc::clone(&notice), &tracker, cancel.clone());

        notice.notify_one();
        expect_wake(&mut changes, Duration::from_millis(100)).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        for _ in 0..10 {
            notice.notify_one();
        }
        // A later notice joins the burst without postponing its first wake.
        tokio::time::sleep(Duration::from_millis(50)).await;
        notice.notify_one();
        expect_wake(&mut changes, Duration::from_millis(50)).await;

        // The last notice may still be in the collector. The burst gets one more
        // prompt read, not one per notice, before the quiet-period recheck.
        expect_wake(&mut changes, Duration::from_millis(100)).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !changes.has_changed().expect("watcher running"),
            "no stale recheck"
        );
        expect_wake(&mut changes, Duration::from_millis(100)).await;

        // A notice 50 ms before a scan's poll still gets its full delivery delay.
        tokio::time::sleep(Duration::from_millis(750)).await;
        notice.notify_one();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!changes.has_changed().expect("no synthetic poll"));
        expect_wake(&mut changes, Duration::from_millis(40)).await;
        expect_wake(&mut changes, Duration::from_millis(250)).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(
            !changes.has_changed().expect("watcher running"),
            "no further wakes"
        );
        cancel.cancel();
        tracker.close();
        tracker.wait().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_final_delivery_gets_one_recheck_only_when_the_poll_would_be_slower() {
        let tracker = TaskTracker::new();
        let stop = CancellationToken::new();
        for poll in [
            Duration::from_secs(1),
            Duration::from_millis(200),
            Duration::from_millis(100),
        ] {
            let notice = Arc::new(Notify::new());
            let heads = Arc::new(CachedHeads::new(poll, []));
            let mut changes =
                heads.watch_deliveries(Arc::clone(&notice), &tracker, stop.child_token());
            notice.notify_one();
            expect_wake(&mut changes, Duration::from_millis(100)).await;
            if poll == Duration::from_secs(1) {
                expect_wake(&mut changes, Duration::from_millis(250)).await;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(
                !changes.has_changed().expect("watcher running"),
                "idle after delivery"
            );
        }
        stop.cancel();
        tracker.close();
        tracker.wait().await;
    }

    #[test]
    fn only_a_finished_range_of_the_same_table_can_skip_the_cursor_lock() {
        let key = CursorKey::Scan {
            owner: "synthetic".parse().expect("valid"),
            table: RawTable::Logs,
        };
        let cursor = CursorRow::live_for_test(key.clone(), 3);
        let saved = CursorRow::live_with_plan_for_test(key, 3, 4);
        let head = TableHead {
            uuid: cursor.table_uuid(),
            block_min: Some(1),
            block_max: Some(3),
        };
        assert!(is_caught_up(&cursor, head));
        assert!(!is_caught_up(&saved, head));
        assert!(!is_caught_up(
            &cursor,
            TableHead {
                block_max: Some(4),
                ..head
            }
        ));
        let empty = TableHead {
            block_min: None,
            block_max: None,
            ..head
        };
        assert!(is_caught_up(&cursor, empty));
        assert!(!is_caught_up(&saved, empty));
        assert!(!is_caught_up(
            &cursor,
            TableHead {
                uuid: Uuid::from_u128(1),
                ..empty
            }
        ));
    }

    #[tokio::test]
    async fn only_covered_blocks_after_the_streams_newest_block_are_proven_empty() {
        let table = RawTable::Logs;
        let uuid = Uuid::from_u128(1);
        let stream: StreamName = "synthetic.logs".parse().expect("a valid stream");
        let heads = CachedHeads::new(Duration::ZERO, [(table, stream.clone())]);
        let range = |lo, hi| BlockRange::new(lo, hi).expect("a nonempty range");
        let mut blocks = StreamBlocks::new(uuid);
        blocks.cover(range(1, 8), |known| {
            known.insert(stream.clone(), 5);
        });
        heads.stream_blocks.lock().await.insert(table, blocks);

        let streams = &[stream];
        assert!(
            heads
                .is_proven_empty(table, uuid, range(6, 8), streams)
                .await
        );
        assert!(
            !heads
                .is_proven_empty(table, uuid, range(5, 8), streams)
                .await
        );
        assert!(
            !heads
                .is_proven_empty(table, uuid, range(6, 9), streams)
                .await
        );
        assert!(
            !heads
                .is_proven_empty(table, Uuid::nil(), range(6, 8), streams)
                .await
        );
    }
}
