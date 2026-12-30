//! `core_monitor_run`: one row per run of a monitor. It comes from no raw record, so it carries
//! no [`RowHeader`](super::RowHeader).

use std::time::Duration;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::TenantId;
use crate::class::Column;

/// A `core_monitor_run` row: what one run of a monitor found.
///
/// Keyed by (`tenant_id`, `monitor_id`, `scheduled_at`), since a built-in monitor has one id in
/// every tenant, and inserted once the run finishes under a token naming that key, so a retried
/// insert writes once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorRunRow {
    /// The monitor's tenant.
    pub tenant_id: TenantId,
    /// The run's id.
    pub run_id: Uuid,
    /// The monitor.
    pub monitor_id: Uuid,
    /// When the run was due, as the runner's claim of it names it.
    pub scheduled_at: DateTime<Utc>,
    /// When it ran.
    pub ran_at: DateTime<Utc>,
    /// The range it read: its start, included.
    pub range_start: DateTime<Utc>,
    /// The range's end, excluded.
    pub range_end: DateTime<Utc>,
    /// How it went, as the monitors API spells it: `ok`, `query_failed`, `rows_unfit` or
    /// `write_failed`.
    pub status: String,
    /// How many groups, or a match monitor's rows by key, the query returned.
    pub groups_returned: u32,
    /// The groups that crossed with their levels and values, as the monitors API's JSON list of
    /// `{group, severity, value}`.
    pub crossing: String,
    /// The monitor's firing alerts after the run.
    pub alert_ids: Vec<Uuid>,
    /// What ClickHouse reported reading for the run's query, kept in the `elapsed_ms`,
    /// `rows_read` and `bytes_read` columns; `None` when it reported nothing, as for a query that
    /// failed.
    pub read: Option<ReadStats>,
    /// ClickHouse's message when the query failed, why the rows didn't fit when they didn't,
    /// and empty otherwise.
    pub error: String,
}

/// What ClickHouse reported reading for one query: its own counts, never an estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadStats {
    /// The rows it read.
    pub rows_read: u64,
    /// The bytes it read, uncompressed.
    pub bytes_read: u64,
    /// How long it ran.
    pub elapsed: Duration,
}

impl ReadStats {
    /// How long the query ran, in whole milliseconds, saturating.
    #[must_use]
    pub fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.elapsed.as_millis()).unwrap_or(u64::MAX)
    }
}

impl MonitorRunRow {
    /// The table monitor runs live in.
    pub const TABLE: &'static str = "core_monitor_run";

    /// The table's columns with their data classes, in table order. A group's values may
    /// name an account or a session, so `crossing` is identity, and ClickHouse's message about a
    /// tenant's SQL may quote one of its values, so `error` is identity too.
    pub const COLUMNS: &'static [Column] = &[
        Column::meta("tenant_id"),
        Column::meta("run_id"),
        Column::meta("monitor_id"),
        Column::meta("scheduled_at"),
        Column::meta("ran_at"),
        Column::meta("range_start"),
        Column::meta("range_end"),
        Column::meta("status"),
        Column::meta("groups_returned"),
        Column::identity("crossing"),
        Column::meta("alert_ids"),
        Column::meta("elapsed_ms"),
        Column::meta("rows_read"),
        Column::meta("bytes_read"),
        Column::identity("error"),
    ];
}
