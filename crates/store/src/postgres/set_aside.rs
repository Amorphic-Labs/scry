//! Keeping the database a restore replaces, under another name, until the restored one has
//! started.

use sqlx::{AssertSqlSafe, Connection as _, PgConnection};
use thiserror::Error;

use crate::{DatabaseName, Postgres, PostgresConfig};

/// Setting a database aside, putting it back or dropping it failed, at the step the variant names.
#[derive(Debug, Error)]
pub enum SetAsideError {
    /// The `postgres` maintenance database refused the connection, or couldn't close it.
    #[error("cannot connect to the maintenance database")]
    Connect(#[source] sqlx::Error),
    /// Whether a database exists couldn't be read.
    #[error("cannot read whether database {database} exists")]
    Read {
        /// The database.
        database: Box<str>,
        /// Postgres's error.
        #[source]
        source: sqlx::Error,
    },
    /// A database couldn't be renamed.
    #[error("cannot rename database {database}")]
    Rename {
        /// The database.
        database: Box<str>,
        /// Postgres's error.
        #[source]
        source: sqlx::Error,
    },
    /// A database couldn't be dropped.
    #[error("cannot drop database {database}")]
    Drop {
        /// The database.
        database: Box<str>,
        /// Postgres's error.
        #[source]
        source: sqlx::Error,
    },
}

impl Postgres {
    /// Moves `database` out of a restored one's way and keeps it, for [`Self::put_back`]. When an
    /// earlier restore already keeps one, that one stays, and `database`, which never started, is
    /// dropped. Its feature role stays, since the kept database's grants name it.
    pub async fn set_aside(
        config: &PostgresConfig,
        database: &DatabaseName,
    ) -> Result<(), SetAsideError> {
        let mut admin = Admin::connect(config).await?;
        let (name, kept) = (database.as_str(), kept_name(database));
        if admin.has(&kept).await? {
            admin.drop(name).await?;
        } else if admin.has(name).await? {
            admin.rename(name, &kept).await?;
        }
        admin.close().await
    }

    /// Puts the database [`Self::set_aside`] kept back in `database`'s place; changes nothing when
    /// it kept none, as when the restore stopped before it came to Postgres.
    pub async fn put_back(
        config: &PostgresConfig,
        database: &DatabaseName,
    ) -> Result<(), SetAsideError> {
        let mut admin = Admin::connect(config).await?;
        let kept = kept_name(database);
        if admin.has(&kept).await? {
            admin.drop(database.as_str()).await?;
            admin.rename(&kept, database.as_str()).await?;
        }
        admin.close().await
    }

    /// Drops the database [`Self::set_aside`] kept, if any.
    pub async fn drop_set_aside(
        config: &PostgresConfig,
        database: &DatabaseName,
    ) -> Result<(), SetAsideError> {
        let mut admin = Admin::connect(config).await?;
        admin.drop(&kept_name(database)).await?;
        admin.close().await
    }
}

/// The name `database` is kept under, no longer than its feature role's, which Postgres takes whole.
fn kept_name(database: &DatabaseName) -> String {
    format!("{database}_before")
}

/// A connection to the `postgres` maintenance database. A database name is `[a-z0-9_]` only
/// ([`DatabaseName`]), so a statement needs no quoting.
struct Admin(PgConnection);

impl Admin {
    async fn connect(config: &PostgresConfig) -> Result<Self, SetAsideError> {
        PgConnection::connect_with(&config.connect_options().database("postgres"))
            .await
            .map(Self)
            .map_err(SetAsideError::Connect)
    }

    async fn has(&mut self, database: &str) -> Result<bool, SetAsideError> {
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1)")
            .bind(database)
            .fetch_one(&mut self.0)
            .await
            .map_err(|source| SetAsideError::Read {
                database: database.into(),
                source,
            })
    }

    /// Ends `database`'s open connections, which Postgres asks for, then renames it.
    async fn rename(&mut self, database: &str, to: &str) -> Result<(), SetAsideError> {
        let error = |source| SetAsideError::Rename {
            database: database.into(),
            source,
        };
        sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1")
            .bind(database)
            .execute(&mut self.0)
            .await
            .map_err(error)?;
        sqlx::query(AssertSqlSafe(format!(
            "ALTER DATABASE {database} RENAME TO {to}"
        )))
        .execute(&mut self.0)
        .await
        .map_err(error)?;
        Ok(())
    }

    async fn drop(&mut self, database: &str) -> Result<(), SetAsideError> {
        sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {database} WITH (FORCE)"
        )))
        .execute(&mut self.0)
        .await
        .map_err(|source| SetAsideError::Drop {
            database: database.into(),
            source,
        })?;
        Ok(())
    }

    async fn close(self) -> Result<(), SetAsideError> {
        self.0.close().await.map_err(SetAsideError::Connect)
    }
}
