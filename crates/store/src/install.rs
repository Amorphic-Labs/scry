//! The install id each store holds in its `install` table, which ties the two stores to one
//! install.

use std::fmt;

use thiserror::Error;
use uuid::Uuid;

use crate::migrate::create_record;
use crate::{ClickHouse, ClickHouseError, MigrateError, Postgres, PostgresError};

/// The id of one install, which both of its stores hold.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct InstallId(Uuid);

// As the bare UUID, so an error that lists ids prints only the ids.
impl fmt::Debug for InstallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl InstallId {
    /// Wraps an install's UUID.
    pub const fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }

    /// The install's UUID.
    pub const fn as_uuid(&self) -> &Uuid {
        &self.0
    }
}

impl fmt::Display for InstallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// What the stores hold of the install id, read before they migrate. Only [`Self::record`]
/// writes what a store lacks.
#[must_use = "an id one store lacks is written only by `record`"]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoredInstallId {
    /// Both stores hold this id.
    Agreed(InstallId),
    /// Only ClickHouse holds this id, beside a Postgres that has migrated before: a start that
    /// stopped between [`Self::record`]'s two writes.
    PostgresMissing(InstallId),
    /// Neither store holds one: a new install, or one from before install ids.
    New,
}

/// A [`StoredInstallId::check`] that failed, named for the step that failed.
#[derive(Debug, Error)]
pub enum CheckInstallIdError {
    /// The stores hold different install ids, or only one holds one: one store was lost, or
    /// restored or replaced apart from the other.
    #[error(
        "Postgres and ClickHouse belong to different installs: Postgres's install id is {}, \
         ClickHouse's {}",
        shown(.postgres.as_ref()),
        shown(.clickhouse.as_ref())
    )]
    Mismatch {
        /// Postgres's install id, if it holds one.
        postgres: Option<InstallId>,
        /// ClickHouse's install id, if it holds one.
        clickhouse: Option<InstallId>,
    },
    /// ClickHouse's `install` table holds more than one id, which no start writes.
    #[error("ClickHouse's install table holds several install ids: {ids:?}")]
    SeveralInClickHouse {
        /// The ids, sorted.
        ids: Box<[InstallId]>,
    },
    /// Postgres's install id, or whether it has migrated, couldn't be read.
    #[error("cannot read Postgres's install id")]
    ReadPostgres(#[source] PostgresError),
    /// ClickHouse's database or migration record couldn't be created to read its install id.
    #[error("cannot prepare ClickHouse's migration record")]
    PrepareClickHouse(#[source] MigrateError),
    /// ClickHouse's install id couldn't be read.
    #[error("cannot read ClickHouse's install id")]
    ReadClickHouse(#[source] ClickHouseError),
}

/// A [`StoredInstallId::record`] that failed, named for the store it couldn't write.
#[derive(Debug, Error)]
pub enum RecordInstallIdError {
    /// ClickHouse's install id couldn't be written.
    #[error("cannot write ClickHouse's install id")]
    WriteClickHouse(#[source] ClickHouseError),
    /// Postgres's install id couldn't be written.
    #[error("cannot write Postgres's install id")]
    WritePostgres(#[source] PostgresError),
}

/// ClickHouse's `install` table, one row, written once. Like the migration record it holds no
/// tenant's data and is granted to no reader, and [`StoredInstallId::record`] creates it outside any
/// migration, so no row type mirrors it; a change to its schema is made here in place. ClickHouse
/// has no unique key, so [`StoredInstallId::check`] refuses a table holding several ids.
const CREATE_INSTALL: &str = "CREATE TABLE IF NOT EXISTS install (
    install_id UUID,
    created_at DateTime64(6, 'UTC') DEFAULT now64(6)
) ENGINE = MergeTree ORDER BY tuple()";

fn shown(id: Option<&InstallId>) -> String {
    id.map_or_else(|| "missing".to_owned(), InstallId::to_string)
}

impl StoredInstallId {
    /// Reads the install id each store holds, before they migrate. Any mix but the three
    /// variants is [`CheckInstallIdError::Mismatch`], before anything migrates. It first creates
    /// ClickHouse's database and its `migrations` record when they don't exist yet, as the
    /// migration runner does, so a ClickHouse that came back empty reads as one.
    pub async fn check(
        clickhouse: &ClickHouse,
        postgres: &Postgres,
    ) -> Result<Self, CheckInstallIdError> {
        let in_postgres = postgres_install_id(postgres)
            .await
            .map_err(CheckInstallIdError::ReadPostgres)?;
        let in_clickhouse = clickhouse_install_id(clickhouse).await?;
        match (in_postgres, in_clickhouse) {
            (Some(postgres), Some(clickhouse)) if postgres == clickhouse => {
                Ok(Self::Agreed(postgres))
            }
            (None, None) => Ok(Self::New),
            (None, Some(clickhouse))
                if postgres
                    .has_migrated()
                    .await
                    .map_err(CheckInstallIdError::ReadPostgres)? =>
            {
                Ok(Self::PostgresMissing(clickhouse))
            }
            (postgres, clickhouse) => Err(CheckInstallIdError::Mismatch {
                postgres,
                clickhouse,
            }),
        }
    }

    /// Writes the id into each store that lacks it, once both have migrated: `new()`'s into
    /// both for [`Self::New`], ClickHouse's into Postgres for [`Self::PostgresMissing`], nothing
    /// for [`Self::Agreed`]. Returns the install's id.
    ///
    /// ClickHouse is written first, so a start that stops between the writes leaves
    /// [`Self::PostgresMissing`] for the next check.
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "a ClickHouse placeholder, not a format argument"
    )]
    pub async fn record(
        self,
        clickhouse: &ClickHouse,
        postgres: &Postgres,
        new: impl FnOnce() -> InstallId,
    ) -> Result<InstallId, RecordInstallIdError> {
        let id = match self {
            Self::Agreed(id) => return Ok(id),
            Self::PostgresMissing(id) => id,
            Self::New => {
                let id = new();
                clickhouse
                    .client
                    .query(CREATE_INSTALL)
                    .execute()
                    .await
                    .map_err(|e| RecordInstallIdError::WriteClickHouse(clickhouse.error(e)))?;
                clickhouse
                    .client
                    .query(
                        "INSERT INTO install (install_id) SETTINGS async_insert = 0 \
                         SELECT {id:UUID}",
                    )
                    .param("id", id.to_string())
                    .execute()
                    .await
                    .map_err(|e| RecordInstallIdError::WriteClickHouse(clickhouse.error(e)))?;
                id
            }
        };
        sqlx::query("INSERT INTO install (install_id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(id.as_uuid())
            .execute(&postgres.pool)
            .await
            .map_err(|e| RecordInstallIdError::WritePostgres(postgres.error(e)))?;
        Ok(id)
    }
}

/// Postgres's install id; `None` before its `install` table exists. Its key lets the table hold
/// one row only.
async fn postgres_install_id(postgres: &Postgres) -> Result<Option<InstallId>, PostgresError> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('install') IS NOT NULL")
        .fetch_one(&postgres.pool)
        .await
        .map_err(|e| postgres.error(e))?;
    if !exists {
        return Ok(None);
    }
    let id: Option<Uuid> = sqlx::query_scalar("SELECT install_id FROM install")
        .fetch_optional(&postgres.pool)
        .await
        .map_err(|e| postgres.error(e))?;
    Ok(id.map(InstallId))
}

/// ClickHouse's install id; `None` before its `install` table exists. Creates the database first,
/// as the migration runner does, so a ClickHouse that came back empty reads as one.
async fn clickhouse_install_id(
    clickhouse: &ClickHouse,
) -> Result<Option<InstallId>, CheckInstallIdError> {
    #[derive(::clickhouse::Row, serde::Deserialize)]
    struct Install {
        #[serde(with = "clickhouse::serde::uuid")]
        install_id: Uuid,
    }

    create_record(clickhouse)
        .await
        .map_err(CheckInstallIdError::PrepareClickHouse)?;
    let exists: u8 = clickhouse
        .client
        .query("EXISTS TABLE install")
        .fetch_one()
        .await
        .map_err(|e| CheckInstallIdError::ReadClickHouse(clickhouse.error(e)))?;
    if exists == 0 {
        return Ok(None);
    }
    let rows: Vec<Install> = clickhouse
        .client
        .query("SELECT DISTINCT install_id FROM install")
        .fetch_all()
        .await
        .map_err(|e| CheckInstallIdError::ReadClickHouse(clickhouse.error(e)))?;
    // ClickHouse orders UUIDs by their halves, not as text, so they are sorted here.
    let mut ids: Vec<InstallId> = rows.iter().map(|row| InstallId(row.install_id)).collect();
    ids.sort_unstable();
    match ids.as_slice() {
        [] => Ok(None),
        [id] => Ok(Some(*id)),
        _ => Err(CheckInstallIdError::SeveralInClickHouse { ids: ids.into() }),
    }
}
