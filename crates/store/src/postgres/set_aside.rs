//! Keeping the database a restore replaces, under another name, until the restored one has
//! started, and a note on the restored one until then.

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
    /// The note on a database couldn't be read or written.
    #[error("cannot read or write the note on database {database}")]
    Note {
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
    /// The name [`Self::set_aside`] keeps `database` under, no longer than its feature role's, which
    /// Postgres takes whole.
    pub fn set_aside_name(database: &DatabaseName) -> String {
        format!("{database}_before")
    }

    /// Moves `database` out of a restored one's way and keeps it, for [`Self::put_back`]. When an
    /// earlier restore already keeps one, that one stays, and `database`, which never started, is
    /// dropped. Its feature role stays, since the kept database's grants name it.
    pub async fn set_aside(
        config: &PostgresConfig,
        database: &DatabaseName,
    ) -> Result<(), SetAsideError> {
        let mut admin = Admin::connect(config).await?;
        let (name, kept) = (database.as_str(), Self::set_aside_name(database));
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
        let kept = Self::set_aside_name(database);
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
        admin.drop(&Self::set_aside_name(database)).await?;
        admin.close().await
    }

    /// The note on `database`; `None` without one or without the database.
    pub async fn read_note(
        config: &PostgresConfig,
        database: &DatabaseName,
    ) -> Result<Option<String>, SetAsideError> {
        let mut admin = Admin::connect(config).await?;
        let note: Option<Option<String>> = sqlx::query_scalar(
            "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = $1",
        )
        .bind(database.as_str())
        .fetch_optional(&mut admin.0)
        .await
        .map_err(|source| note_error(database, source))?;
        admin.close().await?;
        Ok(note.flatten())
    }

    /// Leaves `note` on `database`, or takes it off. It is the database's comment: it can precede a
    /// dump of any version, moves with the database when that is set aside, and is in no backup.
    pub async fn write_note(
        config: &PostgresConfig,
        database: &DatabaseName,
        note: Option<&str>,
    ) -> Result<(), SetAsideError> {
        let mut admin = Admin::connect(config).await?;
        // A comment takes no bound value, so Postgres quotes it.
        let comment: String =
            sqlx::query_scalar("SELECT format('COMMENT ON DATABASE %I IS %L', $1, $2)")
                .bind(database.as_str())
                .bind(note)
                .fetch_one(&mut admin.0)
                .await
                .map_err(|source| note_error(database, source))?;
        sqlx::query(AssertSqlSafe(comment))
            .execute(&mut admin.0)
            .await
            .map_err(|source| note_error(database, source))?;
        admin.close().await
    }
}

fn note_error(database: &DatabaseName, source: sqlx::Error) -> SetAsideError {
    SetAsideError::Note {
        database: database.as_str().into(),
        source,
    }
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
