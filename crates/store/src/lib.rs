//! ClickHouse and Postgres access, database naming, the cursor table and both migration runners.
//! Only `scry-server` and `scry-cli` depend on it.
//!
//! Features reach the stores only through [`ClickHouse::fetch`], [`Postgres::fetch`] and
//! [`Postgres::execute`], which read and write as the site's feature reader and role, so the stores
//! keep each query to the site's tenant.

mod clickhouse;
mod config;
mod install;
mod migrate;
mod naming;
mod postgres;
pub mod server;
#[cfg(any(test, feature = "test-util"))]
pub mod test_util;
mod token;

pub use clickhouse::{
    BlockRange, CheckReaderTenantError, ClickHouse, ClickHouseError, ClickHouseQueryError,
    ConsumerBatch, CoveredBlocks, EmptyBlockRangeError, FetchMetricAnswerError, FileRange,
    FileWindow, IDS_PER_QUERY, InsertCoreError, MetricAnswer, NoReaderTurnError, PageRead,
    RAW_READ_BUDGET_BYTES, RawPosition, RawRead, ReadTimes, ReaderPool, SessionRule,
    SettleDaysError, SlowThresholdDays, SourceTable, StoreSessionsError, TableHead, TableHeads,
    Written, is_busy,
};
pub use config::{ClickHouseConfig, Password, PostgresConfig};
pub use install::{CheckInstallIdError, InstallId, RecordInstallIdError, StoredInstallId};
pub use migrate::{
    MigrateError, PendingMigration, core_migrations, migrate_clickhouse, prepare_migrations,
};
pub use naming::{DatabaseName, InvalidSlugError, Target, WorktreeSlug};
pub use postgres::{
    BackfillStart, ConnectError, CursorKey, CursorPass, CursorRow, DayEntry, DaysSettlePass,
    DrawDaysSettlePassError, DrawSessionsSettlePassError, DropDatabaseError, Enqueue,
    FeatureRoleError, IdleCursor, Inserted, LOCK_WAITING_STATEMENTS, LiveCursorKey, LockedCursor,
    LockedLinkerCursor, Plan, PlannedCursor, Postgres, PostgresError, PostgresQueryError,
    QueueEntry, SessionInputs, SessionsSettlePass, SetAsideError, SettlePass, SettleRule,
    StoredDay,
};

/// A stored value that breaks the rules of the type it reads into.
#[derive(Debug, thiserror::Error)]
#[error("{table} holds an invalid {column}")]
pub(crate) struct InvalidStoredValueError {
    table: &'static str,
    column: &'static str,
    #[source]
    source: Box<dyn std::error::Error + Send + Sync>,
}

impl InvalidStoredValueError {
    pub(crate) fn new(
        table: &'static str,
        column: &'static str,
        source: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        Self {
            table,
            column,
            source: source.into(),
        }
    }
}
