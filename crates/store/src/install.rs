//! The install id each store holds in its `install` table, which ties the two stores to one
//! install.

use std::fmt;

use thiserror::Error;
use uuid::Uuid;

use crate::migrate::{create_record, is_table};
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
    let exists = is_table(clickhouse, "install")
        .await
        .map_err(CheckInstallIdError::ReadClickHouse)?;
    if !exists {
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

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;

    use super::*;
    use crate::{ClickHouseConfig, DatabaseName, Password, Target};

    const ID: Uuid = Uuid::from_u128(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10);

    /// A ClickHouse that still loads the tables `migrations` and `install`, as one does just after a
    /// start: only a read finds them. Without `has_install` it holds no `install`.
    fn loading(has_install: bool) -> ClickHouse {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
        let url = format!("http://{}", listener.local_addr().expect("an address"));
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().expect("clones"));
                let mut length = 0;
                for line in reader.by_ref().lines() {
                    let line = line.expect("a header").to_lowercase();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(bytes) = line.strip_prefix("content-length: ") {
                        length = bytes.parse().expect("a length");
                    }
                }
                let mut sql = String::new();
                let mut body = reader.take(length);
                body.read_to_string(&mut sql).expect("a query");
                let (status, answer) = answer(&sql, has_install);
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    answer.len()
                );
                let reply = [head.as_bytes(), &answer].concat();
                stream.write_all(&reply).expect("answers");
            }
        });
        let password = || Password::new("synthetic");
        let config = ClickHouseConfig {
            url,
            user: "scry".to_owned(),
            password: password(),
            reader_password: password(),
            feature_password: password(),
            postgres_host: "postgres".to_owned(),
            postgres_port: 5432,
        };
        ClickHouse::new(&config, DatabaseName::for_target(&Target::Install))
    }

    /// One column `name` of type `kind`, and its `values`, as `RowBinaryWithNamesAndTypes` has them.
    fn column(name: &str, kind: &str, values: &[u8]) -> Vec<u8> {
        let text = |text: &str| {
            let length = u8::try_from(text.len()).expect("a short text");
            [&[length], text.as_bytes()].concat()
        };
        [&[1][..], &text(name), &text(kind), values].concat()
    }

    fn answer(sql: &str, has_install: bool) -> (&'static str, Vec<u8>) {
        let refused = |text: &str| ("500 Internal Server Error", text.as_bytes().to_vec());
        if sql.starts_with("CREATE DATABASE") {
            return ("200 OK", Vec::new());
        }
        if sql.starts_with("CREATE TABLE") {
            return refused("Code: 57. DB::Exception: synthetic. (TABLE_ALREADY_EXISTS)");
        }
        if sql.starts_with("EXISTS") {
            return ("200 OK", column("result", "UInt8", &[0]));
        }
        if sql.contains("FROM install") && !has_install {
            return refused("Code: 60. DB::Exception: synthetic. (UNKNOWN_TABLE)");
        }
        if sql.contains("install_id") {
            // ClickHouse writes a UUID as two little-endian halves.
            let (high, low) = ID.as_u64_pair();
            let id = [high.to_le_bytes(), low.to_le_bytes()].concat();
            return ("200 OK", column("install_id", "UUID", &id));
        }
        ("200 OK", column("1", "UInt8", &[]))
    }

    #[tokio::test]
    async fn an_install_id_still_loading_is_waited_for_instead_of_read_as_missing() {
        let read = clickhouse_install_id(&loading(true)).await.expect("reads");
        assert_eq!(read, Some(InstallId::from_uuid(ID)));
        let read = clickhouse_install_id(&loading(false)).await.expect("reads");
        assert_eq!(read, None);
    }
}
