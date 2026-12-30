//! The MCP unit's store calls: `query_sql` as the site's reader user, and the tables it reads.

use std::error::Error;
use std::fmt::Write as _;
use std::time::Duration;

use clickhouse::Row;
use scry_query::{Param, TimeRange};
use scry_schema::{ReadStats, TenantId};
use serde::Deserialize;
use thiserror::Error;
use tracing::debug;
use uuid::Uuid;

use crate::clickhouse::{
    NoReaderTurnError, ReaderPool, TRANSIENT_CODES, bind, message_code, with_range_settings,
};
use crate::{CheckReaderTenantError, ClickHouse, ClickHouseError, DatabaseName};

/// How much of an answer `query_sql` keeps, and how long it waits for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SqlLimits {
    /// The most rows an answer keeps.
    pub rows: usize,
    /// The most bytes of ClickHouse's answer text an answer keeps, the column names included.
    pub bytes: usize,
    /// How long the call may take, from the check of the reader's tenant to the answer's end.
    pub timeout: Duration,
}

/// What a `query_sql` query answered: its columns and the rows that fit the limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlAnswer {
    /// The column names, in the query's order.
    pub columns: Vec<String>,
    /// Each column's ClickHouse type, such as `DateTime64(9, 'UTC')`, in the order of `columns`.
    pub column_types: Box<[Box<str>]>,
    /// Each row's values as JSON, in the order of `columns`. A `FixedString` value, alone or in
    /// a `Nullable`, `LowCardinality` or `Array`, is its bytes as lowercase hex; any other
    /// string's bytes that aren't UTF-8 read as U+FFFD.
    pub rows: Vec<Vec<serde_json::Value>>,
    /// Whether the answer went past the row or byte limit, so its later rows were dropped.
    pub is_truncated: bool,
    /// What ClickHouse reported reading, from the query's last progress line: for an answer
    /// cut short, up to where it was cut; `None` when no progress line came.
    pub read: Option<ReadStats>,
}

/// A table the site's reader may read, as `system.tables` lists it to the reader.
#[derive(Clone, Debug, PartialEq, Eq, Row, Deserialize)]
pub struct ReadableTable {
    /// Its name, as the SQL writes it.
    pub name: String,
    /// Its engine, such as `MergeTree` or `View`.
    pub engine: String,
    /// Its sorting key; empty for a view.
    pub sorting_key: String,
    /// Its comment; empty when it has none.
    pub comment: String,
}

/// A column of a table the site's reader may read, as `system.columns` lists it to the reader.
#[derive(Clone, Debug, PartialEq, Eq, Row, Deserialize)]
pub struct ReadableColumn {
    /// The table it belongs to.
    pub table: String,
    /// Its name, as the SQL writes it.
    pub name: String,
    /// Its ClickHouse type, such as `LowCardinality(String)`.
    pub r#type: String,
    /// Its comment; empty when it has none.
    pub comment: String,
}

/// Why a `query_sql` query gave no rows.
#[derive(Debug, Error)]
pub enum QuerySqlError {
    /// Reading which tenant the site's reader is pinned to failed.
    #[error("cannot check the reader's tenant on database {database}")]
    CheckReader {
        /// The database.
        database: DatabaseName,
        /// The driver's error.
        #[source]
        source: clickhouse::error::Error,
    },
    /// A parameter couldn't be bound.
    #[error("cannot bind a query's parameter on database {database}")]
    Bind {
        /// The database.
        database: DatabaseName,
        /// Why: an instant past what ClickHouse's `Int64` nanoseconds hold.
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },
    /// The site's reader reads another tenant than the caller's, so its rows aren't the
    /// caller's.
    #[error("the reader of database {database} doesn't read tenant {tenant}")]
    OtherTenant {
        /// The database.
        database: DatabaseName,
        /// The caller's tenant.
        tenant: TenantId,
    },
    /// ClickHouse refused or failed the SQL: an access, syntax or type error, or a limit of
    /// the reader's. `message` is ClickHouse's own text, meant for whoever wrote the SQL.
    #[error("ClickHouse refused a query on database {database}")]
    Refused {
        /// The database.
        database: DatabaseName,
        /// The error's code, which ClickHouse's message opens with; `None` when it names none.
        code: Option<ErrorCode>,
        /// ClickHouse's error message.
        message: String,
    },
    /// The query waited for a reader turn until the wait ran out and never ran.
    #[error("cannot get a reader turn for a query on database {database}")]
    WaitForTurn {
        /// The database.
        database: DatabaseName,
        /// The wait that ran out.
        #[source]
        source: NoReaderTurnError,
    },
    /// The call ran past its timeout; ClickHouse was told to stop the query.
    #[error("a query on database {database} ran past {timeout:?}")]
    TimedOut {
        /// The database.
        database: DatabaseName,
        /// The timeout it ran past.
        timeout: Duration,
    },
    /// The connection broke while the answer was read.
    #[error("cannot read a query's answer on database {database}")]
    Read {
        /// The database.
        database: DatabaseName,
        /// The driver's error.
        #[source]
        source: clickhouse::error::Error,
    },
    /// A line of the answer isn't `JSONCompactEachRowWithProgress`, which happens when the SQL
    /// picks another format with a `FORMAT` clause.
    #[error("cannot decode a query's answer on database {database}")]
    Decode {
        /// The database.
        database: DatabaseName,
        /// Which line broke the format, and how.
        #[source]
        source: DecodeAnswerError,
    },
}

impl From<CheckReaderTenantError> for QuerySqlError {
    fn from(err: CheckReaderTenantError) -> Self {
        match err {
            CheckReaderTenantError::Read { database, source } => {
                Self::CheckReader { database, source }
            }
            CheckReaderTenantError::OtherTenant { database, tenant } => {
                Self::OtherTenant { database, tenant }
            }
        }
    }
}

/// A ClickHouse error code, the number its error message opens with (`Code: 164.`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ErrorCode(pub u32);

impl ErrorCode {
    /// `READONLY`: the user may not change a setting, as the read-only reader may not.
    pub const READONLY: Self = Self(164);

    /// The code `message` opens with, if it names one.
    fn of(message: &str) -> Option<Self> {
        message_code(message).map(Self)
    }

    /// Whether ClickHouse refused for load: the same query may pass once other work finishes.
    pub fn is_load(self) -> bool {
        TRANSIENT_CODES.contains(&self.0)
    }
}

/// How a line of an answer broke `JSONCompactEachRowWithProgress`.
#[derive(Debug, Error)]
pub enum DecodeAnswerError {
    /// The line isn't JSON of one of the format's lines.
    #[error("a line isn't one of the format's")]
    Json(#[source] serde_json::Error),
    /// A line the format writes only after the rows, such as totals, came before the column
    /// names.
    #[error("a line after the rows before the column names")]
    LineAfterRowsBeforeColumnNames,
    /// A progress line ran past 4 KiB; ClickHouse's are under 200 bytes.
    #[error("a progress line too long")]
    ProgressLineTooLong,
    /// The answer's last line has no newline.
    #[error("a last line without a newline")]
    LastLineUnended,
    /// The answer ended, or passed its limits, before its column names.
    #[error("no column names within the limits")]
    NoColumnNames,
    /// The column names came twice.
    #[error("a second line of column names")]
    SecondColumnNames,
    /// A row came before the column names.
    #[error("a row before the column names")]
    RowBeforeColumnNames,
}

impl ClickHouse {
    /// Runs `sql`, one read-only statement written by an MCP client or a monitor, with
    /// `params` bound, as the site's reader user, whose grants, profile and row policies confine it
    /// to `tenant`'s rows in core and feature tables and records views, the views reading `range`.
    /// Keeps the rows that fit `limits` and stops reading there; a query cut short, or still
    /// running when the call passes `limits.timeout`, is killed. `query_id` names the query in
    /// ClickHouse, so it must be unique.
    pub async fn query_sql(
        &self,
        tenant: TenantId,
        sql: &str,
        params: &[Param],
        range: TimeRange,
        query_id: Uuid,
        limits: SqlLimits,
    ) -> Result<SqlAnswer, QuerySqlError> {
        // The turn is taken before the timeout starts, so the query's time limit is its own.
        let turn = self
            .wait_for_reader_turn(ReaderPool::Shared, query_id)
            .await
            .map_err(|source| QuerySqlError::WaitForTurn {
                database: self.database().clone(),
                source,
            })?;
        let run = async {
            self.check_reader_tenant(tenant).await?;
            self.read_answer(sql, params, range, query_id, limits).await
        };
        let answer = tokio::time::timeout(limits.timeout, run)
            .await
            .unwrap_or_else(|_elapsed| {
                Err(QuerySqlError::TimedOut {
                    database: self.database().clone(),
                    timeout: limits.timeout,
                })
            });

        // Dropping the request doesn't stop a read-only query on the server, so a query whose
        // answer wasn't read to its end is killed.
        let is_left_running = match &answer {
            Ok(answer) => answer.is_truncated,
            Err(
                QuerySqlError::TimedOut { .. }
                | QuerySqlError::Read { .. }
                | QuerySqlError::Decode { .. },
            ) => true,
            Err(
                QuerySqlError::CheckReader { .. }
                | QuerySqlError::Bind { .. }
                | QuerySqlError::OtherTenant { .. }
                | QuerySqlError::Refused { .. }
                | QuerySqlError::WaitForTurn { .. },
            ) => false,
        };
        // The answer stands either way: its rows were read, and a kill that timed out was sent.
        if is_left_running && let Err(err) = self.kill(query_id).await {
            debug!(%query_id, error = &err as &dyn Error, "cannot stop a query_sql query");
        }
        turn.end();
        answer
    }

    /// The tables of this database the site's reader may read, by name: its grants decide
    /// what `system.tables` shows it.
    pub async fn fetch_tables(&self) -> Result<Vec<ReadableTable>, ClickHouseError> {
        self.reader
            .query(
                "SELECT name, engine, sorting_key, comment FROM system.tables \
                 WHERE database = currentDatabase() ORDER BY name",
            )
            .fetch_all()
            .await
            .map_err(|e| self.error(e))
    }

    /// The columns of [`Self::fetch_tables`], by table and then in each table's order.
    pub async fn fetch_columns(&self) -> Result<Vec<ReadableColumn>, ClickHouseError> {
        self.reader
            .query(
                "SELECT table, name, type, comment FROM system.columns \
                 WHERE database = currentDatabase() ORDER BY table, position",
            )
            .fetch_all()
            .await
            .map_err(|e| self.error(e))
    }

    /// Reads `sql`'s answer over `range`, with `params` bound, as
    /// `JSONCompactEachRowWithProgress` until it ends or passes `limits`' rows or bytes.
    async fn read_answer(
        &self,
        sql: &str,
        params: &[Param],
        range: TimeRange,
        query_id: Uuid,
        limits: SqlLimits,
    ) -> Result<SqlAnswer, QuerySqlError> {
        let line_error = |error| match error {
            LineError::Decode(source) => QuerySqlError::Decode {
                database: self.database().clone(),
                source,
            },
            LineError::Exception(message) => QuerySqlError::Refused {
                database: self.database().clone(),
                code: ErrorCode::of(&message),
                message,
            },
        };
        // Raw, so a `?` in the client's SQL isn't taken for a bind placeholder; `params` bind
        // ClickHouse's own `{name:Type}` placeholders.
        let query =
            bind(self.reader.query_raw(sql), params).map_err(|source| QuerySqlError::Bind {
                database: self.database().clone(),
                source: source.into(),
            })?;
        let mut cursor = with_range_settings(query, range)
            .with_setting("query_id", query_id.to_string())
            .fetch_bytes("JSONCompactEachRowWithProgress")
            .map_err(|e| self.answer_error(e))?;
        let mut answer = DecodedAnswer::default();
        while !answer.is_truncated {
            let Some(chunk) = cursor.next().await.map_err(|e| self.answer_error(e))? else {
                break;
            };
            answer.decode_chunk(&chunk, limits).map_err(line_error)?;
        }
        answer.finish().map_err(line_error)
    }

    /// The error of the caller's statement: ClickHouse's refusal, or a read that broke.
    fn answer_error(&self, source: clickhouse::error::Error) -> QuerySqlError {
        let database = self.database().clone();
        match source {
            clickhouse::error::Error::BadResponse(message) => QuerySqlError::Refused {
                database,
                code: ErrorCode::of(&message),
                message,
            },
            source => QuerySqlError::Read { database, source },
        }
    }
}

/// One line of a `JSONCompactEachRowWithProgress` answer that the answer reads, named by the one
/// key it holds; any other key is another format's.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Line {
    Progress(Progress),
    Meta(Vec<ColumnMeta>),
    Row(Vec<serde_json::Value>),
    Exception(String),
}

/// How the lines that ClickHouse writes after the rows start: totals, extremes and the row counts
/// before a limit or an aggregation. An answer drops them as they arrive, unread.
const SKIPPED_STARTS: [&[u8]; 6] = [
    b"{\"totals\":",
    b"{\"min\":",
    b"{\"max\":",
    b"{\"extremes\":",
    b"{\"rows_before_limit_at_least\":",
    b"{\"rows_before_aggregation\":",
];

/// How a progress line starts. It doesn't count toward the byte limit.
const PROGRESS_START: &[u8] = b"{\"progress\":";

/// The most bytes of an unfinished progress line an answer holds; ClickHouse's are under 200.
const PROGRESS_LINE_MAX_BYTES: usize = 4096;

/// A progress line's counts, which ClickHouse quotes.
#[derive(Debug, Deserialize)]
struct Progress {
    #[serde(deserialize_with = "quoted")]
    read_rows: u64,
    #[serde(deserialize_with = "quoted")]
    read_bytes: u64,
    #[serde(deserialize_with = "quoted")]
    elapsed_ns: u64,
}

/// A column of the answer's meta line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ColumnMeta {
    name: String,
    /// The column's ClickHouse type. It is required, so another format's line holding only a
    /// name isn't taken for the column names.
    #[serde(rename = "type")]
    column_type: Box<str>,
}

/// A quoted integer.
fn quoted<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let text = String::deserialize(deserializer)?;
    text.parse().map_err(serde::de::Error::custom)
}

/// Whether a ClickHouse type holds `FixedString`s, alone or in a `Nullable`, `LowCardinality`
/// or `Array`.
fn is_fixed_string(column_type: &str) -> bool {
    let mut inner = column_type;
    while let Some(rest) = ["Nullable(", "LowCardinality(", "Array("]
        .iter()
        .find_map(|wrapper| inner.strip_prefix(wrapper))
    {
        inner = rest;
    }
    inner.starts_with("FixedString(")
}

/// The bytes a string of one char per byte holds. ClickHouse escapes U+2028 and U+2029 as
/// ` ` and ` `, so those arrive as one char each and go back to their UTF-8.
fn raw_bytes(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    for character in text.chars() {
        match u8::try_from(character) {
            Ok(byte) => bytes.push(byte),
            Err(_) => bytes.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    bytes
}

/// A string of one char per byte as UTF-8 text, with bytes that aren't UTF-8 as U+FFFD.
fn utf8_text(text: &str) -> String {
    String::from_utf8_lossy(&raw_bytes(text)).into_owned()
}

/// A cell read one char per byte, with its strings as lowercase hex when `is_hex` and as UTF-8
/// text otherwise.
fn decoded_cell(cell: serde_json::Value, is_hex: bool) -> serde_json::Value {
    use serde_json::Value;
    match cell {
        Value::String(text) if is_hex => Value::String(raw_bytes(&text).iter().fold(
            String::with_capacity(text.len() * 2),
            |mut hex, byte| {
                write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
                hex
            },
        )),
        Value::String(text) => Value::String(utf8_text(&text)),
        Value::Array(cells) => Value::Array(
            cells
                .into_iter()
                .map(|cell| decoded_cell(cell, is_hex))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, cell)| (utf8_text(&key), decoded_cell(cell, is_hex)))
                .collect(),
        ),
        scalar @ (Value::Null | Value::Bool(_) | Value::Number(_)) => scalar,
    }
}

/// Why a line of the answer ended it.
#[derive(Debug)]
enum LineError {
    /// It isn't this format's: the SQL picked another with a `FORMAT` clause.
    Decode(DecodeAnswerError),
    /// ClickHouse failed the query after its answer began, with this message.
    Exception(String),
}

/// A `JSONCompactEachRowWithProgress` answer as it arrives: the lines decoded so far (progress,
/// the column names, then a JSON array per row) and the start of the next one.
#[derive(Debug, Default)]
struct DecodedAnswer {
    columns: Option<Vec<ColumnMeta>>,
    rows: Vec<Vec<serde_json::Value>>,
    read: Option<ReadStats>,
    /// The size of the column and row lines decoded so far.
    size_bytes: usize,
    /// The start of a line whose end hasn't arrived yet; empty while a skipped line is dropped.
    pending: Vec<u8>,
    /// Whether the line being read is one the answer drops unread.
    is_skipping_line: bool,
    /// Whether the answer passed its limits, so its later lines are dropped.
    is_truncated: bool,
}

impl DecodedAnswer {
    /// Decodes each line `chunk` ends and keeps the rest for the next chunk, until the answer
    /// passes `limits`. It holds at most `limits.bytes` of the lines that count toward it, plus
    /// one chunk and [`PROGRESS_LINE_MAX_BYTES`].
    fn decode_chunk(&mut self, chunk: &[u8], limits: SqlLimits) -> Result<(), LineError> {
        for part in chunk.split_inclusive(|&byte| byte == b'\n') {
            let is_line_end = part.ends_with(b"\n");
            if !self.is_skipping_line {
                self.pending.extend_from_slice(part);
                self.is_skipping_line = self.is_skipped_line();
                // This format writes the lines it drops only after the column names, so one
                // before them is another format's.
                if self.is_skipping_line && self.columns.is_none() {
                    return Err(LineError::Decode(
                        DecodeAnswerError::LineAfterRowsBeforeColumnNames,
                    ));
                }
            }

            if self.is_skipping_line {
                self.pending.clear();
            } else if is_line_end {
                // Taken and put back, so the buffer keeps its capacity across lines.
                let line = std::mem::take(&mut self.pending);
                self.push(&line, limits)?;
                self.pending = line;
                self.pending.clear();
            } else {
                self.check_unfinished(limits)?;
            }

            if is_line_end {
                self.is_skipping_line = false;
            }
            if self.is_truncated {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Whether the line being read starts as one the answer drops.
    fn is_skipped_line(&self) -> bool {
        SKIPPED_STARTS
            .iter()
            .any(|start| self.pending.starts_with(start))
    }

    /// Ends the answer when the unfinished line can't fit: a progress line past
    /// [`PROGRESS_LINE_MAX_BYTES`] is another format's, and any other line past the byte limit
    /// ends the answer without being read whole.
    fn check_unfinished(&mut self, limits: SqlLimits) -> Result<(), LineError> {
        if self.pending.starts_with(PROGRESS_START) {
            return if self.pending.len() > PROGRESS_LINE_MAX_BYTES {
                Err(LineError::Decode(DecodeAnswerError::ProgressLineTooLong))
            } else {
                Ok(())
            };
        }
        // A start too short to tell may yet be a line that doesn't count.
        let may_be_uncounted = SKIPPED_STARTS
            .iter()
            .chain([&PROGRESS_START])
            .any(|start| start.starts_with(&self.pending));
        self.is_truncated =
            !may_be_uncounted && self.size_bytes + self.pending.len() > limits.bytes;
        Ok(())
    }

    /// The answer, once its lines stop: at its end, or where it passed the limits.
    fn finish(self) -> Result<SqlAnswer, LineError> {
        // Every line of this format ends in a newline, and the column names come first.
        let is_line_open = !self.pending.is_empty() || self.is_skipping_line;
        if is_line_open && !self.is_truncated {
            return Err(LineError::Decode(DecodeAnswerError::LastLineUnended));
        }
        let Some(columns) = self.columns else {
            return Err(LineError::Decode(DecodeAnswerError::NoColumnNames));
        };
        let (columns, column_types): (Vec<String>, Vec<Box<str>>) = columns
            .into_iter()
            .map(|column| (column.name, column.column_type))
            .unzip();
        Ok(SqlAnswer {
            columns,
            column_types: column_types.into_boxed_slice(),
            rows: self.rows,
            is_truncated: self.is_truncated,
            read: self.read,
        })
    }

    /// Decodes `line`, unless it is a row or the column names past `limits`, which ends the
    /// answer.
    fn push(&mut self, line: &[u8], limits: SqlLimits) -> Result<(), LineError> {
        // ClickHouse writes a string's bytes as they are, so binary values such as a
        // `FixedString` id aren't UTF-8. One char per byte keeps every byte through the JSON
        // parse, for each column to decode by its type.
        let text: String = line.iter().copied().map(char::from).collect();
        let parsed: Line = serde_json::from_str(&text)
            .map_err(|source| LineError::Decode(DecodeAnswerError::Json(source)))?;
        match parsed {
            Line::Exception(message) => return Err(LineError::Exception(utf8_text(&message))),
            Line::Progress(progress) => {
                self.read = Some(ReadStats {
                    rows_read: progress.read_rows,
                    bytes_read: progress.read_bytes,
                    elapsed: Duration::from_nanos(progress.elapsed_ns),
                });
            }
            // Another format's lines can hold a `meta` or `row` key too, but this format writes
            // the column names once, before any row.
            Line::Meta(_) if self.columns.is_some() => {
                return Err(LineError::Decode(DecodeAnswerError::SecondColumnNames));
            }
            Line::Row(_) if self.columns.is_none() => {
                return Err(LineError::Decode(DecodeAnswerError::RowBeforeColumnNames));
            }
            Line::Meta(_) | Line::Row(_) if self.size_bytes + line.len() > limits.bytes => {
                self.is_truncated = true;
            }
            Line::Meta(columns) => {
                let columns = columns
                    .into_iter()
                    .map(|column| ColumnMeta {
                        name: utf8_text(&column.name),
                        column_type: utf8_text(&column.column_type).into(),
                    })
                    .collect();
                self.columns = Some(columns);
                self.size_bytes += line.len();
            }
            Line::Row(_) if self.rows.len() == limits.rows => self.is_truncated = true,
            Line::Row(row) => {
                let columns = self.columns.as_deref().unwrap_or_default();
                let row = row
                    .into_iter()
                    .enumerate()
                    .map(|(index, cell)| {
                        let is_hex = columns
                            .get(index)
                            .is_some_and(|column| is_fixed_string(&column.column_type));
                        decoded_cell(cell, is_hex)
                    })
                    .collect();
                self.rows.push(row);
                self.size_bytes += line.len();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::DateTime;

    use uuid::Uuid;

    use super::*;
    use crate::clickhouse::KILL_TIMEOUT;
    use crate::test_util::{
        TestStores, assert_killed, clickhouse_config, random, running_count, site_tenant,
    };
    use crate::{ClickHouseConfig, Password, Target};

    /// A range to send with the tests' queries, none of which reads a view.
    fn range() -> TimeRange {
        TimeRange::new(
            DateTime::UNIX_EPOCH,
            DateTime::UNIX_EPOCH + chrono::TimeDelta::days(1),
        )
        .expect("a valid range")
    }

    /// The limits of the tests; a test of one limit overrides it.
    const LIMITS: SqlLimits = SqlLimits {
        rows: 1000,
        bytes: 4 << 20,
        timeout: Duration::from_secs(10),
    };

    /// A cross join that counts 10^11 rows, which takes ClickHouse tens of seconds.
    const LONG_COUNT: &str = "SELECT toString(count()) AS s FROM (SELECT arrayJoin(range(100000))) a, \
         (SELECT arrayJoin(range(100000))) b, (SELECT arrayJoin(range(10))) c";

    async fn clickhouse() -> ClickHouse {
        TestStores::migrated_for(&[crate::core_migrations()])
            .await
            .clickhouse
    }

    const PROGRESS: &[u8] = b"{\"progress\":{\"read_rows\":\"2\",\"read_bytes\":\"16\",\"total_rows_to_read\":\"2\",\"elapsed_ns\":\"1000000\"}}\n";
    const META: &[u8] =
        b"{\"meta\":[{\"name\":\"n\",\"type\":\"UInt8\"},{\"name\":\"s\",\"type\":\"String\"}]}\n";
    const FIRST_ROW: &[u8] = b"{\"row\":[1,\"a\"]}\n";
    const SECOND_ROW: &[u8] = b"{\"row\":[2,\"\xff\"]}\n";

    fn answer_bytes() -> Vec<u8> {
        [PROGRESS, META, FIRST_ROW, SECOND_ROW].concat()
    }

    /// The answer that arrives as `chunks`, in order, decoded up to `limits`.
    fn decode(chunks: &[&[u8]], limits: SqlLimits) -> Result<SqlAnswer, LineError> {
        let mut answer = DecodedAnswer::default();
        for chunk in chunks {
            if answer.is_truncated {
                break;
            }
            answer.decode_chunk(chunk, limits)?;
        }
        answer.finish()
    }

    fn expected(row_count: usize, is_truncated: bool) -> SqlAnswer {
        let all = [
            vec![serde_json::json!(1), serde_json::json!("a")],
            vec![serde_json::json!(2), serde_json::json!("\u{fffd}")],
        ];
        SqlAnswer {
            columns: vec!["n".to_owned(), "s".to_owned()],
            column_types: Box::new(["UInt8".into(), "String".into()]),
            rows: all[..row_count].to_vec(),
            is_truncated,
            read: Some(ReadStats {
                rows_read: 2,
                bytes_read: 16,
                elapsed: Duration::from_millis(1),
            }),
        }
    }

    #[test]
    fn an_answer_split_anywhere_decodes_to_the_same_rows_and_reads() {
        let answer = answer_bytes();
        for split in 0..=answer.len() {
            let halves: [&[u8]; 2] = answer.split_at(split).into();
            assert_eq!(
                decode(&halves, LIMITS).ok(),
                Some(expected(2, false)),
                "{split}"
            );
        }
        let one_byte_chunks: Vec<&[u8]> = answer.chunks(1).collect();
        assert_eq!(
            decode(&one_byte_chunks, LIMITS).ok(),
            Some(expected(2, false))
        );
    }

    #[test]
    fn an_answer_keeps_the_rows_and_bytes_that_fit_its_limits() {
        // Progress lines don't count against the bytes.
        let counted = META.len() + FIRST_ROW.len() + SECOND_ROW.len();
        for (rows, bytes, kept, is_truncated) in [
            (2, LIMITS.bytes, 2, false),
            (1, LIMITS.bytes, 1, true),
            (0, LIMITS.bytes, 0, true),
            (2, counted, 2, false),
            (2, counted - 1, 1, true),
            (2, META.len() + FIRST_ROW.len(), 1, true),
            (2, META.len() + FIRST_ROW.len() - 1, 0, true),
        ] {
            let limits = SqlLimits {
                rows,
                bytes,
                ..LIMITS
            };
            assert_eq!(
                decode(&[&answer_bytes()], limits).ok(),
                Some(expected(kept, is_truncated)),
                "{rows} rows, {bytes} bytes"
            );
        }
    }

    #[test]
    fn a_line_after_the_rows_is_dropped_as_it_arrives_whatever_its_size() {
        let limits = SqlLimits {
            bytes: META.len() + FIRST_ROW.len() + SECOND_ROW.len(),
            ..LIMITS
        };
        let filler = vec![b'x'; 64 << 10];
        for start in SKIPPED_STARTS {
            // The start itself is split, so the line is told apart only across chunks.
            let (head, tail) = start.split_at(4);
            let mut answer = DecodedAnswer::default();
            answer
                .decode_chunk(
                    &[PROGRESS, META, FIRST_ROW, SECOND_ROW, head].concat(),
                    limits,
                )
                .expect("the rows decode");
            answer
                .decode_chunk(&[tail, b"[\""].concat(), limits)
                .expect("the start decodes");
            for _ in 0..64 {
                answer
                    .decode_chunk(&filler, limits)
                    .expect("a dropped line isn't decoded");
                assert!(answer.pending.is_empty(), "{start:?}");
                assert!(!answer.is_truncated, "{start:?}");
            }
            answer
                .decode_chunk(b"\"]}\n", limits)
                .expect("the line ends");
            assert_eq!(answer.finish().ok(), Some(expected(2, false)), "{start:?}");
        }
    }

    #[test]
    fn a_progress_line_past_its_cap_is_another_formats() {
        let mut answer = DecodedAnswer::default();
        answer
            .decode_chunk(&[META, b"{\"progress\":\""].concat(), LIMITS)
            .expect("the column names decode");
        let filler = [b'x'; 1024];
        let mut chunk_count = 0;
        while answer.decode_chunk(&filler, LIMITS).is_ok() {
            assert!(answer.pending.len() <= PROGRESS_LINE_MAX_BYTES + filler.len());
            chunk_count += 1;
        }
        assert_eq!(chunk_count, PROGRESS_LINE_MAX_BYTES / filler.len() - 1);
    }

    #[test]
    fn a_line_past_the_byte_limit_stops_the_answer_before_its_end_arrives() {
        let limits = SqlLimits {
            bytes: META.len() + 16,
            ..LIMITS
        };
        let mut answer = DecodedAnswer::default();
        answer
            .decode_chunk(&[META, b"{\"row\":[\""].concat(), limits)
            .expect("the column names decode");
        assert!(!answer.is_truncated);
        answer
            .decode_chunk(&[b'x'; 64], limits)
            .expect("nothing past the limit is decoded");
        assert!(answer.is_truncated);
    }

    #[test]
    fn fixed_strings_read_as_hex_and_other_strings_as_utf8() {
        // ClickHouse's answer to `SELECT toFixedString('\0\xff', 2) AS id, CAST(NULL,
        // 'Nullable(FixedString(1))') AS no_id, [toFixedString('\xab', 1)] AS ids,
        // 'é \xe2\x80\xa8 \xff' AS s, map('k', 'v') AS m, CAST('é', 'Enum8(\'é\' = 1)') AS e`.
        let answer = [
            &b"{\"meta\":[{\"name\":\"id\",\"type\":\"FixedString(2)\"},"[..],
            b"{\"name\":\"no_id\",\"type\":\"Nullable(FixedString(1))\"},",
            b"{\"name\":\"ids\",\"type\":\"Array(FixedString(1))\"},",
            b"{\"name\":\"\xc3\xa9\",\"type\":\"String\"},",
            b"{\"name\":\"m\",\"type\":\"Map(String, String)\"},",
            b"{\"name\":\"e\",\"type\":\"Enum8('\xc3\xa9' = 1)\"}]}\n",
            b"{\"row\":[\"\\u0000\xff\",null,[\"\xab\"],\"\xc3\xa9 \\u2028 \xff\",{\"k\":\"v\"},\"\xc3\xa9\"]}\n",
        ]
        .concat();
        let decoded = decode(&[&answer], LIMITS).expect("decodes");
        assert_eq!(decoded.columns, ["id", "no_id", "ids", "é", "m", "e"]);
        assert_eq!(
            *decoded.column_types,
            [
                "FixedString(2)",
                "Nullable(FixedString(1))",
                "Array(FixedString(1))",
                "String",
                "Map(String, String)",
                "Enum8('é' = 1)",
            ]
            .map(Box::<str>::from)
        );
        assert_eq!(
            decoded.rows,
            [vec![
                serde_json::json!("00ff"),
                serde_json::Value::Null,
                serde_json::json!(["ab"]),
                serde_json::json!("é \u{2028} \u{fffd}"),
                serde_json::json!({ "k": "v" }),
                serde_json::json!("é"),
            ]]
        );
    }

    #[test]
    fn an_answer_in_another_format_doesnt_decode() {
        for answer in [
            &b"1\t2\n"[..],
            b"\x01\x02",
            b"[\"n\"]\n[1]\n",
            b"{\"n\":1}\n",
            b"{\"meta\":[{\"name\":\"n\"}]}\n{\"row\":[1]",
            // JSONEachRow's answer to `SELECT [1,2] AS row`: a row with no column names.
            b"{\"row\":[1,2]}\n",
            // JSONEachRow's answer to `SELECT [map('name', 'n')] AS meta FROM numbers(3)`.
            b"{\"meta\":[{\"name\":\"n\"}]}\n{\"meta\":[{\"name\":\"n\"}]}\n{\"meta\":[{\"name\":\"n\"}]}\n",
            // The same with a type: column names twice, or after a row.
            &[META, META].concat()[..],
            &[META, FIRST_ROW, META].concat()[..],
            b"{\"meta\":[{\"name\":\"n\",\"type\":\"UInt8\",\"x\":1}]}\n",
            // JSONEachRow's answer to `SELECT 1 AS totals`: a line after the rows with no column
            // names.
            b"{\"totals\":1}\n",
            // A progress column's line, and no column names.
            PROGRESS,
            // The column names with no newline after them.
            &META[..META.len() - 1],
        ] {
            assert!(
                matches!(decode(&[answer], LIMITS), Err(LineError::Decode(_))),
                "{answer:?}"
            );
        }
    }

    #[test]
    fn an_unfinished_progress_line_at_the_byte_limit_doesnt_cut_a_whole_answer() {
        let limits = SqlLimits {
            bytes: META.len() + FIRST_ROW.len() + SECOND_ROW.len(),
            ..LIMITS
        };
        let first = [PROGRESS, META, FIRST_ROW, SECOND_ROW, &PROGRESS[..10]].concat();
        assert_eq!(
            decode(&[&first, &PROGRESS[10..]], limits).ok(),
            Some(expected(2, false))
        );
    }

    #[test]
    fn an_exception_line_ends_the_answer_with_clickhouses_message() {
        let answer = [
            META,
            b"{\"exception\":\"Code: 395. DB::Exception: boom\"}\n",
        ]
        .concat();
        assert!(matches!(
            decode(&[&answer], LIMITS),
            Err(LineError::Exception(message)) if message.contains("boom")
        ));
    }

    #[test]
    fn a_refusal_names_the_code_clickhouses_message_opens_with() {
        let readonly = "Code: 164. DB::Exception: Cannot modify 'max_threads' setting in readonly \
                        mode. (READONLY) (version 25.8.1.1)";
        assert_eq!(ErrorCode::of(readonly), Some(ErrorCode::READONLY));
        assert_eq!(ErrorCode::of("no code here"), None);
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_setting_the_reader_cant_change_is_refused_as_readonly() {
        let clickhouse = clickhouse().await;
        let answer = clickhouse
            .query_sql(
                site_tenant(),
                "SELECT 1 SETTINGS max_threads = 1",
                &[],
                range(),
                Uuid::from_u128(random()),
                LIMITS,
            )
            .await;
        assert!(
            matches!(
                answer,
                Err(QuerySqlError::Refused {
                    code: Some(ErrorCode::READONLY),
                    ..
                })
            ),
            "{answer:?}"
        );
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_query_past_its_timeout_is_killed() {
        let clickhouse = clickhouse().await;
        let query_id = Uuid::from_u128(random());
        let timeout = Duration::from_millis(500);
        let answer = clickhouse
            .query_sql(
                site_tenant(),
                LONG_COUNT,
                &[],
                range(),
                query_id,
                SqlLimits { timeout, ..LIMITS },
            )
            .await;
        assert!(
            matches!(answer, Err(QuerySqlError::TimedOut { timeout: ran_past, .. }) if ran_past == timeout),
            "{answer:?}"
        );
        assert_killed(&clickhouse, query_id).await;
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_query_cut_at_the_row_limit_is_killed() {
        let clickhouse = clickhouse().await;
        let query_id = Uuid::from_u128(random());
        let sql = format!(
            "SELECT s FROM (SELECT repeat('x', 2048) AS s FROM (SELECT arrayJoin(range(1001))) \
             UNION ALL {LONG_COUNT})"
        );
        let answer = clickhouse
            .query_sql(site_tenant(), &sql, &[], range(), query_id, LIMITS)
            .await
            .expect("the first rows arrive");
        assert_eq!(answer.rows.len(), LIMITS.rows);
        assert!(answer.is_truncated);
        assert_killed(&clickhouse, query_id).await;
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn an_answer_past_the_byte_limit_is_cut() {
        let clickhouse = clickhouse().await;
        let query_id = Uuid::from_u128(random());
        // Each row's line is 100,005 bytes and the column names' 6, so 10 rows fit 1 MiB.
        let answer = clickhouse
            .query_sql(
                site_tenant(),
                "SELECT repeat('x', 100000) AS s FROM (SELECT arrayJoin(range(1000)))",
                &[],
                range(),
                query_id,
                SqlLimits {
                    bytes: 1 << 20,
                    ..LIMITS
                },
            )
            .await
            .expect("the first rows arrive");
        assert_eq!(answer.columns, ["s"]);
        assert_eq!(answer.rows.len(), 10);
        assert_eq!(answer.rows[9], [serde_json::json!("x".repeat(100_000))]);
        assert!(answer.is_truncated);
        assert_eq!(running_count(&clickhouse, query_id).await, 0);
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn an_answer_in_another_format_is_a_decode_error() {
        let clickhouse = clickhouse().await;
        for sql in [
            // About 20,000,000 bytes with no newline, in rows few enough for the readers'
            // `max_result_rows`.
            "SELECT repeat('x', 10000) FROM (SELECT arrayJoin(range(2000))) FORMAT RowBinary",
            // One byte, with no newline before the answer ends.
            "SELECT toUInt8(1) FORMAT RowBinary",
            "SELECT 1 FORMAT JSON",
            "SELECT 1 FORMAT CSV",
            "SELECT 1 AS n FORMAT JSONEachRow",
            "SELECT [1,2] AS row FORMAT JSONEachRow",
            "SELECT [map('name', 'n')] AS meta FROM numbers(3) FORMAT JSONEachRow",
            "SELECT [map('name', 'n', 'type', 'UInt8')] AS meta FROM numbers(2) FORMAT JSONEachRow",
            "SELECT 1 AS totals FORMAT JSONEachRow",
            "SELECT repeat('x', 1000000) AS totals FORMAT JSONEachRow",
            "SELECT repeat('x', 1000000) AS progress FORMAT JSONEachRow",
            "SELECT map('read_rows', '1', 'read_bytes', '1', 'elapsed_ns', '1') AS progress \
             FORMAT JSONEachRow",
        ] {
            let query_id = Uuid::from_u128(random());
            let answer = clickhouse
                .query_sql(site_tenant(), sql, &[], range(), query_id, LIMITS)
                .await;
            assert!(
                matches!(answer, Err(QuerySqlError::Decode { .. })),
                "{sql}: {answer:?}"
            );
            assert_eq!(running_count(&clickhouse, query_id).await, 0, "{sql}");
        }
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn totals_past_the_byte_limit_leave_a_whole_answer_whole() {
        let clickhouse = clickhouse().await;
        // The totals line holds every group's 100-byte strings, about 2 MB; the row holds none.
        let answer = clickhouse
            .query_sql(
                site_tenant(),
                "SELECT if(k = 0, groupArray(s), []) AS g, k FROM (SELECT number + 1 AS k, \
                 repeat('x', 100) AS s FROM numbers(20000)) GROUP BY k WITH TOTALS ORDER BY k \
                 LIMIT 1",
                &[],
                range(),
                Uuid::from_u128(random()),
                SqlLimits {
                    bytes: 64 << 10,
                    ..LIMITS
                },
            )
            .await
            .expect("the answer decodes");
        assert_eq!(answer.columns, ["g", "k"]);
        assert_eq!(answer.rows, [[serde_json::json!([]), serde_json::json!(1)]]);
        assert!(!answer.is_truncated);
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_string_that_isnt_utf8_reads_with_replacement_characters() {
        let clickhouse = clickhouse().await;
        for (sql, value) in [
            ("SELECT unhex('ff') AS s", "\u{fffd}"),
            ("SELECT concat('a', unhex('c3'), 'é') AS s", "a\u{fffd}é"),
            // A `FixedString` holds bytes, not text, so it reads as their hex instead.
            ("SELECT toFixedString(unhex('00ff'), 2) AS s", "00ff"),
        ] {
            let answer = clickhouse
                .query_sql(
                    site_tenant(),
                    sql,
                    &[],
                    range(),
                    Uuid::from_u128(random()),
                    LIMITS,
                )
                .await
                .expect("the answer decodes");
            assert_eq!(answer.rows, [[serde_json::json!(value)]], "{sql}");
        }
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_tenant_other_than_the_readers_is_refused() {
        let clickhouse = clickhouse().await;
        let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
        let answer = clickhouse
            .query_sql(
                tenant,
                "SELECT 1",
                &[],
                range(),
                Uuid::from_u128(random()),
                LIMITS,
            )
            .await;
        assert!(
            matches!(answer, Err(QuerySqlError::OtherTenant { tenant: refused, .. }) if refused == tenant),
            "{answer:?}"
        );
        let site = clickhouse
            .query_sql(
                site_tenant(),
                "SELECT 1 AS one",
                &[],
                range(),
                Uuid::from_u128(random()),
                LIMITS,
            )
            .await
            .expect("the site's tenant is the reader's");
        assert_eq!(site.columns, ["one"]);
        assert_eq!(site.rows, [vec![serde_json::json!(1)]]);
        assert!(!site.is_truncated);
        // The progress line reports the one row `system.one` holds.
        assert_eq!(site.read.map(|read| read.rows_read), Some(1));
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_reader_that_cannot_log_in_fails_the_tenant_check() {
        let database = clickhouse().await.database().clone();
        let config = ClickHouseConfig {
            reader_password: Password::new("wrong-synthetic"),
            ..clickhouse_config()
        };
        let answer = ClickHouse::new(&config, database)
            .query_sql(
                site_tenant(),
                "SELECT 1",
                &[],
                range(),
                Uuid::from_u128(random()),
                LIMITS,
            )
            .await;
        assert!(
            matches!(answer, Err(QuerySqlError::CheckReader { .. })),
            "{answer:?}"
        );
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_cut_answer_keeps_its_rows_when_the_kill_fails() {
        let database = clickhouse().await.database().clone();
        // The store's own user, which sends the kill, can't log in; the reader can.
        let config = ClickHouseConfig {
            password: Password::new("wrong-synthetic"),
            ..clickhouse_config()
        };
        let answer = ClickHouse::new(&config, database)
            .query_sql(
                site_tenant(),
                "SELECT arrayJoin(range(3)) AS n",
                &[],
                range(),
                Uuid::from_u128(random()),
                SqlLimits { rows: 1, ..LIMITS },
            )
            .await
            .expect("the rows read before the cut");
        assert_eq!(answer.rows, [vec![serde_json::json!(0)]]);
        assert!(answer.is_truncated);
    }

    #[tokio::test]
    #[ignore = "waits out the kill timeout"]
    async fn a_server_that_never_answers_ends_the_call_within_the_timeouts() {
        // The kernel accepts connections to a bound listener; nothing ever reads or answers.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
        let config = ClickHouseConfig {
            url: format!("http://{}", silent.local_addr().expect("a local address")),
            user: "scry".to_owned(),
            password: Password::new("synthetic"),
            reader_password: Password::new("synthetic-reader"),
            feature_password: Password::new("synthetic-feature"),
            postgres_host: "postgres".to_owned(),
            postgres_port: 5432,
        };
        let clickhouse = ClickHouse::new(&config, DatabaseName::for_target(&Target::Install));
        let call = clickhouse.query_sql(
            site_tenant(),
            "SELECT 1",
            &[],
            range(),
            Uuid::from_u128(random()),
            SqlLimits {
                timeout: Duration::from_millis(200),
                ..LIMITS
            },
        );
        let answer = tokio::time::timeout(KILL_TIMEOUT * 2, call)
            .await
            .expect("the call ends");
        assert!(
            matches!(answer, Err(QuerySqlError::TimedOut { .. })),
            "{answer:?}"
        );
    }
}
