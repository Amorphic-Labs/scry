//! Purge: removes one session from everything scry stores, or masks one secret in every log and
//! span.
//! A purge is a replay run the replay runner works through in the background; these are its
//! endpoints, and the secret's match, the one place the secret is read, in this process only.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::ops::Range;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use scry_pipeline::{Connector, DeletionCause, Harness, Normalizer, RawRecord, record_session};
use scry_sanitizer::TaggedText;
use scry_schema::{ExtId, RawTable, SECRET_PREFIX, SessionId, TenantId};
use scry_store::server::purge::{
    MatchPlace, Purge as StoredPurge, PurgeMatch, PurgeTarget as StoredTarget, RawScan, ReaderStep,
    RecordReader, RecordTextView, ScannedRecord, ScannedRow, SecretMatches, StoredUsage,
    TableRowCount as StoredRowCount,
};
use scry_store::server::replay::{ReplayKey, StartedReplay};
use scry_store::{BlockRange, ClickHouse, ClickHouseError, RAW_READ_BUDGET_BYTES};
use serde::{Deserialize, Serialize};
use tracing::debug;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::api::{self, IdPage, JsonBody, PageParams, Params, PathParams, next_page};
use crate::caller::Caller;
use crate::normalize::streams_by_table;
use crate::problem::FieldError;
use crate::replay::ReplayStall;
use crate::scan::{PassBlocks, read_fitting};
use crate::session_index::SESSION_INDEX_VERSION;
use crate::{App, Problem, ProblemKind, SignInKey, Stores};

/// A purge: what it removes, who asked, and how far it has come.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Purge {
    /// The purge, the same id as its run in the pipeline lag's `replays`.
    #[schema(value_type = String, format = Uuid)]
    pub id: ReplayKey,
    /// Who asked: `local` for the install's one person, `expiry` for a session deleted because
    /// `delete_sessions_after_days` had passed since its last activity, or `returned` for one a
    /// person had deleted that came back, as with a restored backup.
    pub(crate) requested_by: String,
    /// When.
    pub(crate) requested_at: DateTime<Utc>,
    /// When no old byte of what it removes was left: its last step done and the partitions it
    /// touched rewritten; null until then.
    #[schema(required = true)]
    pub(crate) ended_at: Option<DateTime<Utc>>,
    /// Its steps done.
    pub(crate) steps_done: u64,
    /// Its steps; null until a secret purge has masked raw and listed the sessions to replay.
    #[schema(required = true)]
    pub(crate) steps_total: Option<u64>,
    /// Why it stopped advancing; null while it advances.
    #[schema(required = true)]
    pub(crate) stall: Option<ReplayStall>,
    /// What it removes, and what it has removed.
    pub(crate) target: PurgeTarget,
}

impl From<StoredPurge> for Purge {
    fn from(purge: StoredPurge) -> Self {
        let StoredPurge {
            key,
            row_id: _,
            requested_by,
            requested_at,
            ended_at,
            steps_done,
            steps_total,
            stall,
            target,
        } = purge;
        Self {
            id: key,
            requested_by,
            requested_at,
            ended_at,
            steps_done,
            steps_total,
            stall: stall.map(ReplayStall::from),
            target: target.into(),
        }
    }
}

/// What a purge removes, with what it has removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PurgeTarget {
    /// One session, and everything derived from it.
    Session {
        /// The session, 32 hex characters.
        session_id: String,
        /// Its rows deleted per table; empty until the purge has counted them.
        deleted: Vec<TableRowCount>,
    },
    /// One secret the sanitizer tagged, masked in the body and attributes of every log and span;
    /// the content around it stays. A copy in a record's resource, such as the process's command
    /// line, stays: purging its session removes it, and nothing removes it from a record of no
    /// session, such as a Codex metric. Scope and link attributes, status messages and names aren't
    /// scanned.
    Secret {
        /// The sanitizer rule that tagged it, such as `github-pat`.
        rule: String,
        /// The sessions whose content it re-derives without the secret.
        session_count: u64,
        /// The copies of the secret it masks.
        masked_span_count: u64,
        /// Its raw records masked per raw table.
        masked: Vec<TableRowCount>,
    },
}

impl From<StoredTarget> for PurgeTarget {
    fn from(target: StoredTarget) -> Self {
        let row_counts = |counts: Vec<StoredRowCount>| {
            counts
                .into_iter()
                .map(|StoredRowCount { table, row_count }| TableRowCount {
                    table: table.to_string(),
                    row_count,
                })
                .collect()
        };
        match target {
            StoredTarget::Session {
                session_id,
                deleted,
            } => Self::Session {
                session_id: session_id.to_string(),
                deleted: row_counts(deleted),
            },
            StoredTarget::Secret {
                rule,
                session_count,
                masked_match_count,
                masked,
            } => Self::Secret {
                rule,
                session_count,
                masked_span_count: masked_match_count,
                masked: row_counts(masked),
            },
        }
    }
}

/// Rows of one table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub(crate) struct TableRowCount {
    /// The table, such as `core_message`.
    pub(crate) table: String,
    /// Its rows.
    pub(crate) row_count: u64,
}

/// A page of purges, newest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct PurgePage {
    /// The purges.
    pub(crate) items: Vec<Purge>,
    /// The next page's token; null after the last page.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
}

/// The session to purge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionPurgeRequest {
    /// The session, by the id the API and the web app show.
    #[schema(value_type = String, example = "0123456789abcdef0123456789abcdef")]
    pub session_id: SessionId,
    /// Whether its tokens and cost go too, which otherwise stay in the totals, without any of its
    /// text. A session deleted before can be purged again with it, to drop what its deletion kept.
    #[serde(default)]
    pub drop_usage: bool,
}

impl SessionPurgeRequest {
    /// The whole HTTP/1.0 request `scry purge session` writes to the API listener: a loopback
    /// `Host`, the sign-in `key` and this request as the JSON body.
    pub fn to_http(&self, key: &SignInKey) -> Vec<u8> {
        api::loopback_post("/api/v0/purges/sessions", key, self)
    }
}

/// The secret to purge. The value is matched in the server's memory and never stored, logged or
/// returned.
// No `Debug`, so no log line can print the value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretPurgeRequest {
    /// The sanitizer rule that tagged it, such as `github-pat`.
    pub rule: String,
    /// The secret, exactly as it was captured.
    pub value: String,
}

impl SecretPurgeRequest {
    /// The whole HTTP/1.0 request `scry purge secret` writes to the API listener: a loopback
    /// `Host`, the sign-in `key` and this request as the JSON body, the one place the secret is
    /// sent.
    pub fn to_http(&self, key: &SignInKey) -> Vec<u8> {
        api::loopback_post("/api/v0/purges/secrets", key, self)
    }
}

/// The purge's id in a path.
#[derive(Clone, Copy, Debug, Deserialize)]
pub(crate) struct PurgePath {
    purge_id: Uuid,
}

/// Starts a purge of one session: its raw records, every row derived from them, its links and
/// its index, in the background, with an audit row of what it deletes. From now on the session is
/// on the list of deleted ones, so nothing its harness still writes of it, and no replay or
/// restored backup, brings it back.
#[utoipa::path(
    post,
    path = "/api/v0/purges/sessions",
    tag = "purge",
    request_body = SessionPurgeRequest,
    responses(
        (status = 202, description = "The purge started", body = Purge),
        (status = 400, description = "The body isn't a session purge request", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "The session index holds no record of the session, and no deletion of it kept its usage", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "Starting the purge failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
#[tracing::instrument(name = "purge_session", skip_all)]
pub(crate) async fn purge_session(
    State(app): State<Arc<App>>,
    caller: Caller,
    JsonBody(request): JsonBody<SessionPurgeRequest>,
) -> Result<(StatusCode, Json<Purge>), Problem> {
    caller.require_content_permission()?;
    let tenant = app.tenant(caller).await?;
    let SessionPurgeRequest {
        session_id,
        drop_usage,
    } = request;
    let Stores {
        clickhouse,
        postgres,
    } = &*app.stores;
    let indexed = clickhouse
        .find_indexed_session(tenant, session_id, SESSION_INDEX_VERSION)
        .await
        .map_err(Problem::internal)?;
    let harness = match (indexed, app.deletions.get(session_id)) {
        (Some(harness), _) => Some(harness),
        // A deleted session has no record left, so its usage is found by the list.
        (None, Some(deleted)) if drop_usage => {
            let counted = clickhouse
                .read_sessions_with_usage(tenant, &[session_id])
                .await
                .map_err(Problem::internal)?;
            (!counted.is_empty()).then_some(deleted.harness)
        }
        (None, _) => None,
    }
    .ok_or_else(|| {
        Problem::detailed(
            ProblemKind::NotFound,
            format!("the session index holds no record of session {session_id}"),
        )
    })?;
    // Listed first, so what the harness sends while the purge waits for its turn stays out.
    let usage = if drop_usage {
        StoredUsage::Deleted
    } else {
        StoredUsage::Kept
    };
    app.deletions
        .add(session_id, harness.clone(), DeletionCause::Asked, usage)
        .await
        .map_err(Problem::internal)?;
    let started = postgres
        .start_session_purge(tenant, &harness, session_id, caller.0.as_str())
        .await
        .map_err(Problem::internal)?;
    debug!(purge = %started.key, "session purge started");
    started_purge(&app, tenant, started).await
}

/// Starts a purge of one secret, once a tag of `rule` names a copy of the value in some log or
/// span, or in its resource: every copy in the body and attributes of the caller's raw logs, spans
/// and span events, tagged or not, is masked, then each session such a record sits in re-derives
/// its content, in the background, with an audit row naming the rule and never the value. It reads
/// every raw log and span of the caller before it answers 202. A copy in a record's resource, such
/// as the process's command line, stays: purging its session removes it, and nothing removes it
/// from a record of no session, such as a Codex metric. Scope and link attributes, status messages
/// and names aren't scanned.
#[utoipa::path(
    post,
    path = "/api/v0/purges/secrets",
    tag = "purge",
    request_body = SecretPurgeRequest,
    responses(
        (status = 202, description = "The purge started", body = Purge),
        (status = 400, description = "The body isn't a secret purge request", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No log or span, nor its resource, carries a tag of the rule whose text is the value, or the value sits in a resource alone, which only purging its session removes", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "The rule or the value is empty", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "Starting the purge failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
#[tracing::instrument(name = "purge_secret", skip_all)]
pub(crate) async fn purge_secret(
    State(app): State<Arc<App>>,
    caller: Caller,
    JsonBody(request): JsonBody<SecretPurgeRequest>,
) -> Result<(StatusCode, Json<Purge>), Problem> {
    caller.require_content_permission()?;
    let SecretPurgeRequest { rule, value } = request;
    let errors: Vec<FieldError> = [("rule", &rule), ("value", &value)]
        .into_iter()
        .filter(|(_, text)| text.is_empty())
        .map(|(field, _)| FieldError {
            field: format!("/{field}"),
            message: "must not be empty".to_owned(),
        })
        .collect();
    if !errors.is_empty() {
        return Err(Problem::validation(errors));
    }
    let tenant = app.tenant(caller).await?;
    let Stores {
        clickhouse,
        postgres,
    } = &*app.stores;

    // The tag is the proof that the value is a secret the sanitizer found: without one, a caller
    // could mask any text, a common word included, across all of raw. It is checked first, from
    // the tagged records alone, so a request no tag proves reads no untagged record.
    let is_tagged = is_tagged_secret(clickhouse, tenant, &rule, &value)
        .await
        .map_err(Problem::internal)?;
    if !is_tagged {
        return Err(Problem::detailed(
            ProblemKind::NotFound,
            format!(
                "no log or span, nor its resource, carries a {rule} tag whose text is the value"
            ),
        ));
    }

    // Every raw record of the tenant, keeping only each record's copies, so no read holds more
    // than its budget of rows and the copies found.
    let find =
        |record: ScannedRecord| record_copies(&app.harnesses, &app.connectors, &record, &value);
    let mut found = SecretMatches::default();
    for table in SECRET_TABLES {
        let copies = scan_table(
            clickhouse,
            table,
            tenant,
            RawScan::Every,
            &find,
            RAW_READ_BUDGET_BYTES,
        )
        .await
        .map_err(Problem::internal)?;
        for SecretMatches { matches, readers } in copies {
            found.matches.extend(matches);
            found.readers.extend(readers);
        }
    }
    // A purge that masks nothing would read as done while the resource still holds the value.
    if found.matches.is_empty() {
        return Err(Problem::detailed(
            ProblemKind::NotFound,
            "the value sits in a record's resource alone, such as the process's command line: \
             purging its session removes it there, and nothing removes it from a record of no \
             session, such as a Codex metric"
                .to_owned(),
        ));
    }

    let started = postgres
        .start_secret_purge(tenant, &rule, caller.0.as_str(), &found)
        .await
        .map_err(Problem::internal)?;
    debug!(purge = %started.key, match_count = found.matches.len(), "secret purge started");
    started_purge(&app, tenant, started).await
}

/// Lists the caller's purges, newest first.
#[utoipa::path(
    get,
    path = "/api/v0/purges",
    tag = "purge",
    params(PageParams),
    responses(
        (status = 200, description = "A page of purges", body = PurgePage),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_purges(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(page): Params<PageParams>,
) -> Result<Json<PurgePage>, Problem> {
    caller.require_content_permission()?;
    let tenant = app.tenant(caller).await?;
    let page = IdPage::parse(&page)?;
    let mut purges = app
        .stores
        .postgres
        .read_purges(tenant, page.before, page.limit + 1)
        .await
        .map_err(Problem::internal)?;
    Ok(Json(PurgePage {
        next_page_token: next_page(&mut purges, page.limit).map(|last| last.row_id.to_string()),
        items: purges.into_iter().map(Purge::from).collect(),
    }))
}

/// One of the caller's purges.
#[utoipa::path(
    get,
    path = "/api/v0/purges/{purge_id}",
    tag = "purge",
    params(("purge_id" = String, Path, format = Uuid, description = "The purge")),
    responses(
        (status = 200, description = "The purge", body = Purge),
        (status = 400, description = "The id isn't a UUID", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "The caller has no such purge", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn get_purge(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(PurgePath { purge_id }): PathParams<PurgePath>,
) -> Result<Json<Purge>, Problem> {
    caller.require_content_permission()?;
    let tenant = app.tenant(caller).await?;
    app.stores
        .postgres
        .read_purge(tenant, ReplayKey(purge_id))
        .await
        .map_err(Problem::internal)?
        .map(|purge| Json(purge.into()))
        .ok_or_else(|| Problem::detailed(ProblemKind::NotFound, format!("no purge {purge_id}")))
}

/// The answer to `tenant`'s purge that started: the purge as the caller now reads it.
async fn started_purge(
    app: &App,
    tenant: TenantId,
    started: StartedReplay,
) -> Result<(StatusCode, Json<Purge>), Problem> {
    let purge = app
        .stores
        .postgres
        .read_purge(tenant, started.key)
        .await
        .map_err(Problem::internal)?
        .ok_or_else(|| Problem::new(ProblemKind::Internal))?;
    Ok((StatusCode::ACCEPTED, Json(purge.into())))
}

/// The most blocks one read of a secret purge's find takes: far more than one read budget holds,
/// so the first reads halve down to what it fits, each halving streaming at most one budget.
const SCAN_BLOCKS_MAX: NonZeroU64 = NonZeroU64::new(1 << 20).expect("2^20 is not zero");

/// The raw tables whose records hold the text a secret purge masks and the tags that prove it.
const SECRET_TABLES: [RawTable; 2] = [RawTable::Logs, RawTable::Traces];

/// Whether a `scry.secret.*` tag of `rule` names a copy of `value` in some raw log or span of
/// `tenant`, or in its resource. It reads the records carrying a tag of `rule` alone, a block range
/// at a time within the read budget, and stops at the first range holding such a tag.
async fn is_tagged_secret(
    clickhouse: &ClickHouse,
    tenant: TenantId,
    rule: &str,
    value: &str,
) -> Result<bool, ClickHouseError> {
    let naming_tag = |record: ScannedRecord| names_a_copy(&record, rule, value).then_some(());
    for table in SECRET_TABLES {
        let naming_tags = scan_table(
            clickhouse,
            table,
            tenant,
            RawScan::TaggedBy(rule),
            &naming_tag,
            RAW_READ_BUDGET_BYTES,
        )
        .await?;
        if !naming_tags.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What `find` keeps of `tenant`'s raw records in `table` that `scan` reads, read a block range
/// at a time as a normalize pass reads: each read within `budget_bytes`, and a range over it read
/// again in halves, down to a single block, which is read whole. [`RawScan::Every`] reads every
/// range; [`RawScan::TaggedBy`] stops after the first range in which `find` keeps a record, and
/// keeps that range's.
pub(crate) async fn scan_table<T>(
    clickhouse: &ClickHouse,
    table: RawTable,
    tenant: TenantId,
    scan: RawScan<'_>,
    find: &(dyn Fn(ScannedRecord) -> Option<T> + Sync),
    budget_bytes: usize,
) -> Result<Vec<T>, ClickHouseError> {
    let Some(extent) = clickhouse.read_block_extent(table).await? else {
        return Ok(Vec::new());
    };
    // A tag check's read streams only the tagged rows, so what it streams can't tell how far its
    // range may grow before ClickHouse refuses to read it.
    let blocks = match scan {
        RawScan::Every => PassBlocks::new(SCAN_BLOCKS_MAX),
        RawScan::TaggedBy(_) => PassBlocks::new_shrinking(SCAN_BLOCKS_MAX),
    };
    let (mut kept, mut first) = (Vec::new(), extent.lo());
    loop {
        let last = extent
            .hi()
            .min(first.saturating_add(blocks.count().get() - 1));
        let range = BlockRange::new(first, last).expect("first stays at or below the extent's end");
        let read = read_fitting(range, &blocks, budget_bytes, |range, budget_bytes| {
            clickhouse.scan_raw(table, range, tenant, scan, find, budget_bytes)
        })
        .await?;
        kept.extend(read.records);
        let is_last = read.range.hi() == extent.hi()
            || match scan {
                RawScan::Every => false,
                RawScan::TaggedBy(_) => !kept.is_empty(),
            };
        if is_last {
            return Ok(kept);
        }
        first = read.range.hi() + 1;
    }
}

/// The copies of `value` a secret purge masks in `record`, tagged or not, with each of
/// `harnesses` and `connectors` that replays it; `None` when it holds no copy.
pub(crate) fn record_copies(
    harnesses: &[Arc<dyn Harness>],
    connectors: &[Box<dyn Connector>],
    record: &ScannedRecord,
    value: &str,
) -> Option<SecretMatches> {
    let text = record.text();
    let matches: Vec<PurgeMatch> = copies(&text, value)
        .into_iter()
        .map(|(place, range)| PurgeMatch {
            record: record.record,
            place,
            range,
        })
        .collect();
    if matches.is_empty() {
        return None;
    }
    let readers = match &record.row {
        ScannedRow::Readable(raw) => readers(harnesses, connectors, raw),
        ScannedRow::Unreadable(_) => Vec::new(),
    };
    Some(SecretMatches { matches, readers })
}

/// Whether a `scry.secret.*` tag of `rule` in `record`, or in its resource, names a range whose
/// bytes are `value`.
fn names_a_copy(record: &ScannedRecord, rule: &str, value: &str) -> bool {
    let names = |tagged: TaggedText<'_>| &*tagged.rule == rule && tagged.text == value;
    let in_text = match record.text() {
        RecordTextView::Log { body, attributes } => TaggedText::in_log(attributes, body).any(names),
        RecordTextView::Span { attributes, events } => {
            TaggedText::in_attributes(attributes).any(names)
                || events
                    .iter()
                    .any(|event| TaggedText::in_attributes(event).any(names))
        }
        RecordTextView::Metric { attributes } => TaggedText::in_attributes(attributes).any(names),
    };
    in_text
        || match &record.row {
            ScannedRow::Readable(raw) => TaggedText::in_attributes(&raw.resource).any(names),
            // Its text is all that is kept of it; its process's other records carry the same tag.
            ScannedRow::Unreadable(_) => false,
        }
}

/// Every copy of `value` in `text`: in a log's body, and in every attribute of the log, the span
/// or its events but the tags, which hold a rule and places alone.
fn copies(text: &RecordTextView<'_>, value: &str) -> Vec<(MatchPlace, Range<u32>)> {
    let ranges = |text: &str| -> Vec<Range<u32>> {
        let Ok(length) = u32::try_from(value.len()) else {
            return Vec::new();
        };
        // Every start, overlapping copies included: a value whose prefix is its suffix can sit
        // in two copies that share bytes, and masking one leaves the rest of the other. So each
        // search goes on one character past the last copy's start, not past its end.
        let mut ranges = Vec::new();
        let mut from = 0;
        while let Some(found) = text[from..].find(value) {
            let start = from + found;
            let Some(range) = u32::try_from(start)
                .ok()
                .and_then(|start| Some(start..start.checked_add(length)?))
            else {
                break;
            };
            ranges.push(range);
            from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
        ranges
    };
    let mut copies = Vec::new();
    match text {
        RecordTextView::Log { body, attributes } => {
            for range in ranges(body) {
                copies.push((MatchPlace::LogBody, range));
            }
            for (key, text) in untagged(attributes) {
                for range in ranges(text) {
                    copies.push((MatchPlace::LogAttribute(key.clone()), range));
                }
            }
        }
        RecordTextView::Span { attributes, events } => {
            for (key, text) in untagged(attributes) {
                for range in ranges(text) {
                    copies.push((MatchPlace::SpanAttribute(key.clone()), range));
                }
            }
            for (event, attributes) in (0..).zip(events) {
                for (key, text) in untagged(attributes) {
                    for range in ranges(text) {
                        let key = key.clone();
                        copies.push((MatchPlace::EventAttribute { event, key }, range));
                    }
                }
            }
        }
        // A purge reads no metric table, so no place masks a metric's attribute.
        RecordTextView::Metric { .. } => {}
    }
    copies
}

/// The attributes of `attributes` but the `scry.secret.*` tags.
fn untagged(attributes: &BTreeMap<String, String>) -> impl Iterator<Item = (&String, &String)> {
    attributes
        .iter()
        .filter(|(key, _)| !key.starts_with(SECRET_PREFIX))
}

/// Who replays `raw` once it is masked: each of `harnesses` and `connectors` whose normalizers
/// read its stream, including a fork that holds a copy under another session's request.
fn readers(
    harnesses: &[Arc<dyn Harness>],
    connectors: &[Box<dyn Connector>],
    raw: &RawRecord,
) -> Vec<RecordReader> {
    let raw_ref = raw.raw_ref();
    let is_read_by = |normalizers: &[Box<dyn Normalizer>]| {
        streams_by_table(normalizers)
            .get(&raw_ref.table)
            .is_some_and(|streams| streams.contains(&raw.stream))
    };
    let harness_readers = harnesses
        .iter()
        .filter(|harness| is_read_by(&harness.normalizers()))
        .flat_map(|harness| {
            let kind = &harness.def().kind;
            let requester = record_session(&**harness, raw);
            let holder = harness.call_holder(raw).filter(|&s| Some(s) != requester);
            std::iter::once(requester)
                .chain(holder.map(Some))
                .map(move |session| {
                    let step = match session {
                        Some(session) => ReaderStep::Session {
                            harness: kind.clone(),
                            session,
                        },
                        None => ReaderStep::Blocks {
                            owner: ExtId::from(kind),
                        },
                    };
                    RecordReader { raw: raw_ref, step }
                })
        });
    let connector_readers = connectors
        .iter()
        .filter(|connector| is_read_by(&connector.normalizers()))
        .map(|connector| RecordReader {
            raw: raw_ref,
            step: ReaderStep::Blocks {
                owner: connector.id().clone(),
            },
        });
    harness_readers.chain(connector_readers).collect()
}

#[cfg(test)]
mod tests {
    use scry_pipeline::{RawLog, RawSignal};
    use scry_sanitizer::TaggedField;
    use scry_schema::{RawRef, StreamName};
    use scry_store::server::purge::{RawPlace, RecordText};

    use super::*;
    use crate::fixtures::{EventsConnector, EventsHarness, secret_tag};

    const RULE: &str = "test-purge";
    const SECRET: &str = "tok0123456789abcdef0123";

    /// The text of a tag of `RULE` over the secret at `start` of `field`.
    fn tag(start: usize, field: TaggedField<'_>) -> String {
        secret_tag(RULE, start..start + SECRET.len(), field).1
    }

    fn map(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|&(key, text)| (key.to_owned(), text.to_owned()))
            .collect()
    }

    /// A log of `body` and `attributes` on `stream`, at block 1.
    fn log_on(stream: &str, body: &str, attributes: &[(&str, &str)]) -> ScannedRecord {
        let record = RawRecord {
            block: 1,
            offset: 0,
            tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
            stream: stream.parse::<StreamName>().expect("a valid stream"),
            resource: BTreeMap::new(),
            host: None,
            harness_version: None,
            signal: RawSignal::Log(RawLog {
                timestamp: DateTime::<Utc>::UNIX_EPOCH,
                event_name: String::new(),
                body: body.to_owned(),
                attributes: map(attributes),
                trace_id: None,
                span_id: None,
            }),
        };
        ScannedRecord {
            record: RawPlace {
                block: 1,
                offset: 0,
            },
            row: ScannedRow::Readable(record),
        }
    }

    /// A log of `body` and `attributes` on [`EventsHarness`]'s stream.
    fn log(body: &str, attributes: &[(&str, &str)]) -> ScannedRecord {
        log_on(EventsHarness::stream().as_str(), body, attributes)
    }

    fn harnesses() -> Vec<Arc<dyn Harness>> {
        vec![Arc::new(EventsHarness::new(1))]
    }

    /// `record`'s copies of `value`, which it must hold.
    fn copies_of(record: &ScannedRecord, value: &str) -> SecretMatches {
        record_copies(&harnesses(), &[], record, value).expect("the record holds a copy")
    }

    /// The places and ranges of `found`'s copies.
    fn places(found: &SecretMatches) -> Vec<(MatchPlace, Range<u32>)> {
        found
            .matches
            .iter()
            .map(|found| (found.place.clone(), found.range.clone()))
            .collect()
    }

    /// `SECRET`'s range at `start`.
    fn at(start: usize) -> Range<u32> {
        let start = u32::try_from(start).expect("a short text");
        start..start + u32::try_from(SECRET.len()).expect("a short secret")
    }

    #[test]
    fn every_copy_in_a_tagged_record_is_masked_but_the_tags() {
        // The sanitizer tags the first copy only: the second has no keyword before it.
        let body = format!("a:1:password = \"{SECRET}\" and later echo {SECRET} done");
        let first = body.find(SECRET).expect("a copy");
        let second = body.rfind(SECRET).expect("a copy");
        let prompt = format!("again {SECRET}");
        let record = log(
            &body,
            &[
                ("scry.secret.0", &tag(first, TaggedField::Body)),
                ("gen_ai.prompt", &prompt),
            ],
        );
        assert!(names_a_copy(&record, RULE, SECRET));
        let matches = copies_of(&record, SECRET);
        assert_eq!(
            places(&matches),
            [
                (MatchPlace::LogBody, at(first)),
                (MatchPlace::LogBody, at(second)),
                (MatchPlace::LogAttribute("gen_ai.prompt".to_owned()), at(6)),
            ]
        );
        // One reader for the record, however many copies it holds.
        assert_eq!(
            matches.readers,
            [RecordReader {
                raw: RawRef {
                    table: RawTable::Logs,
                    block: 1,
                    offset: 0
                },
                step: ReaderStep::Session {
                    harness: EventsHarness::kind(),
                    session: EventsHarness::session("a"),
                },
            }]
        );
    }

    #[test]
    fn every_copy_is_masked_overlapping_ones_included() {
        // (body, value, the tagged copy's start, the copies, the body once they are masked)
        let cases = [
            ("ababa", "aba", 2, vec![0..3, 2..5], "*****"),
            ("a:1:abaaba", "aba", 7, vec![4..7, 7..10], "a:1:******"),
            ("a:1:aaaa", "aa", 4, vec![4..6, 5..7, 6..8], "a:1:****"),
            ("a:1:éxéxé", "éxé", 7, vec![4..9, 7..12], "a:1:********"),
        ];
        for (body, value, start, copies, masked) in cases {
            let (key, tagged) = secret_tag(RULE, start..start + value.len(), TaggedField::Body);
            let record = log(body, &[(&key, &tagged)]);
            let found: Vec<Range<u32>> = copies_of(&record, value)
                .matches
                .iter()
                .map(|found| found.range.clone())
                .collect();
            assert_eq!(found, copies, "{body}");
            let mut bytes = body.as_bytes().to_vec();
            for range in &found {
                for byte in &mut bytes[range.start as usize..range.end as usize] {
                    *byte = b'*';
                }
            }
            assert_eq!(bytes, masked.as_bytes(), "{body}");
        }
    }

    #[test]
    fn a_tag_spelled_as_the_body_proves_a_copy_in_an_attribute_keyed_body() {
        let record = log(
            "a:1:plain",
            &[
                ("Body", SECRET),
                ("scry.secret.0", &tag(0, TaggedField::Attribute("Body"))),
            ],
        );
        assert!(names_a_copy(&record, RULE, SECRET));
        assert_eq!(
            places(&copies_of(&record, SECRET)),
            [(MatchPlace::LogAttribute("Body".to_owned()), at(0))]
        );
    }

    #[test]
    fn an_untagged_copy_is_masked_and_only_a_tag_of_the_rule_over_a_copy_proves_the_secret() {
        let body = format!("a:1:{SECRET}");
        let start = body.find(SECRET).expect("a copy");
        let other_rule = tag(start, TaggedField::Body).replacen(RULE, "other-rule", 1);
        let other_bytes = tag(0, TaggedField::Body);
        let untagged = log(&body, &[]);
        let tagged_otherwise =
            [other_rule, other_bytes].map(|tagged| log(&body, &[("scry.secret.0", &tagged)]));
        for record in [&untagged, &tagged_otherwise[0], &tagged_otherwise[1]] {
            assert!(!names_a_copy(record, RULE, SECRET), "{record:?}");
            assert_eq!(
                places(&copies_of(record, SECRET)),
                [(MatchPlace::LogBody, at(start))]
            );
        }
        let record = log(&body, &[("scry.secret.0", &tag(start, TaggedField::Body))]);
        assert!(names_a_copy(&record, RULE, SECRET));
        assert_eq!(
            record_copies(&harnesses(), &[], &record, "tok-another-value-000000"),
            None
        );
    }

    #[test]
    fn a_tag_in_a_records_resource_proves_the_secret_and_the_resources_copy_is_not_masked() {
        let body = format!("a:1:{SECRET}");
        let mut record = log(&body, &[]);
        let ScannedRow::Readable(raw) = &mut record.row else {
            unreachable!("a readable log")
        };
        raw.resource = map(&[
            ("process.command", SECRET),
            (
                "scry.secret.0",
                &tag(0, TaggedField::Attribute("process.command")),
            ),
        ]);
        assert!(names_a_copy(&record, RULE, SECRET));
        assert!(!names_a_copy(&record, "other-rule", SECRET));
        assert_eq!(
            places(&copies_of(&record, SECRET)),
            [(MatchPlace::LogBody, at(4))]
        );
    }

    #[test]
    fn a_span_masks_its_attributes_and_each_events_by_the_events_place() {
        let input = format!("x {SECRET}");
        let text = RecordText::Span {
            attributes: map(&[("tool.input", &input)]),
            events: vec![
                map(&[("detail", "nothing here")]),
                map(&[
                    ("detail", SECRET),
                    ("scry.secret.0", &tag(0, TaggedField::Attribute("detail"))),
                ]),
            ],
        };
        // A span whose ids don't parse is no record a harness replays; its copies are masked.
        let span = ScannedRecord {
            record: RawPlace {
                block: 4,
                offset: 2,
            },
            row: ScannedRow::Unreadable(text),
        };
        assert!(names_a_copy(&span, RULE, SECRET));
        let matches = copies_of(&span, SECRET);
        assert_eq!(
            places(&matches),
            [
                (MatchPlace::SpanAttribute("tool.input".to_owned()), at(2)),
                (
                    MatchPlace::EventAttribute {
                        event: 1,
                        key: "detail".to_owned()
                    },
                    at(0)
                ),
            ]
        );
        assert!(
            matches
                .matches
                .iter()
                .all(|found| found.record == span.record)
        );
        assert_eq!(matches.readers, []);
        assert_eq!(
            record_copies(&harnesses(), &[], &span, "tok-another-value-000000"),
            None
        );
    }

    #[test]
    fn a_secret_in_a_shared_reply_replays_the_requester_and_the_holder() {
        let body = serde_json::json!({
            "type": "assistant", "timestamp": "2026-01-02T03:04:05Z", "sessionId": "fork",
            "requestSessionId": "original", "requestId": "request",
            "message": {"model": SECRET, "id": "reply", "usage": {"output_tokens": 1}}
        });
        let record = log_on("claude-code.transcript", &body.to_string(), &[]);
        let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
        let ScannedRow::Readable(raw) = &record.row else {
            panic!("readable log")
        };
        let expected = [record_session(&*harness, raw), harness.call_holder(raw)];
        assert_ne!(expected[0], expected[1]);
        let found = record_copies(&[harness], &[], &record, SECRET).expect("a match");
        let sessions: Vec<_> = found
            .readers
            .iter()
            .map(|reader| match reader.step {
                ReaderStep::Session { session, .. } => Some(session),
                ReaderStep::Blocks { .. } => None,
            })
            .collect();
        assert_eq!(sessions, expected);
    }

    #[test]
    fn a_record_is_replayed_as_its_session_as_none_or_not_at_all() {
        let sessions = |record: ScannedRecord| {
            let found = copies_of(&record, SECRET);
            assert_eq!(found.matches.len(), 1, "one copy: {found:?}");
            found
                .readers
                .into_iter()
                .map(|reader| reader.step)
                .collect::<Vec<_>>()
        };
        let harness_blocks = ReaderStep::Blocks {
            owner: ExtId::from(&EventsHarness::kind()),
        };
        let tagged = |body: &str| tag(body.find(SECRET).expect("a copy"), TaggedField::Body);
        let in_session = format!("a:1:{SECRET}");
        let sessionless = format!("-:1:{SECRET}");
        assert_eq!(
            sessions(log(&in_session, &[("scry.secret.0", &tagged(&in_session))])),
            [ReaderStep::Session {
                harness: EventsHarness::kind(),
                session: EventsHarness::session("a"),
            }]
        );
        assert_eq!(
            sessions(log(
                &sessionless,
                &[("scry.secret.0", &tagged(&sessionless))]
            )),
            [harness_blocks]
        );
        assert_eq!(
            sessions(log_on(
                "test-purge.unread",
                &in_session,
                &[("scry.secret.0", &tagged(&in_session))]
            )),
            []
        );

        // A connector's record names no session, whatever its body says.
        let connector = log_on(
            EventsConnector::stream().as_str(),
            &in_session,
            &[("scry.secret.0", &tagged(&in_session))],
        );
        let connectors: [Box<dyn Connector>; 1] = [Box::new(EventsConnector::new(1))];
        let readers = record_copies(&harnesses(), &connectors, &connector, SECRET)
            .expect("the record holds a copy")
            .readers;
        assert_eq!(
            readers
                .into_iter()
                .map(|reader| reader.step)
                .collect::<Vec<_>>(),
            [ReaderStep::Blocks {
                owner: EventsConnector::ext_id()
            }]
        );
    }
}
