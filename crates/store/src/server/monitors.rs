//! The monitors unit's store calls: the tenants, each run's hold on the monitor runs' lock, each
//! run's record, and the rows a certified match monitor's run keeps.
//!
//! The runner walks the tenants, reads ClickHouse under the lock, records each run in
//! `core_monitor_run`, and keeps a certified match monitor's rows in `monitor_match_runs` and
//! `monitor_match_rows` behind the purge fence ([`Postgres::keep_match_run`]). Monitors, their
//! alerts and their schedules are feature tables, read and written through [`Postgres::fetch`] and
//! [`Postgres::execute`].

use chrono::{DateTime, Utc};
use clickhouse::Row;
use clickhouse::serde::chrono::datetime64::nanos;
use scry_query::{Param, ParamValue};
use scry_schema::{MonitorRunRow, ReadStats, SessionId, TenantId};
use serde::Serialize;
use thiserror::Error;
use uuid::Uuid;

use crate::clickhouse::rows::tenant;
use crate::postgres::{AdvisoryLock, LockKey, XACT_LOCK_SHARED_SQL};
use crate::{ClickHouse, ClickHouseError, DatabaseName, Postgres, PostgresError};

/// The id the seed migrations give the built-in "Collector queue filling" monitor in every
/// tenant.
pub const COLLECTOR_QUEUE_MONITOR_ID: Uuid =
    Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0001);

/// Reading the tenants failed.
#[derive(Debug, Error)]
#[error("cannot read the tenants of database {database}")]
pub struct FetchTenantsError {
    /// The database.
    pub database: DatabaseName,
    /// The driver's error.
    #[source]
    pub source: sqlx::Error,
}

impl Postgres {
    /// Every tenant, oldest first.
    pub async fn fetch_tenants(&self) -> Result<Vec<TenantId>, FetchTenantsError> {
        // The store's own user, since the feature role needs a tenant before it shows any row.
        let tenants: Vec<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM tenants ORDER BY created_at, tenant_id")
                .fetch_all(&self.pool)
                .await
                .map_err(|source| FetchTenantsError {
                    database: self.database().clone(),
                    source,
                })?;
        Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
    }

    /// Holds the monitor runs' lock shared, for one monitor run's reads of ClickHouse, waiting
    /// while a replay swaps a session's rows in.
    pub async fn lock_monitor_run(&self) -> Result<MonitorRunLock, PostgresError> {
        Ok(MonitorRunLock {
            lock: self.lock_shared(LockKey::MonitorRuns).await?,
        })
    }
}

/// A run of a certified match monitor and the rows it keeps.
#[derive(Debug)]
pub struct MatchRun {
    /// The saved monitor's tenant.
    pub tenant_id: TenantId,
    /// The monitor.
    pub monitor_id: Uuid,
    /// When the run was due: with the monitor, the run's identity, kept at microseconds
    /// (`timestamptz`'s precision), as the run log's nanosecond due time truncated.
    pub scheduled_at: DateTime<Utc>,
    /// When it ran, as the run log records it: it is kept 7 days from then.
    pub ran_at: DateTime<Utc>,
    /// The fence generation the run took before its query began, which the purge fence compares
    /// with each purge's end's.
    pub capture_generation: FenceGeneration,
    /// The SHA-256 of the certified SQL, lower-case hex.
    pub sql_sha256: &'static str,
    /// The answer's columns and their ClickHouse types, in order.
    pub columns: Vec<MatchColumn>,
    /// How many of the answer's rows the bound dropped, past `rows`.
    pub rows_past_bound: u32,
    /// The rows it keeps, at most the bound, in answer order: each one's place there is its
    /// ordinal, so rows that share a key stay apart.
    pub rows: Vec<MatchRow>,
}

/// A place in the order of match runs' starts and purges' ends, from one Postgres sequence, so the
/// purge fence orders them whatever the database's clock does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FenceGeneration(pub(crate) i64);

/// One column of a match run's answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct MatchColumn {
    /// Its name, as the query spells it.
    pub name: String,
    /// Its ClickHouse type, such as `UInt64`.
    pub r#type: String,
}

/// One row a match run keeps.
#[derive(Debug)]
pub struct MatchRow {
    /// The session that owns it, from the certified plan's session column.
    pub session_id: SessionId,
    /// The alert its key held after the run; `None` when the run knows of no open one: opening
    /// it failed, or another runner ended or fired it first.
    pub alert_id: Option<Uuid>,
    /// Its values, in the order of the run's columns.
    pub cells: Vec<serde_json::Value>,
}

/// What a match run's write wrote: the run with its rows, the run withheld, or nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchRunStatus {
    /// The run and its rows.
    Kept,
    /// The run alone, with no rows: a purge of its tenant started at `since` and hadn't ended
    /// before the run's query began.
    Withheld {
        /// When the earliest such purge started.
        since: DateTime<Utc>,
    },
    /// Nothing: a run of the same slot was written before, as a retry finds it.
    AlreadyWritten,
}

impl Postgres {
    /// Takes the next fence generation, as a match run does before its query begins: a purge
    /// whose end takes a later one ended after it.
    pub async fn take_fence_generation(&self) -> Result<FenceGeneration, PostgresError> {
        sqlx::query_scalar("SELECT nextval('monitor_match_fence')")
            .fetch_one(&self.pool)
            .await
            .map(FenceGeneration)
            .map_err(|e| self.error(e))
    }

    /// Writes `run` and its rows in one transaction, holding its tenant's monitor-matches lock
    /// shared, unless a purge of the tenant hasn't ended or ended after the run's query began, as
    /// their fence generations order them: then it writes the run withheld, with no rows. A
    /// purge's end deletes kept rows holding that lock alone, so it waits for this write, or this
    /// write sees the purge. A run of a slot already written writes nothing, so a retry is
    /// idempotent.
    pub async fn keep_match_run(&self, run: &MatchRun) -> Result<MatchRunStatus, PostgresError> {
        let mut tx = self.pool.begin().await.map_err(|e| self.error(e))?;
        sqlx::query(XACT_LOCK_SHARED_SQL)
            .bind(LockKey::MonitorMatches(run.tenant_id).to_string())
            .execute(&mut *tx)
            .await
            .map_err(|e| self.error(e))?;
        // After the lock, so it sees every purge that started before a delete that waits on it.
        let withheld_since: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT min(r.started_at) FROM purges p JOIN replays r USING (replay_id) \
             WHERE p.tenant_id = $1 AND (r.ended_at IS NULL OR p.ended_fence_generation > $2)",
        )
        .bind(run.tenant_id.as_uuid())
        .bind(run.capture_generation.0)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| self.error(e))?;
        let columns = serde_json::to_string(&run.columns).map_err(|e| self.error(e))?;
        let row_count = i64::try_from(run.rows.len()).map_err(|e| self.error(e))?
            + i64::from(run.rows_past_bound);
        let rows_kept = if withheld_since.is_some() {
            0
        } else {
            run.rows.len()
        };
        let inserted = sqlx::query(
            "INSERT INTO monitor_match_runs (tenant_id, monitor_id, scheduled_at, ran_at, \
               sql_sha256, columns, row_count, rows_kept, withheld_since) \
             VALUES ($1, $2, $3, $4, $5, $6::jsonb, $7, $8, $9) ON CONFLICT DO NOTHING",
        )
        .bind(run.tenant_id.as_uuid())
        .bind(run.monitor_id)
        .bind(run.scheduled_at)
        .bind(run.ran_at)
        .bind(run.sql_sha256)
        .bind(columns)
        .bind(i32::try_from(row_count).map_err(|e| self.error(e))?)
        .bind(i32::try_from(rows_kept).map_err(|e| self.error(e))?)
        .bind(withheld_since)
        .execute(&mut *tx)
        .await
        .map_err(|e| self.error(e))?
        .rows_affected();
        let status = match (inserted, withheld_since) {
            (0, _) => MatchRunStatus::AlreadyWritten,
            (_, Some(since)) => MatchRunStatus::Withheld { since },
            (_, None) => {
                let mut ordinals = Vec::with_capacity(run.rows.len());
                let mut sessions = Vec::with_capacity(run.rows.len());
                let mut alerts = Vec::with_capacity(run.rows.len());
                let mut cells = Vec::with_capacity(run.rows.len());
                for (ordinal, row) in run.rows.iter().enumerate() {
                    ordinals.push(i32::try_from(ordinal).map_err(|e| self.error(e))?);
                    sessions.push(row.session_id.as_bytes().to_vec());
                    alerts.push(row.alert_id);
                    cells.push(serde_json::to_string(&row.cells).map_err(|e| self.error(e))?);
                }
                sqlx::query(
                    "INSERT INTO monitor_match_rows (tenant_id, monitor_id, scheduled_at, \
                       ordinal, session_id, alert_id, cells) \
                     SELECT $1, $2, $3, ordinal, session_id, alert_id, cells::jsonb \
                     FROM unnest($4::integer[], $5::bytea[], $6::uuid[], $7::text[]) \
                       AS row(ordinal, session_id, alert_id, cells)",
                )
                .bind(run.tenant_id.as_uuid())
                .bind(run.monitor_id)
                .bind(run.scheduled_at)
                .bind(ordinals)
                .bind(sessions)
                .bind(alerts)
                .bind(cells)
                .execute(&mut *tx)
                .await
                .map_err(|e| self.error(e))?;
                MatchRunStatus::Kept
            }
        };
        tx.commit().await.map_err(|e| self.error(e))?;
        Ok(status)
    }
}

/// One monitor run's hold on the monitor runs' lock. Dropped unreleased, it releases
/// the lock on a task of its own.
#[derive(Debug)]
#[must_use = "the lock holds until released or dropped"]
pub struct MonitorRunLock {
    lock: AdvisoryLock,
}

impl MonitorRunLock {
    /// Ends the run's hold.
    pub async fn release(self) -> Result<(), PostgresError> {
        self.lock.release().await
    }
}

/// A `core_monitor_run` row.
#[derive(Debug, Row, Serialize)]
struct MonitorRun {
    #[serde(with = "tenant")]
    tenant_id: TenantId,
    #[serde(with = "clickhouse::serde::uuid")]
    run_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    monitor_id: Uuid,
    #[serde(with = "nanos")]
    scheduled_at: DateTime<Utc>,
    #[serde(with = "nanos")]
    ran_at: DateTime<Utc>,
    #[serde(with = "nanos")]
    range_start: DateTime<Utc>,
    #[serde(with = "nanos")]
    range_end: DateTime<Utc>,
    status: String,
    groups_returned: u32,
    crossing: String,
    alert_ids: Vec<AlertId>,
    elapsed_ms: Option<u64>,
    rows_read: Option<u64>,
    bytes_read: Option<u64>,
    error: String,
}

/// One of a run's alert ids, as ClickHouse stores a `UUID`.
#[derive(Debug, Serialize)]
struct AlertId(#[serde(with = "clickhouse::serde::uuid")] Uuid);

impl From<&MonitorRunRow> for MonitorRun {
    fn from(run: &MonitorRunRow) -> Self {
        let MonitorRunRow {
            tenant_id,
            run_id,
            monitor_id,
            scheduled_at,
            ran_at,
            range_start,
            range_end,
            status,
            groups_returned,
            crossing,
            alert_ids,
            read,
            error,
        } = run;
        Self {
            tenant_id: *tenant_id,
            run_id: *run_id,
            monitor_id: *monitor_id,
            scheduled_at: *scheduled_at,
            ran_at: *ran_at,
            range_start: *range_start,
            range_end: *range_end,
            status: status.clone(),
            groups_returned: *groups_returned,
            crossing: crossing.clone(),
            alert_ids: alert_ids.iter().copied().map(AlertId).collect(),
            elapsed_ms: read.as_ref().map(ReadStats::elapsed_ms),
            rows_read: read.map(|read| read.rows_read),
            bytes_read: read.map(|read| read.bytes_read),
            error: error.clone(),
        }
    }
}

impl ClickHouse {
    /// Inserts `run` into `core_monitor_run` unless a run of its tenant's monitor due at the same
    /// time is already stored, in one block, so a retry of a refused insert or a rerun of the run's
    /// slot writes it once; the table keeps no deduplication window, so the token names the insert
    /// in the query log only. Returns whether it wrote the run.
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse query parameters are spelled {name:Type}"
    )]
    pub async fn insert_monitor_run(&self, run: &MonitorRunRow) -> Result<bool, ClickHouseError> {
        let param = |name: &str, value| Param {
            name: name.into(),
            value,
        };
        let existing = self.bind(
            self.client.query(
                "SELECT count() FROM core_monitor_run WHERE tenant_id = {tenant:UUID} \
                 AND monitor_id = {monitor:UUID} \
                 AND scheduled_at = fromUnixTimestamp64Nano({at:Int64}, 'UTC')",
            ),
            &[
                param("tenant", ParamValue::Tenant(run.tenant_id)),
                param("monitor", ParamValue::Text(run.monitor_id.to_string())),
                param("at", ParamValue::Instant(run.scheduled_at)),
            ],
        )?;
        let stored: u64 = self
            .retry_transient(|| existing.clone().fetch_one())
            .await?;
        if stored > 0 {
            return Ok(false);
        }
        let row = MonitorRun::from(run);
        // A built-in monitor has one id in every tenant, so the tenant is part of the key.
        let token = format!(
            "monitor_run:{}:{}:{}",
            run.tenant_id,
            run.monitor_id,
            run.scheduled_at.to_rfc3339()
        );
        self.insert(&self.client, MonitorRunRow::TABLE, &[row], &token)
            .await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::TimeDelta;
    use scry_query::TimeRange;

    use super::*;
    use crate::server::sql::SqlLimits;
    use crate::test_util::{DedicatedDatabase, TestStores, random, site_tenant};

    /// A run of `tenant`'s at `at`.
    fn run_of(tenant: TenantId, at: DateTime<Utc>) -> MonitorRunRow {
        MonitorRunRow {
            tenant_id: tenant,
            run_id: Uuid::from_u128(random()),
            monitor_id: Uuid::from_u128(random()),
            scheduled_at: at,
            ran_at: at,
            range_start: at,
            range_end: at,
            status: "ok".to_owned(),
            groups_returned: 0,
            crossing: "[]".to_owned(),
            alert_ids: Vec::new(),
            read: Some(ReadStats {
                rows_read: 2,
                bytes_read: 3,
                elapsed: Duration::from_millis(1),
            }),
            error: String::new(),
        }
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn the_reader_sees_only_its_own_tenants_runs_through_monitor_runs() {
        let database = DedicatedDatabase::new("monitor-runs");
        let clickhouse = TestStores::migrated((*database).clone(), &[crate::core_migrations()])
            .await
            .clickhouse;
        // Now, within the 7-day TTL, so the rows stay.
        #[expect(clippy::disallowed_methods, reason = "the run log keeps recent runs")]
        let now = Utc::now();
        let own = run_of(site_tenant(), now);
        let other = run_of(TenantId::from_uuid(Uuid::from_u128(random())), now);
        for run in [&own, &other] {
            assert!(clickhouse.insert_monitor_run(run).await.expect("inserts"));
        }
        let limits = SqlLimits {
            rows: 10,
            bytes: 1 << 20,
            timeout: Duration::from_secs(10),
        };
        let answer = clickhouse
            .query_sql(
                site_tenant(),
                "SELECT toString(run_id) FROM monitor_runs",
                &[],
                TimeRange::new(now - TimeDelta::days(1), now + TimeDelta::days(1))
                    .expect("a valid range"),
                Uuid::from_u128(random()),
                limits,
            )
            .await
            .expect("reads the view");
        assert_eq!(
            answer.rows,
            [vec![serde_json::json!(own.run_id.to_string())]]
        );
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_rerun_of_a_monitors_slot_writes_no_second_run() {
        let database = DedicatedDatabase::new("monitor-runs");
        let clickhouse = TestStores::migrated((*database).clone(), &[crate::core_migrations()])
            .await
            .clickhouse;
        #[expect(clippy::disallowed_methods, reason = "the run log keeps recent runs")]
        let now = Utc::now();
        let first = run_of(site_tenant(), now);
        // The same monitor's same slot, run again later with another id and result.
        let rerun = MonitorRunRow {
            run_id: Uuid::from_u128(random()),
            ran_at: now + chrono::TimeDelta::seconds(5),
            groups_returned: 7,
            ..first.clone()
        };
        assert!(
            clickhouse
                .insert_monitor_run(&first)
                .await
                .expect("inserts")
        );
        assert!(!clickhouse.insert_monitor_run(&rerun).await.expect("checks"));
        let stored: u64 = clickhouse
            .client
            .query("SELECT count() FROM core_monitor_run WHERE monitor_id = toUUID(?)")
            .bind(first.monitor_id.to_string())
            .fetch_one()
            .await
            .expect("counts");
        assert_eq!(stored, 1);
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn two_tenants_runs_of_one_monitor_in_one_slot_are_both_written() {
        let database = DedicatedDatabase::new("monitor-runs");
        let clickhouse = TestStores::migrated((*database).clone(), &[crate::core_migrations()])
            .await
            .clickhouse;
        #[expect(clippy::disallowed_methods, reason = "the run log keeps recent runs")]
        let now = Utc::now();
        // A built-in monitor has one id in every tenant, and their runs fall due together.
        let first = run_of(site_tenant(), now);
        let second = MonitorRunRow {
            tenant_id: TenantId::from_uuid(Uuid::from_u128(random())),
            run_id: Uuid::from_u128(random()),
            ..first.clone()
        };
        for run in [&first, &second] {
            assert!(clickhouse.insert_monitor_run(run).await.expect("inserts"));
        }
        let stored: u64 = clickhouse
            .client
            .query("SELECT count() FROM core_monitor_run WHERE monitor_id = toUUID(?)")
            .bind(first.monitor_id.to_string())
            .fetch_one()
            .await
            .expect("counts");
        assert_eq!(stored, 2);
    }
}
