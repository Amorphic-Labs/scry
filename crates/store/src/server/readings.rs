//! The store calls for files written anew: what the agents said of them, where their lines are, and
//! the marks on the records they replaced.
#![expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]

use chrono::{DateTime, TimeDelta, Utc};
use clickhouse::Row;
use clickhouse::serde::chrono::datetime64::nanos;
use scry_pipeline::{HostReading, LINE_KEYS, envelope};
use scry_schema::{HostId, RawRef, RawTable, TenantId};
use serde::Deserialize;
use uuid::Uuid;

use crate::server::replay::ReplayTrigger;
use crate::{ClickHouse, ClickHouseError, Postgres, PostgresError};

/// The most records one marking update names, as a delete's ([`ClickHouse::delete_raw`]).
const MARKS_PER_UPDATE: usize = 2000;

/// How far before the newest known one a look for new [`ClosedReading`]s starts: longer than an
/// insert takes, so one that began first and landed last is still found.
const LOOK_BACK: TimeDelta = TimeDelta::minutes(10);

/// A stored file reading's row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileReadingId(i64);

/// What an agent said of a file written anew, as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredReading {
    /// Its row.
    pub id: FileReadingId,
    /// What the agent said.
    pub reading: HostReading,
    /// Whether every line of it was stored when last looked at.
    pub is_whole: bool,
    /// How often evidence for it arrived, for [`Postgres::finish_reading_look`].
    pub due_count: i64,
}

/// A [`HostReading`] as ClickHouse holds it, with when it was stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrivedReading {
    /// What the agent said.
    pub reading: HostReading,
    /// When ClickHouse stored it.
    pub inserted_at: DateTime<Utc>,
}

#[derive(Row, Deserialize)]
struct ClosedLog {
    #[serde(with = "clickhouse::serde::uuid")]
    tenant_id: Uuid,
    host: String,
    body: String,
    #[serde(with = "nanos")]
    inserted_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct ReadingRow {
    file_reading_id: i64,
    tenant_id: Uuid,
    host_id: Uuid,
    closed: String,
    is_whole: bool,
    due_count: i64,
}

/// Whether evidence for a row of `file_readings` arrived since it was last looked at.
pub(crate) const IS_DUE: &str = "checked_count < due_count";

const READING_COLUMNS: &str =
    "file_reading_id, tenant_id, host_id, closed::text AS closed, is_whole, due_count";

impl ClickHouse {
    /// What the agents said of files written anew, of every tenant, stored since a little before
    /// `known_to`, or ever without one. One that doesn't parse, as from a later version, is left
    /// out: nothing it names is replaced.
    pub async fn read_arrived_readings(
        &self,
        known_to: Option<DateTime<Utc>>,
    ) -> Result<Vec<ArrivedReading>, ClickHouseError> {
        let since = known_to.map_or(DateTime::UNIX_EPOCH, |at| at - LOOK_BACK);
        let logs: Vec<ClosedLog> = self
            .retry_transient(|| {
                self.client
                    .query(
                        "SELECT tenant_id, ResourceAttributes[{host_key:String}] AS host, \
                            Body AS body, InsertTime AS inserted_at \
                         FROM raw_otel_logs \
                         WHERE stream = {stream:String} AND EventName = {event:String} \
                            AND InsertTime > fromUnixTimestamp64Nano({since:Int64}) \
                         ORDER BY inserted_at, tenant_id, host, body",
                    )
                    .param("host_key", envelope::HOST)
                    .param("stream", envelope::AGENT_STREAM)
                    .param("event", envelope::READING_CLOSED)
                    .param("since", since.timestamp_nanos_opt().unwrap_or(0))
                    .fetch_all()
            })
            .await?;
        Ok(logs
            .into_iter()
            .filter_map(|log| {
                Some(ArrivedReading {
                    reading: HostReading {
                        tenant_id: TenantId::from_uuid(log.tenant_id),
                        host: HostId::from_uuid(log.host.parse().ok()?),
                        closed: serde_json::from_str(&log.body).ok()?,
                    },
                    inserted_at: log.inserted_at,
                })
            })
            .collect())
    }

    /// The blocks holding a line that `reading` can name, ascending, each once.
    pub async fn read_line_blocks(
        &self,
        reading: &HostReading,
    ) -> Result<Vec<u64>, ClickHouseError> {
        let keys: Vec<Box<str>> = reading.line_keys().map(|(key, _)| key).collect();
        let [by_reading, by_file_id, by_path] = LINE_KEYS;
        self.retry_transient(|| {
            self.client
                .query(
                    "SELECT DISTINCT toUInt64(_block_number) AS block FROM raw_otel_logs \
                     WHERE tenant_id = {tenant:UUID} AND stream = {stream:String} \
                        AND multiIf( \
                            LogAttributes[{reading:String}] != '', LogAttributes[{reading:String}], \
                            LogAttributes[{file_id:String}] != '', LogAttributes[{file_id:String}], \
                            LogAttributes[{path:String}]) IN {keys:Array(String)} \
                     ORDER BY block",
                )
                .param("tenant", reading.tenant_id.to_string())
                .param("stream", reading.closed.stream.as_str())
                .param("reading", by_reading)
                .param("file_id", by_file_id)
                .param("path", by_path)
                .param("keys", &keys)
                .fetch_all()
        })
        .await
    }

    /// Marks `records`, logs of `reading`'s tenant and stream, as replaced by it, which leaves
    /// everything else of them as it is. Marking one again changes nothing. The caller holds rewrites
    /// of the table off since it read `records` ([`Self::wait_for_row_removals`]).
    pub async fn mark_replaced(
        &self,
        reading: &HostReading,
        records: &[RawRef],
    ) -> Result<(), ClickHouseError> {
        let marked = "mapUpdate(LogAttributes, map({key:String}, {reading:String}))";
        self.set_attributes(marked, reading, records).await
    }

    /// Takes the marks of [`ClickHouse::mark_replaced`] off `records` again.
    pub async fn unmark_replaced(
        &self,
        reading: &HostReading,
        records: &[RawRef],
    ) -> Result<(), ClickHouseError> {
        let unmarked =
            "mapFilter((k, v) -> k != {key:String} OR v != {reading:String}, LogAttributes)";
        self.set_attributes(unmarked, reading, records).await
    }

    /// Sets the attributes of `records` to the expression `attributes`.
    async fn set_attributes(
        &self,
        attributes: &'static str,
        reading: &HostReading,
        records: &[RawRef],
    ) -> Result<(), ClickHouseError> {
        let table = RawTable::Logs;
        let sql = format!(
            "UPDATE {table} SET LogAttributes = {attributes} \
             WHERE tenant_id = {{tenant:UUID}} AND stream = {{stream:String}} \
                AND (_block_number, _block_offset) IN {{records:Array(Tuple(UInt64, UInt64))}}"
        );
        for chunk in records.chunks(MARKS_PER_UPDATE) {
            let places: Vec<(u64, u64)> = chunk
                .iter()
                .map(|record| (record.block, record.offset))
                .collect();
            self.retry_transient(|| {
                self.client
                    .query(&sql)
                    .param("key", envelope::REPLACED)
                    .param("reading", reading.closed.reading.to_string())
                    .param("tenant", reading.tenant_id.to_string())
                    .param("stream", reading.closed.stream.as_str())
                    .param("records", &places)
                    .execute()
            })
            .await?;
        }
        Ok(())
    }
}

impl Postgres {
    /// When ClickHouse stored the newest known reading; `None` while none is known.
    pub async fn read_readings_known_to(&self) -> Result<Option<DateTime<Utc>>, PostgresError> {
        sqlx::query_scalar("SELECT max(inserted_at) FROM file_readings")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| self.error(e))
    }

    /// Stores those of `arrived` not known yet, each to be looked at, and returns them.
    pub async fn add_readings(
        &self,
        arrived: &[ArrivedReading],
    ) -> Result<Vec<StoredReading>, PostgresError> {
        let mut added = Vec::new();
        for ArrivedReading {
            reading,
            inserted_at,
        } in arrived
        {
            let closed = serde_json::to_string(&reading.closed).map_err(|e| self.error(e))?;
            let id: Option<(i64, i64)> = sqlx::query_as(
                "INSERT INTO file_readings (tenant_id, host_id, reading_id, closed, inserted_at) \
                 VALUES ($1, $2, $3::uuid, $4::jsonb, $5) ON CONFLICT DO NOTHING \
                 RETURNING file_reading_id, due_count",
            )
            .bind(reading.tenant_id.as_uuid())
            .bind(reading.host.as_uuid())
            .bind(reading.closed.reading.to_string())
            .bind(closed)
            .bind(inserted_at)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
            added.extend(id.map(|(id, due_count)| StoredReading {
                id: FileReadingId(id),
                reading: reading.clone(),
                is_whole: false,
                due_count,
            }));
        }
        Ok(added)
    }

    /// Every known reading, oldest first.
    pub async fn read_readings(&self) -> Result<Vec<StoredReading>, PostgresError> {
        self.read_readings_where("true").await
    }

    /// The readings that evidence arrived for since they were last looked at, oldest first.
    pub async fn read_due_readings(&self) -> Result<Vec<StoredReading>, PostgresError> {
        self.read_readings_where(IS_DUE).await
    }

    async fn read_readings_where(
        &self,
        condition: &'static str,
    ) -> Result<Vec<StoredReading>, PostgresError> {
        let sql = format!(
            "SELECT {READING_COLUMNS} FROM file_readings WHERE {condition} ORDER BY file_reading_id"
        );
        let rows: Vec<ReadingRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await
            .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(|row| {
                Ok(StoredReading {
                    id: FileReadingId(row.file_reading_id),
                    reading: HostReading {
                        tenant_id: TenantId::from_uuid(row.tenant_id),
                        host: HostId::from_uuid(row.host_id),
                        closed: serde_json::from_str(&row.closed).map_err(|e| self.error(e))?,
                    },
                    is_whole: row.is_whole,
                    due_count: row.due_count,
                })
            })
            .collect()
    }

    /// Notes that evidence for each of `readings` arrived.
    pub async fn mark_readings_due(&self, readings: &[FileReadingId]) -> Result<(), PostgresError> {
        let ids: Vec<i64> = readings.iter().map(|reading| reading.0).collect();
        sqlx::query(
            "UPDATE file_readings SET due_count = due_count + 1 WHERE file_reading_id = ANY($1)",
        )
        .bind(ids)
        .execute(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Ends a look at `reading`, which found it `is_whole`, and in the same transaction starts
    /// `replays`, of the sessions whose records the look marked. The reading stays due when
    /// evidence arrived since it was read.
    pub async fn finish_reading_look(
        &self,
        reading: &StoredReading,
        is_whole: bool,
        replays: &[ReplayTrigger],
    ) -> Result<(), PostgresError> {
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        for replay in replays {
            self.start_replay_in(&mut tx, replay).await?;
        }
        sqlx::query(
            "UPDATE file_readings SET is_whole = $2, checked_count = $3 WHERE file_reading_id = $1",
        )
        .bind(reading.id.0)
        .bind(is_whole)
        .bind(reading.due_count)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        tx.commit().await.map_err(|e| self.error(e))
    }
}
