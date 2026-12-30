//! The pipeline-health unit's store calls: the normalize loop's `core_pipeline_range` rows,
//! ClickHouse's memory and storage, the raw tables' ingest lag, and Postgres's size and pool.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use clickhouse::Row;
use clickhouse::serde::chrono::datetime64::nanos;
use scry_schema::{RawTable, StreamName, TenantId};
use serde::Deserialize;

use crate::clickhouse::raw::time_column;
use crate::clickhouse::{BLOCK_RANGE, is_transient};
use crate::{
    BlockRange, ClickHouse, ClickHouseError, CoveredBlocks, Postgres, PostgresError, SourceTable,
    TableHead, TableHeads,
};

/// ClickHouse's memory against its cap, as it checks each allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClickHouseMemory {
    /// The larger of the memory it tracks and its resident memory, since it refuses an
    /// allocation when either passes the cap.
    pub used_bytes: u64,
    /// Its `max_server_memory_usage`; `None` when it sets no cap.
    pub limit_bytes: Option<u64>,
}

impl ClickHouseMemory {
    /// The bytes free before the cap: 0 once past it, `u64::MAX` with no cap.
    pub fn headroom_bytes(self) -> u64 {
        self.limit_bytes
            .map_or(u64::MAX, |limit| limit.saturating_sub(self.used_bytes))
    }
}

/// A tenant's sessions that began before an instant, as [`ClickHouse::read_history_progress`]
/// counts them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Row, Deserialize)]
pub struct HistoryProgress {
    /// Every session with a session row.
    pub sessions: u64,
    /// Those the pages miss in part or whole: no facts stored, facts stored before their calls
    /// were priced, or no steps stored for the calls the facts count.
    pub sessions_unready: u64,
}

/// A layer of scry's ClickHouse tables, by the prefix of the table's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TableLayer {
    /// `raw_*`: the records as they arrived.
    Raw,
    /// `core_*` but `core_content_*`: the normalized rows.
    Core,
    /// `core_content_*`: prompts, responses, tool input and output, and bodies.
    Content,
    /// Any other table, such as the migrations' record.
    Other,
}

impl TableLayer {
    /// The layer of the table `table`.
    fn of_table(table: &str) -> Self {
        if table.starts_with("raw_") {
            Self::Raw
        } else if table.starts_with("core_content_") {
            Self::Content
        } else if table.starts_with("core_") {
            Self::Core
        } else {
            Self::Other
        }
    }

    /// The layer's name: `raw`, `core`, `content` or `other`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Core => "core",
            Self::Content => "content",
            Self::Other => "other",
        }
    }
}

/// The storage of scry's ClickHouse database now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClickHouseStorage {
    /// The bytes on disk of each layer's active data parts; a layer with no data part is absent.
    pub disk_bytes: BTreeMap<TableLayer, u64>,
    /// How many active data parts its tables hold.
    pub data_part_count: u64,
    /// How many merges are running.
    pub merge_count: u64,
    /// The uncompressed bytes in the active patch parts of the table holding the most.
    pub patch_bytes_max: u64,
    /// ClickHouse's cap on a table's [`Self::patch_bytes_max`], past which it refuses lightweight
    /// deletes; `None` when it sets none.
    pub patch_limit_bytes: Option<u64>,
}

impl ClickHouse {
    /// The storage of the database now, from `system.parts`, `system.merges` and
    /// `system.merge_tree_settings`.
    pub async fn read_storage(&self) -> Result<ClickHouseStorage, ClickHouseError> {
        // ClickHouse sums a table's patch bytes as `data_uncompressed_bytes` (26.3,
        // `MergeTreeData::addPartContributionToUncompressedBytesInPatches`).
        let tables = self
            .client
            .query(
                "SELECT table, sum(bytes_on_disk), count(), \
                   sumIf(data_uncompressed_bytes, startsWith(partition_id, 'patch-')) \
                 FROM system.parts WHERE active AND database = currentDatabase() GROUP BY table",
            )
            .fetch_all::<(String, u64, u64, u64)>()
            .await
            .map_err(|e| self.error(e))?;
        let (merge_count, patch_limit_bytes) = self
            .client
            .query(
                "SELECT count(), \
                   ifNull((SELECT toUInt64(value) FROM system.merge_tree_settings \
                    WHERE name = 'max_uncompressed_bytes_in_patches'), 0) \
                 FROM system.merges WHERE database = currentDatabase()",
            )
            .fetch_one::<(u64, u64)>()
            .await
            .map_err(|e| self.error(e))?;
        let mut disk_bytes = BTreeMap::new();
        for (table, bytes, _, _) in &tables {
            *disk_bytes.entry(TableLayer::of_table(table)).or_default() += bytes;
        }
        Ok(ClickHouseStorage {
            disk_bytes,
            data_part_count: tables.iter().map(|&(_, _, count, _)| count).sum(),
            merge_count,
            patch_bytes_max: tables
                .iter()
                .map(|&(_, _, _, bytes)| bytes)
                .max()
                .unwrap_or(0),
            // A cap of 0 is ClickHouse's spelling of none.
            patch_limit_bytes: (patch_limit_bytes > 0).then_some(patch_limit_bytes),
        })
    }

    /// ClickHouse's memory now; `None` when it refuses this read for memory or concurrency.
    pub async fn read_memory(&self) -> Result<Option<ClickHouseMemory>, ClickHouseError> {
        let read = self
            .client
            .query(
                "SELECT \
                   ifNull((SELECT toUInt64(value) FROM system.server_settings \
                    WHERE name = 'max_server_memory_usage'), 0), \
                   toUInt64(ifNull(greatest(0, \
                     (SELECT value FROM system.metrics WHERE metric = 'MemoryTracking'), \
                     (SELECT toInt64(value) FROM system.asynchronous_metrics \
                      WHERE metric = 'MemoryResident')), 0))",
            )
            .fetch_one::<(u64, u64)>()
            .await;
        match read {
            // A cap of 0 is ClickHouse's spelling of none.
            Ok((limit, used_bytes)) => Ok(Some(ClickHouseMemory {
                used_bytes,
                limit_bytes: (limit > 0).then_some(limit),
            })),
            Err(error) if is_transient(&error) => Ok(None),
            Err(error) => Err(self.error(error)),
        }
    }

    /// The newest record time of the oldest row of `tenant`'s that a normalize pass or a replay
    /// counted, the earliest `ts` of its `core_pipeline_range` rows: no count by outcome reads a
    /// row before it. `None` before any is counted.
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse query parameters are spelled {name:Type}"
    )]
    pub async fn read_counting_start(
        &self,
        tenant: TenantId,
    ) -> Result<Option<DateTime<Utc>>, ClickHouseError> {
        #[derive(Row, Deserialize)]
        struct CountingStart {
            #[serde(with = "nanos::option")]
            start: Option<DateTime<Utc>>,
        }

        // `tenant_id` leads the sort key, so the read is the tenant's rows alone.
        let CountingStart { start } = self
            .client
            .query(
                "SELECT minOrNull(ts) AS start FROM core_pipeline_range \
                 WHERE tenant_id = {tenant_id:UUID}",
            )
            .param("tenant_id", tenant.to_string())
            .fetch_one()
            .await
            .map_err(|e| self.error(e))?;
        Ok(start)
    }

    /// How many of `tenant`'s sessions that began before `before` have rows, and how many of those
    /// no page shows in full yet. A session is unready until its facts are stored for the first
    /// time and, when it made a call before `before`, count a call: the facts of a session just
    /// found are stored before its call lines, so they read as no calls and no cost until they
    /// are stored again. Steps, which the tool pages count, are stored in a loop of their own, so a
    /// session whose facts count calls is unready until one of them has a step. Facts of an older
    /// generation or version count, since the pages show them until newer ones land; facts stored
    /// deleted, while the session had no row, don't, since the pages skip them.
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse query parameters are spelled {name:Type}"
    )]
    pub async fn read_history_progress(
        &self,
        tenant: TenantId,
        before: DateTime<Utc>,
    ) -> Result<HistoryProgress, ClickHouseError> {
        // `tenant_id` leads every sort key here, and of the calls it reads only the session ids and
        // times.
        self.client
            .query(
                "WITH fromUnixTimestamp64Nano({before:Int64}, 'UTC') AS before \
                 SELECT count() AS sessions, countIf( \
                   event_id NOT IN (SELECT session_id FROM core_session_fact FINAL \
                     WHERE tenant_id = {tenant_id:UUID} AND NOT is_deleted) \
                   OR event_id IN (SELECT session_id FROM core_llm_call \
                     WHERE tenant_id = {tenant_id:UUID} AND ts < before AND session_id IN ( \
                       SELECT session_id FROM core_session_fact \
                       WHERE tenant_id = {tenant_id:UUID} \
                       GROUP BY session_id HAVING max(llm_call_count) = 0)) \
                   OR (event_id IN (SELECT session_id FROM core_session_fact FINAL \
                       WHERE tenant_id = {tenant_id:UUID} AND NOT is_deleted \
                         AND (llm_call_count > 0 OR tool_call_count > 0)) \
                     AND event_id NOT IN (SELECT session_id FROM core_session_step \
                       WHERE tenant_id = {tenant_id:UUID} \
                         AND kind IN ('llm_call', 'tool_call'))) \
                 ) AS sessions_unready \
                 FROM (SELECT event_id FROM core_session \
                     WHERE tenant_id = {tenant_id:UUID} AND ts < before \
                   UNION DISTINCT SELECT event_id FROM core_session_billing \
                     WHERE tenant_id = {tenant_id:UUID} AND stream = 'codex.otel' \
                       AND ts < before)",
            )
            .param("tenant_id", tenant.to_string())
            .param("before", self.instant_ns("before", before)?)
            .fetch_one()
            .await
            .map_err(|e| self.error(e))
    }

    /// How long the records of each stream in `blocks` took to reach their raw table, sorted by
    /// stream: each row's insert time less its record's time, a span's end or any other record's
    /// time. A stream with no row in `blocks`, or one that isn't a valid name, is absent.
    pub async fn read_ingest_lag(
        &self,
        blocks: LagBlocks,
    ) -> Result<Vec<IngestLag>, ClickHouseError> {
        #[derive(Row, Deserialize)]
        struct LagRow {
            stream: String,
            p50_ms: i64,
            p95_ms: i64,
            records: u64,
        }

        let LagBlocks { table, blocks } = blocks;
        let time = time_column(table);
        let end = match table {
            RawTable::Traces => " + toInt64(Duration)",
            RawTable::Logs
            | RawTable::MetricsSum
            | RawTable::MetricsGauge
            | RawTable::MetricsHistogram
            | RawTable::MetricsExponentialHistogram
            | RawTable::MetricsSummary => "",
        };
        let sql = format!(
            "SELECT stream, quantileExact(0.5)(lag_ms) AS p50_ms, \
                quantileExact(0.95)(lag_ms) AS p95_ms, count() AS records \
             FROM (SELECT stream, intDiv(toUnixTimestamp64Nano(InsertTime) \
                    - (toUnixTimestamp64Nano({time}){end}), 1000000) AS lag_ms \
                FROM {table} WHERE {BLOCK_RANGE}) \
             GROUP BY stream ORDER BY stream"
        );
        let rows: Vec<LagRow> = self
            .client
            .query(&sql)
            .param("lo", blocks.lo())
            .param("hi", blocks.hi())
            .with_setting("max_threads", "1")
            .fetch_all()
            .await
            .map_err(|e| self.error(e))?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                Some(IngestLag {
                    table,
                    stream: row.stream.parse().ok()?,
                    p50_ms: row.p50_ms,
                    p95_ms: row.p95_ms,
                    records: row.records,
                })
            })
            .collect())
    }
}

/// How long one stream's records in a raw table's block range took to reach it, in
/// milliseconds; negative when a record's time is after its insert, as from a clock ahead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestLag {
    /// The raw table the records reached.
    pub table: RawTable,
    /// The stream the records came on.
    pub stream: StreamName,
    /// The median lag.
    pub p50_ms: i64,
    /// The lag 95% of the records are within.
    pub p95_ms: i64,
    /// How many records the range held.
    pub records: u64,
}

/// The blocks of each raw table [`LagHeads::advance`] has covered, from its first head on, above
/// which its next blocks start.
#[derive(Debug, Default)]
pub struct LagHeads(BTreeMap<RawTable, CoveredBlocks<()>>);

/// Blocks of one raw table above those [`LagHeads`] covered, whose rows all carry the time of
/// their own insert; only [`LagHeads::advance`] builds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LagBlocks {
    table: RawTable,
    blocks: BlockRange,
}

impl LagBlocks {
    /// The raw table the blocks are of.
    pub const fn table(self) -> RawTable {
        self.table
    }
}

impl LagHeads {
    /// The blocks of each raw table inserted since the last call, covering them for the next. A
    /// table seen for the first time, or again after it was gone, gives no blocks; a table
    /// recreated under a new uuid gives every block; a table left with no active part keeps the
    /// blocks it covered.
    pub fn advance(&mut self, heads: &TableHeads) -> Vec<LagBlocks> {
        self.advance_from(|table| heads.get(SourceTable::Raw(table)))
    }

    /// [`Self::advance`] over the head `head_of` gives each raw table.
    fn advance_from(&mut self, head_of: impl Fn(RawTable) -> Option<TableHead>) -> Vec<LagBlocks> {
        let mut ranges = Vec::new();
        for &table in RawTable::ALL {
            let Some(head) = head_of(table) else {
                self.0.remove(&table);
                continue;
            };
            // A row inserted before its table had the insert time reads the time of a read or a
            // merge instead. The server migrates before it reads a head, so a table's first head is
            // above every such row and marks only where its blocks start.
            let Some(covered) = self.0.get_mut(&table) else {
                self.0.insert(table, CoveredBlocks::at(head));
                continue;
            };
            // Covered before the read, so a failed read drops its window and a slow one can't
            // grow every later window.
            if let Some(blocks) = covered.uncovered(head) {
                covered.cover(blocks, |()| {});
                ranges.push(LagBlocks { table, blocks });
            }
        }
        ranges
    }
}

/// The open connections of the store's own pool against its maximum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolUsage {
    /// The connections open, idle or in use.
    pub open: u32,
    /// The most it opens.
    pub max: u32,
}

impl Postgres {
    /// The bytes the database takes on disk (`pg_database_size`).
    pub async fn read_database_bytes(&self) -> Result<u64, PostgresError> {
        let bytes: i64 = sqlx::query_scalar("SELECT pg_database_size(current_database())")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        u64::try_from(bytes).map_err(|e| self.error(e))
    }

    /// The store's own pool's connections now, as the pool counts them.
    pub fn pool_usage(&self) -> PoolUsage {
        PoolUsage {
            open: self.pool.size(),
            max: self.pool.options().get_max_connections(),
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn headroom_is_the_cap_less_the_use_and_unbounded_without_a_cap() {
        let memory = |used_bytes, limit_bytes| ClickHouseMemory {
            used_bytes,
            limit_bytes,
        };
        assert_eq!(memory(3, Some(10)).headroom_bytes(), 7);
        assert_eq!(memory(12, Some(10)).headroom_bytes(), 0);
        assert_eq!(memory(3, None).headroom_bytes(), u64::MAX);
    }

    #[test]
    fn lag_blocks_are_the_blocks_inserted_since_the_call_before() {
        let (logs_table, recreated) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let head = |uuid, block_max| TableHead {
            uuid,
            block_min: None,
            block_max,
        };
        let mut lag_heads = LagHeads::default();
        let mut advance = |logs: Option<TableHead>, traces: Option<TableHead>| {
            lag_heads.advance_from(|table| match table {
                RawTable::Logs => logs,
                RawTable::Traces => traces,
                _ => None,
            })
        };
        let blocks = |table, lo, hi| LagBlocks {
            table,
            blocks: BlockRange::new(lo, hi).expect("a range"),
        };

        // The first call gives nothing, however many blocks the tables hold.
        let empty = head(logs_table, None);
        assert_eq!(advance(Some(head(logs_table, Some(7))), Some(empty)), []);
        // Then only the blocks above each table's last head: logs took 8 and 9, and traces,
        // empty before, its first block.
        assert_eq!(
            advance(
                Some(head(logs_table, Some(9))),
                Some(head(logs_table, Some(1)))
            ),
            [blocks(RawTable::Logs, 8, 9), blocks(RawTable::Traces, 1, 1)]
        );
        // A table with no new block gives nothing, and a recreated one every block.
        assert_eq!(
            advance(
                Some(head(logs_table, Some(9))),
                Some(head(recreated, Some(1)))
            ),
            [blocks(RawTable::Traces, 1, 1)]
        );
        // A table gone, then back, starts over like on a first call.
        assert_eq!(advance(None, Some(head(recreated, Some(1)))), []);
        assert_eq!(advance(Some(head(logs_table, Some(12))), None), []);
        assert_eq!(
            advance(Some(head(logs_table, Some(13))), None),
            [blocks(RawTable::Logs, 13, 13)]
        );
    }

    #[test]
    fn a_table_with_no_active_part_keeps_its_lag_blocks_covered() {
        let table = Uuid::from_u128(1);
        let head = |block_max| TableHead {
            uuid: table,
            block_min: None,
            block_max,
        };
        let mut lag_heads = LagHeads::default();
        let mut advance =
            |logs| lag_heads.advance_from(|raw| (raw == RawTable::Logs).then_some(logs));
        assert_eq!(advance(head(Some(7))), []);
        // Every part merged away or dropped: no block to read, and blocks 1 to 7 stay covered.
        assert_eq!(advance(head(None)), []);
        assert_eq!(
            advance(head(Some(9))),
            [LagBlocks {
                table: RawTable::Logs,
                blocks: BlockRange::new(8, 9).expect("a range"),
            }]
        );
    }

    #[test]
    fn a_table_is_in_the_layer_its_name_starts_with() {
        let layers = [
            "raw_otel_logs",
            "core_session",
            "core_content_messages",
            "schema_migrations",
        ]
        .map(TableLayer::of_table);
        assert_eq!(
            layers,
            [
                TableLayer::Raw,
                TableLayer::Core,
                TableLayer::Content,
                TableLayer::Other
            ]
        );
    }
}
