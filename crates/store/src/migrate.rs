//! The ClickHouse migration runner and the core migration set.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

use scry_schema::{CoreTable, DataClass, ExtId, Migration, MigrationSet, Sha256Hash, TenantId};
use thiserror::Error;

use crate::clickhouse::{escaped, identifier, literal, refusal_code};
use crate::postgres::{AdvisoryLock, LockKey};
use crate::{
    ClickHouse, ClickHouseError, DatabaseName, InvalidStoredValueError, Password, Postgres,
};

/// The core migrations: every `.sql` file of `migrations/clickhouse`, in name order (`build.rs`).
const CORE: &[Migration] = include!(concat!(env!("OUT_DIR"), "/clickhouse_migrations.rs"));

/// Every core migration that drops a core or raw table, as (migration, table): the runner refuses a
/// migration that drops one this list doesn't name. A file can't change once applied, so the
/// declaration lives here, and each entry says in a comment what brings the table's rows back: a
/// replay, which no runner schedules yet, or nothing, for a table that held no rows, is gone for
/// good or reads another store.
const TABLE_DROPS: &[(&str, &str)] = &[];

/// How the readers' rows arrive, which `ClickHouse::fetch` decodes: 64-bit integers unquoted and
/// instants in ISO 8601 UTC.
pub(crate) const READ_OUTPUT_SETTINGS: &str =
    "output_format_json_quote_64bit_integers = 0, date_time_output_format = 'iso'";

/// The stem's ClickHouse migrations: the raw and core tables, the price dictionaries and the core
/// records views.
pub fn core_migrations() -> MigrationSet {
    let owner = "core".parse().expect("`core` is a valid id");
    MigrationSet::new(owner, CORE)
}

/// A migration run that stopped.
#[derive(Debug, Error)]
pub enum MigrateError {
    /// The store records migrations this binary doesn't know: a newer scry ran against it.
    #[error("the store has migrations this binary doesn't know: {owner} {names:?}")]
    Unknown {
        /// Whose migrations.
        owner: ExtId,
        /// Their names, as the record holds them.
        names: Box<[Box<str>]>,
    },
    /// A migration drops a core or raw table that `TABLE_DROPS` doesn't declare for it, so
    /// nothing says what brings its rows back.
    #[error("migration {owner} {name} drops table {table}, which no declaration names")]
    UndeclaredTableDrop {
        /// Whose migration.
        owner: ExtId,
        /// Its name.
        name: Box<str>,
        /// The table it drops.
        table: Box<str>,
    },
    /// An applied migration's file changed.
    #[error("applied migration {owner} {name} has changed")]
    ChecksumChanged {
        /// Whose migration.
        owner: ExtId,
        /// Its name.
        name: Box<str>,
    },
    /// The record marks a migration as partially applied (`sqlx`'s `success = false`). `sqlx`
    /// never leaves one on Postgres, which applies each file in one transaction, so only a
    /// hand-edited record holds one.
    #[error("migration {owner} {name} is partially applied")]
    PartiallyApplied {
        /// Whose migration.
        owner: ExtId,
        /// Its name.
        name: Box<str>,
    },
    /// A Postgres migration file failed. `sqlx` runs the file and its record in one
    /// transaction, so none of it applied and the next run retries the whole file.
    #[error("migration {owner} {name} failed")]
    File {
        /// Whose migration.
        owner: ExtId,
        /// Its name.
        name: Box<str>,
        /// The store's error.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// A ClickHouse migration statement failed; the next run resumes at it.
    #[error("migration {owner} {name} failed at statement {statement}")]
    Statement {
        /// Whose migration.
        owner: ExtId,
        /// Its name.
        name: Box<str>,
        /// The statement's index, from 0.
        statement: usize,
        /// The store's error.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// ClickHouse's database couldn't be created by [`migrate_clickhouse`].
    #[error("cannot create database {database}")]
    CreateDatabase {
        /// The database.
        database: DatabaseName,
        /// The store's error.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// The runner couldn't take its Postgres advisory lock (`scry.ch_migrations` for
    /// ClickHouse, `sqlx`'s lock on the database for Postgres) or a connection to hold it.
    #[error("cannot take the migration lock")]
    Lock(#[source] Box<dyn Error + Send + Sync>),
    /// The ClickHouse runner's lock ended before a statement, with the session holding it, so
    /// another runner may hold it now; the statement didn't run, and the next run resumes at it.
    #[error("lost the migration lock before migration {owner} {name} statement {statement}")]
    LockLost {
        /// Whose migration.
        owner: ExtId,
        /// Its name.
        name: Box<str>,
        /// The statement's index, from 0.
        statement: usize,
        /// Why the lock's session didn't answer.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// The runner couldn't release its Postgres advisory lock after applying every migration.
    #[error("cannot release the migration lock")]
    Unlock(#[source] Box<dyn Error + Send + Sync>),
    /// The record of applied migrations, ClickHouse's `migrations` or Postgres's
    /// `_sqlx_migrations`, couldn't be created.
    #[error("cannot create the migration progress table")]
    CreateProgressTable(#[source] Box<dyn Error + Send + Sync>),
    /// The record of applied migrations (`migrations`, `_sqlx_migrations`) couldn't be read, or
    /// holds a value no runner writes.
    #[error("cannot read migration progress")]
    ReadProgress(#[source] Box<dyn Error + Send + Sync>),
    /// A table the readers would read has no `tenant_id`, so no row policy could limit them to
    /// the site's tenant. Nothing was granted.
    #[error("table {table} has no tenant_id, so the readers can't be granted it")]
    UntenantedTable {
        /// The table.
        table: Box<str>,
    },
    /// A dictionary holds `tenant_id`: a lookup names its key, which no row policy binds, so the
    /// readers could read any tenant's rows. Nothing was granted.
    #[error("dictionary {dictionary} holds tenant_id, so the readers can't be granted it")]
    TenantDictionary {
        /// The dictionary.
        dictionary: Box<str>,
    },
    /// The site's Postgres feature role couldn't be created, given its password or named to
    /// the migration files.
    #[error("cannot set up the feature role")]
    FeatureRole(#[source] Box<dyn Error + Send + Sync>),
    /// The readers' users, profile, row policies or grants couldn't be set up.
    #[error("cannot set up the readers")]
    GrantReaders(#[source] Box<dyn Error + Send + Sync>),
    /// The runner couldn't record its progress: the ClickHouse runner a statement done or a
    /// migration's end in `migrations`; the Postgres runner an applied file in
    /// `_sqlx_migrations`, the transaction that holds the file and its record included, or the
    /// file's run time after it.
    #[error("cannot record migration progress")]
    RecordProgress(#[source] Box<dyn Error + Send + Sync>),
}

/// Applies every pending migration of `sets` in order, under a Postgres advisory lock, with
/// progress per statement in ClickHouse's `migrations`, then sets up the site's readers.
///
/// It stops before a statement once the session holding the lock has ended, which freed the
/// lock. A mutation counts as done only when `system.mutations` says so. The readers are set up
/// over every table that exists, with `tenant` as the one tenant they read.
///
/// Creates the database and its record first when they don't exist, so a database that comes
/// back empty migrates from the start. Before applying anything it refuses a store that records a
/// migration no set declares, an unknown owner's included, and an applied migration whose file
/// changed, naming the first in `sets` order. A migration a set declares that the record lacks
/// applies even when a later one already has, as when it was written on a branch that merged after
/// the later one. The price dictionaries read Postgres as `postgres`'s feature role, so Postgres
/// migrates first.
pub async fn migrate_clickhouse(
    clickhouse: &ClickHouse,
    postgres: &Postgres,
    sets: &[MigrationSet],
    tenant: TenantId,
) -> Result<(), MigrateError> {
    create_record(clickhouse).await?;
    let lock = postgres
        .lock(&[LockKey::ClickHouseMigrations])
        .await
        .map_err(|e| MigrateError::Lock(e.into()))?;

    // Refuse a record this binary can't continue before applying anything.
    let applied = fetch_applied(clickhouse).await?;
    refuse_unknown(sets, &applied)?;
    refuse_changed(sets, &applied)?;
    refuse_undeclared_drops(sets, TABLE_DROPS)?;

    let source = DictionarySource::new(clickhouse, postgres);
    for set in sets {
        for migration in set.migrations() {
            let progress = progress(&applied, set.owner(), migration);
            apply_migration(clickhouse, &lock, &source, set.owner(), migration, progress).await?;
        }
    }
    grant_readers(clickhouse, tenant).await?;

    clickhouse.clear_cached_metadata().await;
    lock.release()
        .await
        .map_err(|e| MigrateError::Unlock(e.into()))
}

/// A migration a store's record lacks, or holds unfinished, which the next run applies.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PendingMigration {
    /// Whose migration: `postgres` for a Postgres file, else the ClickHouse set's owner.
    pub owner: ExtId,
    /// Its file name without `.sql`.
    pub name: Box<str>,
}

impl fmt::Display for PendingMigration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.owner, self.name)
    }
}

/// Prepares ClickHouse's migration record and returns the migrations this start applies.
///
/// The `migrations` record and its database are created when missing, as [`migrate_clickhouse`]
/// does. The migrations are the Postgres files Postgres's record lacks, then `sets`' ClickHouse
/// migrations ClickHouse's record lacks or holds unfinished, each in run order.
pub async fn prepare_migrations(
    clickhouse: &ClickHouse,
    postgres: &Postgres,
    sets: &[MigrationSet],
) -> Result<Vec<PendingMigration>, MigrateError> {
    let mut pending = postgres.pending_migrations().await?;
    create_record(clickhouse).await?;
    let applied = fetch_applied(clickhouse).await?;
    for set in sets {
        for migration in set.migrations() {
            if is_pending(progress(&applied, set.owner(), migration)) {
                pending.push(PendingMigration {
                    owner: set.owner().clone(),
                    name: migration.name.into(),
                });
            }
        }
    }
    Ok(pending)
}

/// The table in each ClickHouse database where the runner records the migrations applied to it:
/// one row per statement done, keyed by (owner, migration name), the last one finishing it.
/// `FINAL` keeps the row with the most statements done, and of equal counts the last inserted, so
/// a finished row outlasts an unfinished one at the same count, as when a run resumes a migration
/// whose statements were all done. It holds no tenant's data, so no reader is granted it.
///
/// The runner creates it, as `sqlx` creates `_sqlx_migrations`, outside any migration, so a
/// change to its schema is made here in place; an existing table keeps its own.
const CREATE_RECORD: &str = "CREATE TABLE IF NOT EXISTS migrations (
    owner String,
    name String,
    checksum String COMMENT 'the file''s SHA-256, in lowercase hex',
    statements_done UInt32,
    finished_at Nullable(DateTime64(6, 'UTC'))
) ENGINE = ReplacingMergeTree(statements_done) ORDER BY (owner, name)";

/// Creates the database, and the `migrations` record in it, when they don't exist yet.
pub(crate) async fn create_record(clickhouse: &ClickHouse) -> Result<(), MigrateError> {
    clickhouse
        .create_database()
        .await
        .map_err(|e| MigrateError::CreateDatabase {
            database: clickhouse.database().clone(),
            source: e.into(),
        })?;
    let exists = is_table(clickhouse, "migrations")
        .await
        .map_err(|e| MigrateError::ReadProgress(e.into()))?;
    if exists {
        return Ok(());
    }
    clickhouse
        .client
        .query(CREATE_RECORD)
        .execute()
        .await
        .map_err(|e| MigrateError::CreateProgressTable(clickhouse.error(e).into()))
}

/// ClickHouse's error code for a table it doesn't hold.
const UNKNOWN_TABLE: u32 = 60;

/// Whether ClickHouse holds `table`, waiting for it to load. After a start ClickHouse answers, its
/// health check included, before it has loaded its tables, and until then `EXISTS TABLE` and
/// `CREATE TABLE IF NOT EXISTS` take a table for missing. Only a read waits for its table.
pub(crate) async fn is_table(
    clickhouse: &ClickHouse,
    table: &str,
) -> Result<bool, ClickHouseError> {
    let read = clickhouse
        .client
        .query(&format!("SELECT 1 FROM {table} LIMIT 0"))
        .fetch_optional::<u8>()
        .await;
    match read {
        Ok(_) => Ok(true),
        Err(e) if refusal_code(&e) == Some(UNKNOWN_TABLE) => Ok(false),
        Err(e) => Err(clickhouse.error(e)),
    }
}

/// The record of applied migrations, by (owner, name).
type Applied = BTreeMap<(Box<str>, Box<str>), Progress>;

/// What `applied` records of `owner`'s `migration`.
fn progress<'a>(
    applied: &'a Applied,
    owner: &ExtId,
    migration: &Migration,
) -> Option<&'a Progress> {
    applied.get(&(owner.as_str().into(), migration.name.into()))
}

/// Whether a migration with this `progress` still has statements to run.
fn is_pending(progress: Option<&Progress>) -> bool {
    progress.is_none_or(|progress| !progress.is_finished)
}

/// How far the record says a migration got.
#[derive(Debug, ::clickhouse::Row, serde::Deserialize)]
struct Progress {
    owner: String,
    name: String,
    /// The SHA-256 of the file it ran, in lowercase hex ([`checksum`]).
    checksum: String,
    statements_done: u32,
    is_finished: bool,
}

/// Each migration's newest progress in `migrations`.
async fn fetch_applied(clickhouse: &ClickHouse) -> Result<Applied, MigrateError> {
    let rows: Vec<Progress> = clickhouse
        .client
        .query(
            "SELECT owner, name, checksum, statements_done, finished_at IS NOT NULL AS is_finished \
             FROM migrations FINAL ORDER BY owner, name",
        )
        .fetch_all()
        .await
        .map_err(|e| read_progress_error(clickhouse.error(e)))?;
    Ok(rows
        .into_iter()
        .map(|row| ((row.owner.as_str().into(), row.name.as_str().into()), row))
        .collect())
}

/// Records that `owner`'s migration `name`, whose file's [`checksum`] is `checksum`, has
/// `statements_done` of its `statement_count` statements done, which finishes it once they are
/// all done.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
async fn write_progress(
    clickhouse: &ClickHouse,
    owner: &ExtId,
    name: &str,
    checksum: &str,
    statements_done: usize,
    statement_count: usize,
) -> Result<(), MigrateError> {
    let is_finished = statements_done == statement_count;
    let statements_done = u32::try_from(statements_done).expect("a migration has few statements");
    clickhouse
        .client
        .query(
            "INSERT INTO migrations (owner, name, checksum, statements_done, finished_at) \
             SETTINGS async_insert = 0 \
             SELECT {owner:String}, {name:String}, {checksum:String}, {done:UInt32}, \
                 if({finished:Bool}, now64(6), NULL)",
        )
        .param("owner", owner.as_str())
        .param("name", name)
        .param("checksum", checksum)
        .param("done", statements_done)
        .param("finished", is_finished)
        .execute()
        .await
        .map_err(|e| MigrateError::RecordProgress(clickhouse.error(e).into()))
}

/// The PostgreSQL login a price dictionary reads with, which a migration statement names as
/// `${postgres_host}`, `${postgres_port}`, `${postgres_user}`, `${postgres_password}` and
/// `${postgres_database}`: each but the port inside a quoted string. The runner fills them as
/// it runs the statement, so a migration file holds no host or password, and a worktree's
/// dictionary reads its own database.
pub(crate) struct DictionarySource<'a> {
    pub(crate) host: &'a str,
    pub(crate) port: u16,
    pub(crate) user: String,
    pub(crate) password: &'a Password,
    pub(crate) database: &'a DatabaseName,
}

impl<'a> DictionarySource<'a> {
    fn new(clickhouse: &'a ClickHouse, postgres: &'a Postgres) -> Self {
        Self {
            host: &clickhouse.access.postgres_host,
            port: clickhouse.access.postgres_port,
            user: postgres.database().feature_user(),
            password: postgres.feature_password(),
            database: postgres.database(),
        }
    }

    /// `sql` with each placeholder filled.
    pub(crate) fn fill(&self, sql: &str) -> String {
        // A quoted placeholder keeps its quotes, so the value is escaped for inside them.
        [
            ("${postgres_host}", escaped(self.host)),
            ("${postgres_port}", self.port.to_string()),
            ("${postgres_user}", escaped(&self.user)),
            ("${postgres_password}", escaped(self.password.expose())),
            ("${postgres_database}", escaped(self.database.as_str())),
        ]
        .iter()
        .fold(sql.to_owned(), |sql, (placeholder, value)| {
            sql.replace(placeholder, value)
        })
    }
}

/// Who may read a table, by its name's layer prefix, or a records view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Readers {
    /// The reader and the feature reader: core and feature tables, and records views.
    Both,
    /// Only the feature reader: content, such as prompts and tool results, which `query_sql` never
    /// reads.
    Feature,
}

impl Readers {
    /// Who may read `table`; `None` for raw tables and anything else, which no reader reads.
    fn of(table: &str) -> Option<Self> {
        if table.starts_with("core_content_") {
            Some(Self::Feature)
        } else if table.starts_with("core_") || table.starts_with("feat_") {
            Some(Self::Both)
        } else {
            None
        }
    }
}

/// A table or view the grant step reads, whether it holds a `tenant_id` column, and whether it
/// is a view.
#[derive(::clickhouse::Row, serde::Deserialize)]
struct Relation {
    name: String,
    has_tenant: bool,
    is_view: bool,
}

impl Relation {
    /// Who may read it: both readers for a records view, else by its name ([`Readers::of`]).
    fn readers(&self) -> Option<Readers> {
        if self.is_view {
            Some(Readers::Both)
        } else {
            Readers::of(&self.name)
        }
    }
}

/// A dictionary the grant step reads, and whether its key or attributes hold a `tenant_id`.
#[derive(::clickhouse::Row, serde::Deserialize)]
struct Dictionary {
    name: String,
    has_tenant: bool,
}

/// Sets up the site's reader and feature reader: a read-only profile pinning `tenant`, the two
/// users with their passwords, and for each table they may read a row policy on `tenant_id`
/// before its grant, so no grant is ever unpolicied. A records view is granted with no policy of
/// its own: it runs as its reader (`SQL SECURITY INVOKER`), so each table it reads applies that
/// table's policy. Both readers may also read and look up the dictionaries, since a records view
/// prices its lines through them; none of them holds tenant data. Every step is idempotent, so the
/// runner repeats it on every run, and a later migration's table is granted by the same step.
async fn grant_readers(clickhouse: &ClickHouse, tenant: TenantId) -> Result<(), MigrateError> {
    let grant = |e: ClickHouseError| MigrateError::GrantReaders(e.into());
    let database = clickhouse.database();
    let (reader, feature) = (database.reader_user(), database.feature_user());
    let policy = identifier(&database.tenant_policy());

    // Refuse an untenanted table before granting anything.
    let tables: Vec<Relation> = clickhouse
        .fetch_access_rows(
            "SELECT name, name IN (SELECT table FROM system.columns \
                 WHERE database = currentDatabase() AND name = 'tenant_id') AS has_tenant, \
                 engine = 'View' AS is_view \
             FROM system.tables \
             WHERE database = currentDatabase() AND engine != 'Dictionary' ORDER BY name",
        )
        .await
        .map_err(grant)?;
    let granted: Vec<(&Relation, Readers)> = tables
        .iter()
        .filter_map(|table| Some((table, table.readers()?)))
        .collect();
    if let Some((table, _)) = granted.iter().find(|(table, _)| !table.has_tenant) {
        return Err(MigrateError::UntenantedTable {
            table: table.name.as_str().into(),
        });
    }
    let dictionaries: Vec<Dictionary> = clickhouse
        .fetch_access_rows(
            "SELECT name, has(arrayConcat(key.names, attribute.names), 'tenant_id') AS has_tenant \
             FROM system.dictionaries WHERE database = currentDatabase() ORDER BY name",
        )
        .await
        .map_err(grant)?;
    if let Some(dictionary) = dictionaries.iter().find(|dictionary| dictionary.has_tenant) {
        return Err(MigrateError::TenantDictionary {
            dictionary: dictionary.name.as_str().into(),
        });
    }

    // The profile and users, with the current passwords.
    let profile = readers_profile(tenant);
    let mut statements = vec![
        format!("CREATE SETTINGS PROFILE IF NOT EXISTS {reader} {profile}"),
        format!("ALTER SETTINGS PROFILE {reader} {profile}"),
    ];
    for (user, password) in [
        (&reader, &clickhouse.access.reader_password),
        (&feature, &clickhouse.access.feature_password),
    ] {
        let login = format!(
            "IDENTIFIED WITH sha256_password BY {} SETTINGS PROFILE {}",
            literal(password.expose()),
            literal(&reader)
        );
        statements.push(format!("CREATE USER IF NOT EXISTS {user} {login}"));
        statements.push(format!("ALTER USER {user} {login}"));
    }

    // Each table's row policy, then its grant.
    for (table, readers) in &granted {
        let users = match readers {
            Readers::Both => format!("{reader}, {feature}"),
            Readers::Feature => feature.clone(),
        };
        let name = format!("{database}.{}", identifier(&table.name));
        // A view reads under its tables' policies, so one an earlier runner gave it goes.
        if table.is_view {
            statements.push(format!("DROP ROW POLICY IF EXISTS {policy} ON {name}"));
        } else {
            statements.push(format!(
                "CREATE ROW POLICY OR REPLACE {policy} ON {name} \
                 USING tenant_id = toUUID(getSetting('SQL_scry_tenant')) TO {users}"
            ));
        }
        statements.extend(grant_select(table, &name, &users));
    }
    // A view reads the model rules whole, which takes `SELECT`, and looks the prices up.
    for dictionary in &dictionaries {
        statements.push(format!(
            "GRANT SELECT, dictGet ON {database}.{} TO {reader}, {feature}",
            identifier(&dictionary.name)
        ));
    }

    for sql in &statements {
        clickhouse.run_access_statement(sql).await.map_err(grant)?;
    }
    Ok(())
}

/// The statements that grant `users` `SELECT` on `table`, spelled `name`: on every column but a
/// `secret`-class one, which no reader reads, so a table with one is granted column by column, then
/// has its secret columns revoked from a whole-table grant an earlier runner gave. Neither
/// statement takes a granted column away, so a read while another runner grants never fails.
fn grant_select(table: &Relation, name: &str, users: &str) -> Vec<String> {
    let core = CoreTable::ALL
        .iter()
        .find(|core| core.as_str() == table.name.as_str());
    let Some(core) = core.filter(|core| {
        core.columns()
            .any(|column| column.class == DataClass::Secret)
    }) else {
        return vec![format!("GRANT SELECT ON {name} TO {users}")];
    };
    let columns = |picks: fn(DataClass) -> bool| {
        let names: Vec<String> = core
            .columns()
            .filter(|column| picks(column.class))
            .map(|column| identifier(column.name))
            .collect();
        names.join(", ")
    };
    let read = columns(|class| class != DataClass::Secret);
    let secret = columns(|class| class == DataClass::Secret);
    vec![
        format!("GRANT SELECT({read}) ON {name} TO {users}"),
        format!("REVOKE SELECT({secret}) ON {name} FROM {users}"),
    ]
}

/// The `join_algorithm` [`readers_profile`] sets.
pub(crate) const READERS_JOIN_ALGORITHM: &str = "hash";

/// The `max_threads` [`readers_profile`] sets. The Usage page's priced queries took 35 to 70%
/// longer on one thread than on two, and barely less on four or eight.
pub(crate) const READERS_THREADS_MAX: u32 = 2;

/// The settings both reader users run with: read-only, pinned to `tenant`, the range a query sends,
/// the limits of one query, the memory all of one reader's queries may hold at once, its threads,
/// the output formats `fetch` decodes, a single-threaded hash join, and every query in
/// `system.query_log`, which the `default` profile otherwise limits to the slow ones.
///
/// Under `readonly = 1` only `SQL_scry_from` and `SQL_scry_to` change per query; their empty
/// default makes a read that forgets the range fail instead of scanning everything. The default
/// parallel join sizes its tables per thread: a feature query with ten joins over a few hundred
/// rows took 219 MiB with it and 13.6 MiB with this.
fn readers_profile(tenant: TenantId) -> String {
    // A reader's queries together get one query's cap, so any read that runs alone still runs; a
    // wave past it is refused as busy and retried. The two readers' 2 GB beside the idle server can
    // still pass its 3 GiB.
    format!(
        "SETTINGS readonly = 1 CONST, SQL_scry_tenant = {} CONST, \
         SQL_scry_from = '' CHANGEABLE_IN_READONLY, SQL_scry_to = '' CHANGEABLE_IN_READONLY, \
         max_execution_time = 60, max_memory_usage = 1000000000, \
         max_memory_usage_for_user = 1000000000, max_result_rows = 200000, \
         result_overflow_mode = 'throw', max_threads = {READERS_THREADS_MAX}, \
         {READ_OUTPUT_SETTINGS}, join_algorithm = '{READERS_JOIN_ALGORITHM}', \
         log_queries_min_query_duration_ms = 0",
        literal(&tenant.to_string())
    )
}

/// Applies `owner`'s `migration` from its next unfinished statement, as `progress` records it,
/// recording each statement done, while `lock` holds; a finished migration is left as it is.
async fn apply_migration(
    clickhouse: &ClickHouse,
    lock: &AdvisoryLock,
    source: &DictionarySource<'_>,
    owner: &ExtId,
    migration: &Migration,
    progress: Option<&Progress>,
) -> Result<(), MigrateError> {
    if !is_pending(progress) {
        return Ok(());
    }
    let done = progress.map_or(0, |progress| {
        usize::try_from(progress.statements_done).expect("a u32 fits in usize")
    });

    let statements: Vec<&str> = statements(migration.sql).collect();
    // The record keeps the file's SHA-256 to catch a file changed after it applied.
    let checksum = Sha256Hash::of(migration.sql.as_bytes()).to_string();
    for (statement, sql) in statements.iter().enumerate().skip(done) {
        // A lock whose session ended is free for another runner, so the statement mustn't run.
        lock.check_held()
            .await
            .map_err(|e| MigrateError::LockLost {
                owner: owner.clone(),
                name: migration.name.into(),
                statement,
                source: e.into(),
            })?;
        clickhouse
            .run_migration_statement(&source.fill(sql))
            .await
            .map_err(|e| MigrateError::Statement {
                owner: owner.clone(),
                name: migration.name.into(),
                statement,
                source: e.into(),
            })?;
        write_progress(
            clickhouse,
            owner,
            migration.name,
            &checksum,
            statement + 1,
            statements.len(),
        )
        .await?;
    }
    // A migration with no statement left, which the loop never recorded as finished.
    if done >= statements.len() {
        let count = statements.len();
        write_progress(clickhouse, owner, migration.name, &checksum, count, count).await?;
    }
    Ok(())
}

fn read_progress_error(source: impl Into<Box<dyn Error + Send + Sync>>) -> MigrateError {
    MigrateError::ReadProgress(source.into())
}

/// Refuses a migration of `sets` that `applied` records with another checksum, because its file
/// changed after it was applied, naming the first such migration in `sets` order.
fn refuse_changed(sets: &[MigrationSet], applied: &Applied) -> Result<(), MigrateError> {
    let changed = sets.iter().find_map(|set| {
        set.migrations().iter().find_map(|migration| {
            let key = (set.owner().as_str().into(), migration.name.into());
            let progress = applied.get(&key)?;
            (progress.checksum != Sha256Hash::of(migration.sql.as_bytes()).to_string())
                .then(|| (set.owner(), migration.name))
        })
    });
    let Some((owner, name)) = changed else {
        return Ok(());
    };
    Err(MigrateError::ChecksumChanged {
        owner: owner.clone(),
        name: name.into(),
    })
}

/// Refuses `applied` when it records migrations that `sets` doesn't declare, naming the first
/// such owner in owner order: an owner with no set, or a name its set doesn't hold.
fn refuse_unknown(sets: &[MigrationSet], applied: &Applied) -> Result<(), MigrateError> {
    let mut unknown: BTreeMap<&str, Vec<Box<str>>> = BTreeMap::new();
    for (owner, name) in applied.keys() {
        let known = sets
            .iter()
            .find(|set| set.owner().as_str() == &**owner)
            .is_some_and(|set| set.migrations().iter().any(|m| m.name == &**name));
        if !known {
            unknown.entry(owner).or_default().push(name.clone());
        }
    }
    let Some((owner, names)) = unknown.into_iter().next() else {
        return Ok(());
    };
    Err(MigrateError::Unknown {
        owner: owner.parse().map_err(|e| {
            read_progress_error(InvalidStoredValueError::new("migrations", "owner", e))
        })?,
        names: names.into_boxed_slice(),
    })
}

/// Refuses a migration of `sets` that drops a core or raw table (`DROP TABLE core_…` or
/// `raw_…`) that `declared`, [`TABLE_DROPS`] in a run, doesn't name for it, naming the first in
/// `sets` order. Only core migrations declare drops; a feature's migration never drops a core or raw
/// table.
fn refuse_undeclared_drops(
    sets: &[MigrationSet],
    declared: &[(&str, &str)],
) -> Result<(), MigrateError> {
    let core = core_migrations();
    for set in sets {
        let is_core = set.owner() == core.owner();
        for migration in set.migrations() {
            for table in statements(migration.sql).flat_map(words_after_drop_table) {
                let is_declared = is_core && declared.contains(&(migration.name, &table));
                // A quoted name can spell its letters as escapes (`\x63ore_message`).
                let is_core_or_raw =
                    table.starts_with("core_") || table.starts_with("raw_") || table.contains('\\');
                if is_core_or_raw && !is_declared {
                    return Err(MigrateError::UndeclaredTableDrop {
                        owner: set.owner().clone(),
                        name: migration.name.into(),
                        table: table.into(),
                    });
                }
            }
        }
    }
    Ok(())
}

/// The words after the first `DROP [TEMPORARY] TABLE` in `statement`, the names of the tables it
/// drops among them; none when it has none. Text in a comment counts.
fn words_after_drop_table(statement: &str) -> Vec<String> {
    // Errs towards refusing: each comment opener reads as `TABLE`, so a comment after `DROP` can't
    // hide the drop. So a comment right after the word `drop`, even inside another comment, reads
    // as a drop, and a table named only in a comment after a drop counts as dropped.
    let text = ["/*", "--", "#"]
        .iter()
        .fold(statement.to_owned(), |text, opener| {
            text.replace(opener, " TABLE ")
        });
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '\\')
        .filter(|word| !word.is_empty() && !word.eq_ignore_ascii_case("TEMPORARY"))
        .collect();
    let drop = words.windows(2).position(|pair| {
        pair[0].eq_ignore_ascii_case("DROP") && pair[1].eq_ignore_ascii_case("TABLE")
    });
    let after = drop.map_or(&[][..], |drop| &words[drop + 2..]);
    after.iter().map(|&word| word.to_owned()).collect()
}

/// A migration's statements: its text split on each `;` outside a quoted string or identifier
/// and outside a comment, trimmed, without the pieces that hold only comments or whitespace.
/// Statement `k` is the `k`-th piece, which is what `migrations.statements_done` counts.
pub(crate) fn statements(sql: &str) -> impl Iterator<Item = &str> {
    // Where the scanner is: SQL code, inside a quoted string or identifier closed by the byte
    // it holds, or inside a comment.
    #[derive(Clone, Copy)]
    enum At {
        Code,
        Quoted(u8),
        LineComment,
        BlockComment,
    }

    let bytes = sql.as_bytes();
    let mut pieces = Vec::new();
    let (mut start, mut has_code, mut at, mut i) = (0, false, At::Code, 0);
    while let Some(&byte) = bytes.get(i) {
        let next = bytes.get(i + 1).copied();
        match at {
            At::Code => match (byte, next) {
                (b';', _) => {
                    if has_code {
                        pieces.push(sql[start..i].trim());
                    }
                    (start, has_code) = (i + 1, false);
                }
                (b'-', Some(b'-')) => (at, i) = (At::LineComment, i + 1),
                (b'/', Some(b'*')) => (at, i) = (At::BlockComment, i + 1),
                (b'\'' | b'"' | b'`', _) => (at, has_code) = (At::Quoted(byte), true),
                _ => has_code |= !byte.is_ascii_whitespace(),
            },
            // A backslash escapes the next byte, and a doubled quote stands for itself.
            At::Quoted(_) if byte == b'\\' => i += 1,
            At::Quoted(quote) if byte == quote && next == Some(quote) => i += 1,
            At::Quoted(quote) if byte == quote => at = At::Code,
            At::LineComment if byte == b'\n' => at = At::Code,
            At::BlockComment if (byte, next) == (b'*', Some(b'/')) => (at, i) = (At::Code, i + 1),
            At::Quoted(_) | At::LineComment | At::BlockComment => {}
        }
        i += 1;
    }
    if has_code {
        pieces.push(sql[start..].trim());
    }
    pieces.into_iter()
}

#[cfg(test)]
mod tests {
    use scry_schema::{
        CALL_LINE_COLUMNS, CALL_LINE_TABLE, CoreTable, LinkRow, MonitorRunRow, PEOPLE_COLUMNS,
        PEOPLE_TABLE, PipelineRangeRow, RawTable, SESSION_FACT_COLUMNS, SESSION_FACT_TABLE,
        SESSION_STEP_COLUMNS, SESSION_STEP_TABLE, SLOW_THRESHOLD_COLUMNS, SLOW_THRESHOLD_TABLE,
        SessionBlockRow,
    };

    use super::*;
    use crate::{ClickHouseConfig, Password, Target};

    /// A set of `owner`'s holding one migration of `sql`, named `name`.
    fn one_migration(owner: &str, name: &'static str, sql: &'static str) -> MigrationSet {
        let migrations = Box::leak(Box::new([Migration { name, sql }]));
        MigrationSet::new(owner.parse().expect("a valid id"), migrations)
    }

    #[test]
    fn a_core_or_raw_table_drop_needs_its_migrations_declaration() {
        assert!(
            refuse_undeclared_drops(&[core_migrations()], TABLE_DROPS).is_ok(),
            "every embedded drop is declared"
        );
        let declared_name = "20261208000001_rekey";
        let declared = [(declared_name, "core_session_end")];
        let refused = |owner, name, sql| match refuse_undeclared_drops(
            &[one_migration(owner, name, sql)],
            &declared,
        ) {
            Ok(()) => None,
            Err(MigrateError::UndeclaredTableDrop { table, .. }) => Some(table),
            Err(other) => panic!("another refusal: {other}"),
        };
        let name = "20261208000000_test";
        for sql in [
            "ALTER TABLE core_claude_code_request_part DROP COLUMN IF EXISTS kind",
            "ALTER TABLE core_content_claude_code_request_parts DROP COLUMN IF EXISTS kind, \
             DROP COLUMN IF EXISTS hash",
            "DROP TABLE IF EXISTS usage_cost_rollup",
            "DROP INDEX event_id_idx ON core_message",
        ] {
            assert_eq!(refused("core", name, sql), None, "{sql}");
        }
        for (sql, table) in [
            (
                "-- a re-key\nDROP TABLE IF EXISTS core_message",
                "core_message",
            ),
            ("drop table `raw_otel_logs`", "raw_otel_logs"),
            (
                "/* Retire the old table. */ DROP TABLE core_message",
                "core_message",
            ),
            ("DROP TABLE IF EXISTS \"core_message\"", "core_message"),
            ("DROP TABLE IF EXISTS scry.core_message", "core_message"),
            (
                "DROP TABLE IF EXISTS scratch_old UUID '00000000-0000-4000-8000-000000000001', \
                 core_message",
                "core_message",
            ),
            (
                "DROP TABLE IF EXISTS usage_cost_rollup, core_message",
                "core_message",
            ),
            ("DROP TABLE IF EMPTY core_message", "core_message"),
            ("DROP/* x */TABLE core_message", "core_message"),
            ("DROP -- x\nTABLE core_message", "core_message"),
            ("DROP # x\nTABLE core_message", "core_message"),
            ("DROP TEMPORARY TABLE core_message", "core_message"),
            (r"DROP TABLE `\x63ore_message`", r"\x63ore_message"),
            (r"DROP TABLE `core\x5fmessage`", r"core\x5fmessage"),
        ] {
            assert_eq!(refused("core", name, sql).as_deref(), Some(table), "{sql}");
        }
        let drop = "DROP TABLE IF EXISTS core_session_end";
        assert_eq!(refused("core", declared_name, drop), None, "declared");
        assert_eq!(
            refused("core", name, drop).as_deref(),
            Some("core_session_end"),
            "a declaration names one migration"
        );
        assert_eq!(
            refused("latency", declared_name, drop).as_deref(),
            Some("core_session_end"),
            "only core declares a core table's drop"
        );
    }

    /// A client of the install's database on the discard port, where nothing listens.
    fn unreachable_clickhouse() -> ClickHouse {
        let config = ClickHouseConfig {
            url: "http://127.0.0.1:9".to_owned(),
            user: "scry".to_owned(),
            password: Password::new("synthetic"),
            reader_password: Password::new("synthetic-reader"),
            feature_password: Password::new("synthetic-feature"),
            postgres_host: "postgres".to_owned(),
            postgres_port: 5432,
        };
        ClickHouse::new(&config, DatabaseName::for_target(&Target::Install))
    }

    #[tokio::test]
    async fn a_failed_create_database_names_the_database() {
        // Nothing listens, so creating the database fails first.
        let clickhouse = unreachable_clickhouse();
        let database = clickhouse.database().clone();
        let error = migrate_clickhouse(
            &clickhouse,
            &Postgres::unconnected(),
            &[core_migrations()],
            TenantId::from_uuid(uuid::Uuid::from_u128(1)),
        )
        .await
        .expect_err("nothing listens");
        assert_eq!(
            error.to_string(),
            format!("cannot create database {database}")
        );
        assert!(
            matches!(&error, MigrateError::CreateDatabase { database: d, .. } if *d == database),
            "{error:?}"
        );
        assert!(error.source().is_some(), "{error:?}");
    }

    #[tokio::test]
    async fn a_lost_lock_session_stops_the_run_before_the_next_statement() {
        let clickhouse = unreachable_clickhouse();
        let database = clickhouse.database().clone();
        let password = Password::new("synthetic");
        let source = DictionarySource {
            host: "postgres",
            port: 5432,
            user: database.feature_user(),
            password: &password,
            database: &database,
        };
        let owner: ExtId = "core".parse().expect("a valid id");
        // A lock with no session, as one whose session ended.
        let lock = AdvisoryLock::unconnected();
        let error = apply_migration(&clickhouse, &lock, &source, &owner, &CORE[0], None)
            .await
            .expect_err("the lock is lost");
        assert!(
            matches!(error, MigrateError::LockLost { statement: 0, .. }),
            "{error:?}"
        );
    }

    /// The start of a statement that creates a table once.
    const CREATE_TABLE: &str = "CREATE TABLE IF NOT EXISTS ";

    /// The start of a statement that rebuilds a table, replacing it.
    const REPLACE_TABLE: &str = "CREATE OR REPLACE TABLE ";

    /// How a migration creates a table: once, or as a rebuild that replaces it.
    const CREATES: [&str; 2] = [CREATE_TABLE, REPLACE_TABLE];

    /// The last of `statements` that creates or rebuilds `table`.
    fn last_create<'a>(statements: &[&'a str], table: &str) -> &'a str {
        let creates = CREATES.map(|create| format!("{create}{table}\n"));
        statements
            .iter()
            .rfind(|statement| creates.iter().any(|create| statement.contains(create)))
            .copied()
            .expect("every core table is created")
    }

    /// Each table's column names in `ddl`, in order, read from its `CREATE TABLE` or
    /// `CREATE OR REPLACE TABLE` statement; none for a rebuild without a column list, which keeps
    /// the columns its `AS SELECT *` reads.
    fn ddl_columns(ddl: &str) -> Vec<(&str, Vec<&str>)> {
        let mut starts: Vec<usize> = CREATES
            .iter()
            .flat_map(|create| ddl.match_indices(create).map(|(at, _)| at + create.len()))
            .collect();
        starts.sort_unstable();
        starts
            .into_iter()
            .filter_map(|start| {
                let (name, rest) = ddl[start..].split_once('\n').expect("a name line");
                rest.starts_with('(').then_some((name, rest))
            })
            .map(|(name, rest)| {
                let body = rest.split("\n)\n").next().expect("a column list");
                let columns = body
                    .lines()
                    .map(str::trim)
                    .filter(|line| {
                        !line.is_empty()
                            && *line != "("
                            && !line.starts_with("--")
                            && !line.starts_with("INDEX ")
                    })
                    .map(|line| line.split_whitespace().next().expect("a column name"))
                    .collect();
                (name.trim(), columns)
            })
            .collect()
    }

    /// The columns of `table`'s row type, in order.
    fn row_type_columns(table: &str) -> Vec<&'static str> {
        if let Some(core) = CoreTable::ALL.iter().find(|t| t.as_str() == table) {
            return core.columns().map(|c| c.name).collect();
        }
        let own = match table {
            LinkRow::TABLE => LinkRow::COLUMNS,
            PipelineRangeRow::TABLE => PipelineRangeRow::COLUMNS,
            SessionBlockRow::TABLE => SessionBlockRow::COLUMNS,
            MonitorRunRow::TABLE => MonitorRunRow::COLUMNS,
            PEOPLE_TABLE => PEOPLE_COLUMNS,
            CALL_LINE_TABLE => CALL_LINE_COLUMNS,
            SESSION_FACT_TABLE => SESSION_FACT_COLUMNS,
            SESSION_STEP_TABLE => SESSION_STEP_COLUMNS,
            SLOW_THRESHOLD_TABLE => SLOW_THRESHOLD_COLUMNS,
            other => panic!("{other} has no row type"),
        };
        own.iter().map(|c| c.name).collect()
    }

    #[test]
    fn core_tables_match_the_row_types() {
        // The tables the migrations leave, with their columns, replayed statement by statement in
        // file order: `CREATE TABLE`, `CREATE OR REPLACE TABLE`, whose `AS SELECT *` fills the
        // rebuilt table by position, `DROP TABLE IF EXISTS t`, and `ALTER TABLE`'s
        // `RENAME COLUMN IF EXISTS a TO b`, `ADD COLUMN IF NOT EXISTS c <type> AFTER a`,
        // `DROP COLUMN IF EXISTS c`, and `MODIFY COLUMN IF EXISTS c <type>`, `ADD INDEX`,
        // `DROP INDEX`, `MATERIALIZE INDEX`, `MODIFY SETTING`, `RESET SETTING` and
        // `MODIFY COMMENT`, which change no column's name or place.
        let mut schema: Vec<(&str, Vec<&str>)> = Vec::new();
        for statement in CORE[1..]
            .iter()
            .flat_map(|migration| statements(migration.sql))
        {
            let created = ddl_columns(statement);
            if statement.contains(REPLACE_TABLE) {
                schema.retain(|(name, _)| created.iter().all(|(rebuilt, _)| rebuilt != name));
            }
            schema.extend(created);
            let Some(code) = statement
                .lines()
                .find(|line| line.starts_with("ALTER TABLE ") || line.starts_with("DROP TABLE "))
            else {
                continue;
            };
            let words: Vec<&str> = code.trim_end_matches(';').split_whitespace().collect();
            if let ["DROP", "TABLE", "IF", "EXISTS", table] = words.as_slice() {
                schema.retain(|(name, _)| name != table);
                continue;
            }
            let ["ALTER", "TABLE", table, change @ ..] = words.as_slice() else {
                panic!("a statement this test can't replay: {code}");
            };
            // The raw tables, from `CORE[0]`, have no row type, so their changes aren't replayed.
            let Some((_, columns)) = schema.iter_mut().find(|(name, _)| name == table) else {
                let is_raw = RawTable::ALL.iter().any(|raw| raw.as_str() == *table);
                assert!(is_raw, "{table} is altered before it is created");
                continue;
            };
            let at = |columns: &[&str], name: &str| {
                columns
                    .iter()
                    .position(|column| *column == name)
                    .unwrap_or_else(|| panic!("{table} has no column {name}"))
            };
            match change {
                ["RENAME", "COLUMN", "IF", "EXISTS", from, "TO", to] => {
                    let i = at(columns, from);
                    columns[i] = to;
                }
                [
                    "ADD",
                    "COLUMN",
                    "IF",
                    "NOT",
                    "EXISTS",
                    name,
                    ..,
                    "AFTER",
                    after,
                ] => {
                    let i = at(columns, after);
                    columns.insert(i + 1, name);
                }
                // A drop may name a column a first run doesn't have yet: a rename's target that a
                // rerun of an earlier `ADD COLUMN IF NOT EXISTS` would otherwise collide with.
                ["DROP", "COLUMN", "IF", "EXISTS", name] => {
                    columns.retain(|column| column != name);
                }
                ["MODIFY", "COLUMN", "IF", "EXISTS", name, ..] => {
                    at(columns, name);
                }
                ["ADD" | "DROP" | "MATERIALIZE", "INDEX", ..]
                | ["MODIFY" | "RESET", "SETTING", ..]
                | ["MODIFY", "COMMENT", ..] => {}
                other => panic!("an ALTER this test can't replay: {other:?}"),
            }
        }
        let expected: Vec<(&str, Vec<&str>)> = schema
            .iter()
            .map(|&(table, _)| (table, row_type_columns(table)))
            .collect();
        assert_eq!(schema, expected);

        // Every core table is left once.
        let mut names: Vec<&str> = schema.iter().map(|&(table, _)| table).collect();
        names.sort_unstable();
        let mut all: Vec<&str> = CoreTable::ALL
            .iter()
            .map(|table| table.as_str())
            .chain([
                LinkRow::TABLE,
                PipelineRangeRow::TABLE,
                SessionBlockRow::TABLE,
                MonitorRunRow::TABLE,
                PEOPLE_TABLE,
                CALL_LINE_TABLE,
                SESSION_FACT_TABLE,
                SESSION_STEP_TABLE,
                SLOW_THRESHOLD_TABLE,
            ])
            .collect();
        all.sort_unstable();
        assert_eq!(names, all);
    }

    // The existence check looks event ids up with no time bound.
    #[test]
    fn every_core_table_finds_an_event_id_by_its_sort_key_or_an_index() {
        let all: Vec<&str> = CORE
            .iter()
            .flat_map(|migration| statements(migration.sql))
            .collect();
        for table in CoreTable::ALL {
            let last = last_create(&all, table.as_str());
            let indexed = format!(
                "ALTER TABLE {table} ADD INDEX IF NOT EXISTS event_id_idx event_id TYPE bloom_filter"
            );
            assert!(
                last.contains("ORDER BY (tenant_id, event_id")
                    || last.contains("INDEX event_id_idx event_id TYPE bloom_filter")
                    || all.iter().any(|statement| statement.contains(&indexed)),
                "{table}"
            );
        }
    }

    // A point read of content decompresses whole granules, so they are kept small.
    #[test]
    fn every_content_table_reads_by_granules_of_1024_rows_and_1_mib() {
        let all: Vec<&str> = CORE
            .iter()
            .flat_map(|migration| statements(migration.sql))
            .collect();
        for table in CoreTable::ALL
            .iter()
            .filter(|table| table.as_str().starts_with("core_content_"))
        {
            let last = last_create(&all, table.as_str());
            assert!(
                last.contains("index_granularity = 1024")
                    && last.contains("index_granularity_bytes = 1048576"),
                "{table}"
            );
        }
    }

    #[test]
    fn a_dictionary_source_is_filled_and_escaped_inside_its_quotes() {
        let database = DatabaseName::for_target(&Target::Install);
        let password = Password::new(r"it's\x");
        let source = DictionarySource {
            host: "postgres",
            port: 5432,
            user: database.feature_user(),
            password: &password,
            database: &database,
        };
        assert_eq!(
            source.fill(
                "host '${postgres_host}' port ${postgres_port} user '${postgres_user}' \
                 password '${postgres_password}' db '${postgres_database}'"
            ),
            r"host 'postgres' port 5432 user 'scry_feature' password 'it\'s\\x' db 'scry'"
        );
    }

    #[test]
    fn readers_join_with_a_single_threaded_hash_join() {
        let tenant: TenantId = "00000000000000000000000000000001".parse().expect("a UUID");
        assert!(readers_profile(tenant).contains("join_algorithm = 'hash'"));
    }

    // Feature reads are measured from `system.query_log`, so the readers log every query whatever
    // threshold the `default` profile sets.
    #[test]
    fn readers_log_every_query() {
        let tenant: TenantId = "00000000000000000000000000000001".parse().expect("a UUID");
        let profile = readers_profile(tenant);
        assert!(
            profile
                .split(", ")
                .any(|setting| setting == "log_queries_min_query_duration_ms = 0"),
            "{profile}"
        );
    }

    #[test]
    fn readers_are_bounded_in_threads_and_memory() {
        let tenant: TenantId = "00000000000000000000000000000001".parse().expect("a UUID");
        let profile = readers_profile(tenant);
        let settings: Vec<_> = profile.split(", ").collect();
        for bound in [
            "max_threads = 2",
            "max_memory_usage = 1000000000",
            "max_memory_usage_for_user = 1000000000",
        ] {
            assert!(settings.contains(&bound), "{bound} in {profile}");
        }
    }

    #[test]
    fn readers_follow_the_layer_prefix() {
        let cases = [
            ("raw_otel_logs", None),
            ("core_session", Some(Readers::Both)),
            ("core_pipeline_range", Some(Readers::Both)),
            ("core_monitor_run", Some(Readers::Both)),
            ("feat_sessions_views", Some(Readers::Both)),
            ("core_content_messages", Some(Readers::Feature)),
            ("dict_prices", None),
        ];
        for (table, readers) in cases {
            assert_eq!(Readers::of(table), readers, "{table}");
        }
    }

    #[test]
    fn every_core_statement_is_a_create_alter_or_idempotent_drop() {
        for migration in CORE {
            for statement in statements(migration.sql) {
                let code = statement
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty() && !line.starts_with("--"))
                    .unwrap_or_default();
                assert!(
                    code.starts_with("CREATE")
                        || code.starts_with("ALTER")
                        || code.starts_with("DROP TABLE IF EXISTS")
                        // A dictionary's structure can't be altered, only dropped and created.
                        || code.starts_with("DROP DICTIONARY IF EXISTS"),
                    "{}: a statement starts with `{code}`",
                    migration.name
                );
            }
        }
    }

    // The record of every install holds these, so another digest would refuse every migration.
    #[test]
    fn a_checksum_is_the_lowercase_hex_sha256_of_the_file() {
        let raw_tables = CORE
            .iter()
            .find(|m| m.name == "20261228105801_raw_tables")
            .expect("core's first migration");
        assert_eq!(
            Sha256Hash::of(raw_tables.sql.as_bytes()).to_string(),
            "381a93a68a49fe611768b5823aed415445ba173e893f4e6811f91ad37408d04b"
        );
    }

    // `migrations.statements_done` counts the scanner's statements, so a core migration keeps each
    // `;` out of its strings and comments, where a reader would count another statement.
    #[test]
    fn embedded_migrations_split_as_a_plain_split_on_semicolons_does() {
        let plain = |sql: &'static str| -> Vec<&'static str> {
            sql.split(';')
                .map(str::trim)
                .filter(|piece| {
                    piece.lines().any(|line| {
                        !line
                            .split_once("--")
                            .map_or(line, |(code, _)| code)
                            .trim()
                            .is_empty()
                    })
                })
                .collect()
        };
        for migration in CORE {
            let split: Vec<&str> = statements(migration.sql).collect();
            assert_eq!(split, plain(migration.sql), "{}", migration.name);
        }
    }

    #[test]
    fn a_semicolon_splits_only_outside_strings_identifiers_and_comments() {
        let cases: &[(&str, &[&str])] = &[
            ("SELECT 1; SELECT 2", &["SELECT 1", "SELECT 2"]),
            ("SELECT 'a;b'; SELECT 2", &["SELECT 'a;b'", "SELECT 2"]),
            (
                r"SELECT 'it\'s;'; SELECT 2",
                &[r"SELECT 'it\'s;'", "SELECT 2"],
            ),
            (
                "SELECT 'it''s;'; SELECT 2",
                &["SELECT 'it''s;'", "SELECT 2"],
            ),
            ("SELECT \"a;b\"; SELECT 2", &["SELECT \"a;b\"", "SELECT 2"]),
            ("SELECT `a;b`; SELECT 2", &["SELECT `a;b`", "SELECT 2"]),
            (
                "SELECT 1 -- a;b\n; SELECT 2",
                &["SELECT 1 -- a;b", "SELECT 2"],
            ),
            (
                "SELECT 1 /* a;b */; SELECT 2",
                &["SELECT 1 /* a;b */", "SELECT 2"],
            ),
            (
                "-- only;a comment\nSELECT 1",
                &["-- only;a comment\nSELECT 1"],
            ),
            ("/* only */;\n-- comment;\n;  ;SELECT 1;", &["SELECT 1"]),
            (
                "SELECT '-- not a comment'; SELECT '/*'; SELECT 3",
                &["SELECT '-- not a comment'", "SELECT '/*'", "SELECT 3"],
            ),
            (
                "SELECT 'unclosed; SELECT 2",
                &["SELECT 'unclosed; SELECT 2"],
            ),
            ("", &[]),
        ];
        for (sql, expected) in cases {
            let split: Vec<&str> = statements(sql).collect();
            assert_eq!(split, *expected, "{sql:?}");
        }
    }

    proptest::proptest! {
        // Extension migrations will come from spec files: the scanner never panics, and every
        // piece it returns is a trimmed slice of its input.
        #[test]
        fn the_statement_scanner_never_panics(sql in proptest::prelude::any::<String>()) {
            for statement in statements(&sql) {
                proptest::prop_assert!(sql.contains(statement));
                proptest::prop_assert_eq!(statement, statement.trim());
            }
        }
    }
}
