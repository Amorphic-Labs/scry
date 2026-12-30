//! What a Claude Code model call sent, rebuilt from Claude Code's request replay records: the
//! messages of the call's request attempt, walked in memory from the session's attempts through
//! `base`, each resolved to a run of stored transcript lines, a stored blob or nothing, and the
//! attempt's system prompt, tools and settings.
//!
//! Every read is bounded by its table's key: the session's own rows of `core_session`,
//! `core_llm_call` and `core_claude_code_api_request` by (`tenant_id`, `session_id`), the run-hash
//! links by (`tenant_id`, `linker`, `unit`) over the session's turns, and the content rows by
//! (`tenant_id`, `session_id`, `event_id`).

use std::collections::{BTreeMap, BTreeSet};

use scry_query::{
    CompiledQuery, Param, ParamValue, PickedRevision, REQUEST_PART_PICK, REQUEST_SETTINGS_PICK,
    TENANT_PARAM_SQL, TenantCondition, message_turns_sql, pending_from_sql, run_lines_sql,
};
use scry_schema::{
    ClaudeCodeApiRequestId, ClaudeCodeRequestPartKind, ClaudeCodeRequestPartRow, EventId,
    InvalidRequestBaseError, LlmCallId, MessageRole, NativeId, RequestBase, SessionId, Sha256Hash,
    TenantId,
};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::facts::SESSION_SQL;
use crate::transcript::{
    ContentBlock, MessageRow, PageTools, TranscriptRead, content_block, other_block,
};

/// A read of what `tenant`'s model call `call` of session `session` sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallRequest {
    /// The tenant whose rows every read binds.
    pub tenant: TenantId,
    /// The session the call belongs to, whose rows every read keeps to.
    pub session: SessionId,
    /// The model call.
    pub call: LlmCallId,
}

/// A session's own id, as its harness names it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionNativeIdRow {
    /// The id: for a Claude Code subagent, the subagent's.
    pub native_id: NativeId,
}

/// The request attempt a model call names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallAttemptRow {
    /// The attempt, from the response's `requestRef`; null when the response names none.
    pub attempt: Option<ClaudeCodeApiRequestId>,
}

/// One request attempt of a session, as its `api-request` line recorded it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "AttemptColumns")]
pub struct AttemptRow {
    /// The attempt's own `event_id`, from its line's `id`.
    pub id: ClaudeCodeApiRequestId,
    /// The attempt whose leading messages lead this one's, and how many; `None` when it keeps
    /// none.
    pub base: Option<RequestBase>,
    /// The hashes of the messages after those, in order.
    pub tail: Vec<Sha256Hash>,
    /// The hash of its system prompt and tools.
    pub shape_hash: Option<Sha256Hash>,
    /// The body fields Claude Code left out of its record (`withheld`); empty when none.
    pub withheld: Vec<String>,
    /// Its line's byte offset in its file.
    pub source_offset: u64,
}

/// An [`AttemptRow`] as [`CallRequest::attempts`] selects it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttemptColumns {
    id: ClaudeCodeApiRequestId,
    base: Option<ClaudeCodeApiRequestId>,
    keep: u32,
    tail: Vec<Sha256Hash>,
    shape_hash: Option<Sha256Hash>,
    withheld: Vec<String>,
    source_offset: u64,
}

impl AttemptRow {
    /// How many of its base's messages it keeps.
    fn kept(&self) -> u64 {
        self.base.map_or(0, |base| u64::from(base.keep.get()))
    }
}

impl TryFrom<AttemptColumns> for AttemptRow {
    type Error = InvalidRequestBaseError;

    fn try_from(columns: AttemptColumns) -> Result<Self, Self::Error> {
        let AttemptColumns {
            id,
            base,
            keep,
            tail,
            shape_hash,
            withheld,
            source_offset,
        } = columns;
        Ok(Self {
            id,
            base: RequestBase::from_columns(base, keep)?,
            tail,
            shape_hash,
            withheld,
            source_offset,
        })
    }
}

/// A transcript line the run-hash linker hashed: the hash of its run up to and with it, and the
/// run's first line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunLineRow {
    /// The line's message.
    pub line: EventId,
    /// The message of its run's first line.
    pub run_start: EventId,
    /// The hash of its run up to and with it.
    pub hash: Sha256Hash,
    /// Whether its session's stored lines show the run whole up to it
    /// ([`run_lines_sql`](scry_query::run_lines_sql)).
    pub is_whole: bool,
}

/// A stored part of a request: a blob's message or a shape's system prompt and tools.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestPartRow {
    /// The part's `event_id`, from its session, kind and hash.
    pub id: EventId,
    /// The blob's message or the shape's system prompt and tools, as JSON text, masked.
    pub body: String,
    /// The normalizer version of the row it comes from.
    pub normalizer_version: u32,
    /// That row's [`REQUEST_PART_PICK`] hash.
    pub content_hash: u64,
}

impl RequestPartRow {
    /// The revision of the row it comes from, which a reveal of its secrets sends.
    pub const fn revision(&self) -> PickedRevision {
        PickedRevision {
            normalizer_version: self.normalizer_version,
            content_hash: self.content_hash,
        }
    }

    /// A blob's message, from its body, an API message as JSON text: a string `content` reads as
    /// one text block, as Claude Code sends it, and a body that doesn't read as a message as one
    /// block of its text.
    fn message(&self, tools: &PageTools) -> RequestMessage {
        let (role, blocks) = match serde_json::from_str::<Value>(&self.body) {
            Err(_) => (None, vec![ContentBlock::unparsed(&self.body)]),
            Ok(message) => {
                let role = message
                    .get("role")
                    .and_then(Value::as_str)
                    .and_then(|role| role.parse().ok());
                let blocks = match message.get("content") {
                    Some(Value::String(text)) => vec![ContentBlock::Text(text.clone())],
                    Some(Value::Array(blocks)) => blocks
                        .iter()
                        .map(|block| content_block(block, tools))
                        .collect(),
                    _ => vec![other_block(&message)],
                };
                (role, blocks)
            }
        };
        RequestMessage::Blob {
            part: self.id,
            role,
            blocks,
            revision: self.revision(),
        }
    }
}

/// A request attempt's settings, as its `api-request` line recorded them, masked.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestSettingsRow {
    /// Every body field but `system`, `tools` and `messages`, as JSON text; `None` when the line
    /// recorded none.
    pub params: Option<String>,
    /// Each `cache_control` value with the JSON path of the object that held it, as JSON text;
    /// `None` when the line recorded none.
    pub cache_control: Option<String>,
    /// The normalizer version of the row they come from.
    pub normalizer_version: u32,
    /// That row's [`REQUEST_SETTINGS_PICK`] hash.
    pub content_hash: u64,
}

/// Whether a session's turns before a request line include one with no run-hash batch yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnlinkedTurnRow {
    /// Whether a turn of the session before the request's line has no run-hash batch yet.
    pub has_unlinked: bool,
}

impl CallRequest {
    /// The session's own id, which keys its request replay parts; no row when no session of
    /// this id is stored.
    pub fn native_id(&self) -> CompiledQuery<SessionNativeIdRow> {
        CompiledQuery::new(
            format!(
                "SELECT any(native_id) AS native_id FROM core_session \
                 WHERE {TENANT_PARAM_SQL} AND event_id = {SESSION_SQL} GROUP BY event_id"
            ),
            self.params(),
        )
    }

    /// The attempt the call names; no row when the session has no such call.
    pub fn call_attempt(&self) -> CompiledQuery<CallAttemptRow> {
        let mut params = self.params();
        params.push(Param::new(
            "call_id",
            ParamValue::Text(self.call.to_string()),
        ));
        // A tuple keeps a null attempt from the newest version, which argMax would skip.
        CompiledQuery::new(
            format!(
                "SELECT lower(hex(argMax(tuple(claude_code_api_request_id), normalizer_version).1)) \
                    AS attempt \
                 FROM core_llm_call WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL} \
                    AND event_id = toFixedString(unhex({{call_id:String}}), 16) GROUP BY event_id"
            ),
            params,
        )
    }

    /// Every request attempt of the session, each from its newest normalizer version's row.
    pub fn attempts(&self) -> CompiledQuery<AttemptRow> {
        CompiledQuery::new(
            format!(
                "SELECT lower(hex(event_id)) AS id, lower(hex(picked.1)) AS base, \
                    picked.2 AS keep, arrayMap(hash -> lower(hex(hash)), picked.3) AS tail, \
                    lower(hex(picked.4)) AS shape_hash, picked.5 AS withheld, \
                    picked.6 AS source_offset \
                 FROM (SELECT event_id, \
                    argMax((base, keep, tail, shape_hash, withheld, source_offset), \
                        normalizer_version) AS picked \
                    FROM core_claude_code_api_request \
                    WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL} GROUP BY event_id) \
                 ORDER BY id"
            ),
            self.params(),
        )
    }

    /// Each transcript line of the session that has a current run hash and run start, and
    /// whether its run is whole up to it.
    pub fn run_lines(&self) -> CompiledQuery<RunLineRow> {
        // The run-hash linker's unit is a turn, so its links are read by the session's messages'
        // turns, which `core_link`'s key leads with after the linker.
        let session = format!("session_id = {SESSION_SQL}");
        let turns = message_turns_sql(&format!("{TENANT_PARAM_SQL} AND {session}"));
        let lines = run_lines_sql(
            TenantCondition::Bound,
            &session,
            &format!("unit IN {turns}"),
        );
        CompiledQuery::new(
            format!(
                "SELECT lower(hex(run.line)) AS line, lower(hex(run.start)) AS run_start, \
                    lower(hex(run.hash)) AS hash, run.is_whole AS is_whole \
                 FROM ({lines}) AS run ORDER BY line"
            ),
            self.params(),
        )
    }

    /// The read of the stored blobs of `hashes` and the shape of hash `shape` in the file of the
    /// session whose own id is `native_session`, each from its newest normalizer version's row.
    pub fn parts(
        &self,
        native_session: &NativeId,
        hashes: &[Sha256Hash],
        shape: Option<Sha256Hash>,
    ) -> PartsRead {
        // Each id derived as the normalizer derives it.
        let derived_from: BTreeMap<EventId, (ClaudeCodeRequestPartKind, Sha256Hash)> = hashes
            .iter()
            .map(|&hash| (ClaudeCodeRequestPartKind::Blob, hash))
            .chain(shape.map(|hash| (ClaudeCodeRequestPartKind::Shape, hash)))
            .map(|(kind, hash)| {
                let id = ClaudeCodeRequestPartRow::derive_id(native_session, kind, hash);
                (id, (kind, hash))
            })
            .collect();
        let mut params = self.params();
        params.push(Param::new(
            "part_ids",
            ParamValue::TextList(derived_from.keys().map(ToString::to_string).collect()),
        ));
        // The ids are a subquery's set, which the key's `event_id` reads by; ClickHouse doesn't
        // read a key by an array expression.
        let query = CompiledQuery::new(
            format!(
                "SELECT lower(hex(event_id)) AS id, picked.1 AS body, \
                    picked.2.1 AS normalizer_version, picked.2.2 AS content_hash \
                 FROM (SELECT event_id, \
                    argMax((body, {REQUEST_PART_PICK}), {REQUEST_PART_PICK}) AS picked \
                    FROM core_content_claude_code_request_parts \
                    WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL} AND event_id IN (\
                        SELECT arrayJoin(arrayMap(id -> toFixedString(unhex(id), 16), \
                            {{part_ids:Array(String)}}))) \
                    GROUP BY event_id) \
                 ORDER BY id"
            ),
            params,
        );
        PartsRead {
            query,
            derived_from,
        }
    }

    /// Whether a turn of the session's lines before byte offset `before` has no run-hash batch
    /// yet: a hash none of the session's stored lines holds may still be linked.
    pub fn has_unlinked_turn(&self, before: u64) -> CompiledQuery<UnlinkedTurnRow> {
        let mut params = self.params();
        params.push(Param::new("before", ParamValue::UInt64(before)));
        // Shared with `pipeline.unresolved_tail_hashes`, so the two read `pending` alike.
        let pending = pending_from_sql(
            TenantCondition::Bound,
            &format!("session_id = {SESSION_SQL}"),
        );
        CompiledQuery::new(
            format!(
                "SELECT toBool(count() > 0) AS has_unlinked FROM ({pending}) \
                 WHERE from_offset < {{before:UInt64}}"
            ),
            params,
        )
    }

    /// The settings of attempt `attempt`; no row when its line recorded none.
    pub fn settings(&self, attempt: ClaudeCodeApiRequestId) -> CompiledQuery<RequestSettingsRow> {
        let mut params = self.params();
        params.push(Param::new(
            "attempt_id",
            ParamValue::Text(attempt.to_string()),
        ));
        CompiledQuery::new(
            format!(
                "SELECT nullIf(picked.1, '') AS params, nullIf(picked.2, '') AS cache_control, \
                    picked.3.1 AS normalizer_version, picked.3.2 AS content_hash \
                 FROM (SELECT argMax((params, cache_control, {REQUEST_SETTINGS_PICK}), \
                        {REQUEST_SETTINGS_PICK}) AS picked \
                    FROM core_content_claude_code_requests \
                    WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL} \
                        AND event_id = toFixedString(unhex({{attempt_id:String}}), 16) \
                    GROUP BY event_id)"
            ),
            params,
        )
    }

    /// The transcript lines `ids`, which a page's runs name, as a transcript page reads them.
    pub const fn lines<'a>(&self, ids: &'a [EventId]) -> TranscriptRead<'a> {
        TranscriptRead {
            tenant: self.tenant,
            session: self.session,
            ids,
        }
    }

    /// The tenant and session every read binds.
    fn params(&self) -> Vec<Param> {
        vec![
            TenantCondition::param(self.tenant),
            Param::new("session_id", ParamValue::Text(self.session.to_string())),
        ]
    }
}

/// A request's messages in order: each named by its hash, or unresolved where no stored attempt
/// says which message it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestHashes {
    /// The request's own attempt.
    attempt: AttemptRow,
    /// The messages, a run of unresolved ones as one span.
    spans: Vec<Span>,
    /// How many messages the spans hold.
    message_count: u64,
    /// The index of the first message the request's own attempt added.
    own_from: u64,
}

/// One message, or a run of unresolved messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Span {
    Hash(Sha256Hash),
    Unresolved(u64),
}

/// One message of a page of a request: its index in the request, and its hash, or none where no
/// stored attempt names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestEntry {
    /// Its index in the request, from 0.
    pub index: u64,
    /// Its hash; `None` where no stored attempt names the message.
    pub hash: Option<Sha256Hash>,
}

impl RequestHashes {
    /// The messages attempt `own` of `attempts` sent, and that attempt: its base's first `keep`,
    /// then one per tail hash, the base's own walked the same way; `None` when `attempts` hold no
    /// `own`.
    ///
    /// An attempt whose base isn't stored, or is already in the walk (a cycle), keeps `keep`
    /// unresolved messages, and so does every message past the end of a base shorter than
    /// `keep`: none is guessed.
    pub fn walk(attempts: &[AttemptRow], own: ClaudeCodeApiRequestId) -> Option<Self> {
        let by_id: BTreeMap<ClaudeCodeApiRequestId, &AttemptRow> = attempts
            .iter()
            .map(|attempt| (attempt.id, attempt))
            .collect();
        let own_row = *by_id.get(&own)?;

        // The chain from `own` back to the attempt that starts it, or that names a base it lacks.
        let mut chain = vec![own_row];
        let mut walked = BTreeSet::from([own]);
        let mut top = own_row;
        while let Some(base) = top.base
            && walked.insert(base.attempt)
            && let Some(&row) = by_id.get(&base.attempt)
        {
            chain.push(row);
            top = row;
        }

        // Built from the chain's start forward: each attempt keeps its base's first `keep`.
        let mut messages = Self {
            attempt: own_row.clone(),
            spans: Vec::new(),
            message_count: 0,
            own_from: own_row.kept(),
        };
        for attempt in chain.iter().rev() {
            messages.resize(attempt.kept());
            messages
                .spans
                .extend(attempt.tail.iter().copied().map(Span::Hash));
            messages.message_count += attempt.tail.len() as u64;
        }
        Some(messages)
    }

    /// The request's own attempt.
    pub const fn attempt(&self) -> &AttemptRow {
        &self.attempt
    }

    /// How many messages the request holds.
    pub const fn message_count(&self) -> u64 {
        self.message_count
    }

    /// The index of the first message the request's own attempt added; those before it it kept
    /// from its base.
    pub const fn own_from(&self) -> u64 {
        self.own_from
    }

    /// The messages at indexes `start..end`, in order.
    pub fn page(&self, start: u64, end: u64) -> Vec<RequestEntry> {
        let mut page = Vec::new();
        let mut span_start = 0;
        for &span in &self.spans {
            if span_start >= end {
                break;
            }
            let (count, hash) = match span {
                Span::Hash(hash) => (1, Some(hash)),
                Span::Unresolved(count) => (count, None),
            };
            let span_end = span_start + count;
            for index in span_start.max(start)..span_end.min(end) {
                page.push(RequestEntry { index, hash });
            }
            span_start = span_end;
        }
        page
    }

    /// Keeps the first `count` messages, or adds unresolved ones up to `count`.
    fn resize(&mut self, count: u64) {
        while self.message_count > count
            && let Some(span) = self.spans.pop()
        {
            self.message_count -= match span {
                Span::Hash(_) => 1,
                Span::Unresolved(unresolved) => unresolved,
            };
        }
        if self.message_count < count {
            self.spans
                .push(Span::Unresolved(count - self.message_count));
            self.message_count = count;
        }
    }
}

/// A session's transcript runs, from its [`RunLineRow`]s.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Runs {
    /// The lines whose run up to and with them has each hash.
    hashed: BTreeMap<Sha256Hash, Vec<EventId>>,
    /// Each line's run start.
    starts: BTreeMap<EventId, EventId>,
    /// Each run start's lines.
    lines: BTreeMap<EventId, Vec<EventId>>,
    /// The lines whose run is whole up to them ([`RunLineRow::is_whole`]).
    whole: BTreeSet<EventId>,
}

impl Runs {
    /// The runs `rows` link.
    pub fn new(rows: &[RunLineRow]) -> Self {
        let mut runs = Self::default();
        for row in rows {
            runs.hashed.entry(row.hash).or_default().push(row.line);
            runs.starts.insert(row.line, row.run_start);
            runs.lines.entry(row.run_start).or_default().push(row.line);
            if row.is_whole {
                runs.whole.insert(row.line);
            }
        }
        runs
    }

    /// Every line of each run a line hashed as one of `entries`' hashes belongs to: the messages
    /// the page reads to resolve them.
    pub fn lines_of(&self, entries: &[RequestEntry]) -> Vec<EventId> {
        let lines: BTreeSet<EventId> = entries
            .iter()
            .filter_map(|entry| self.hashed.get(&entry.hash?))
            .flatten()
            .filter_map(|line| self.lines.get(self.starts.get(line)?))
            .flatten()
            .copied()
            .collect();
        lines.into_iter().collect()
    }
}

/// What a page of a request's messages resolves against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestSources {
    /// The session's transcript runs.
    pub runs: Runs,
    /// The page's stored blobs, by hash.
    pub blobs: BTreeMap<Sha256Hash, RequestPartRow>,
    /// The session's messages of the lines [`Runs::lines_of`] names, by id.
    pub lines: BTreeMap<EventId, MessageRow>,
    /// The tool calls and results their blocks join.
    pub tools: PageTools,
    /// Whether a turn before the request has no run-hash batch yet ([`UnlinkedTurnRow`]).
    pub has_unlinked_turns: bool,
}

/// The stored parts a page reads ([`CallRequest::parts`]), split by kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestParts {
    /// The blobs, by hash.
    pub blobs: BTreeMap<Sha256Hash, RequestPartRow>,
    /// The shape.
    pub shape: Option<RequestShape>,
}

/// The read of a page's stored parts ([`CallRequest::parts`]).
#[derive(Debug)]
#[must_use = "a parts read does nothing until its query runs"]
pub struct PartsRead {
    /// The query that reads them.
    pub query: CompiledQuery<RequestPartRow>,
    /// By each id the query reads, the kind and hash it was derived from, which only the parts'
    /// facts table holds.
    derived_from: BTreeMap<EventId, (ClaudeCodeRequestPartKind, Sha256Hash)>,
}

impl PartsRead {
    /// The `rows` the query returned, by their kind.
    pub fn by_kind(&self, rows: Vec<RequestPartRow>) -> RequestParts {
        let mut parts = RequestParts::default();
        for row in rows {
            let (kind, hash) = *self
                .derived_from
                .get(&row.id)
                .expect("the query reads only the ids it derived");
            match kind {
                ClaudeCodeRequestPartKind::Blob => {
                    parts.blobs.insert(hash, row);
                }
                ClaudeCodeRequestPartKind::Shape => parts.shape = Some(RequestShape::new(&row)),
            }
        }
        parts
    }
}

/// One message of a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestItem {
    /// Its index in the request, from 0.
    pub index: u64,
    /// Where it is stored.
    pub message: RequestMessage,
}

/// Where a request's message is stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestMessage {
    /// A run of transcript lines whose blocks together form the message.
    Transcript {
        /// The run's role.
        role: MessageRole,
        /// The lines in file order, up to and with the one the request's hash names.
        lines: Vec<MessageRow>,
    },
    /// A blob: a message Claude Code stored in its request replay records.
    Blob {
        /// The blob's part.
        part: EventId,
        /// The message's role; `None` when its body names none this API knows.
        role: Option<MessageRole>,
        /// Its blocks, masked.
        blocks: Vec<ContentBlock>,
        /// The part row's revision, which a reveal of its secrets sends.
        revision: PickedRevision,
    },
    /// No stored attempt names it, as when the attempt it was kept from isn't stored, so no
    /// stored row can resolve it.
    Unnamed,
    /// No stored row resolves its hash.
    Unresolved {
        /// Its hash.
        hash: Sha256Hash,
        /// Why no stored row resolves it.
        reason: UnresolvedReason,
    },
}

/// Why a request's message has no stored row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnresolvedReason {
    /// A turn of the session before the request has no run-hash batch yet, so its lines may hold
    /// the message once it settles.
    Pending,
    /// Every turn before the request is linked and no stored blob, nor whole run before the
    /// request, holds it.
    NotFound,
}

impl RequestSources {
    /// Each of `entries` resolved: to the run of transcript lines a line before the request,
    /// hashed as it, ends, else to its stored blob, else unresolved; a line at or after the
    /// request never resolves one. `request_offset` is the byte offset of the request's own
    /// `api-request` line.
    pub fn items(&self, entries: &[RequestEntry], request_offset: u64) -> Vec<RequestItem> {
        entries
            .iter()
            .map(|entry| RequestItem {
                index: entry.index,
                message: entry.hash.map_or(RequestMessage::Unnamed, |hash| {
                    self.message(hash, request_offset)
                }),
            })
            .collect()
    }

    /// The message of hash `hash`.
    fn message(&self, hash: Sha256Hash, request_offset: u64) -> RequestMessage {
        if let Some(message) = self.run(hash, request_offset) {
            return message;
        }
        let Some(blob) = self.blobs.get(&hash) else {
            let reason = if self.has_unlinked_turns {
                UnresolvedReason::Pending
            } else {
                UnresolvedReason::NotFound
            };
            return RequestMessage::Unresolved { hash, reason };
        };
        blob.message(&self.tools)
    }

    /// The stored lines of the run a line before the request, hashed as `hash`, ends; `None`
    /// when no such line's run is whole up to it: when each such run's first line has no run-hash
    /// row of its own, or a line between has none, as while its turn waits for its batch. A line
    /// after the request is never one the request sent, whatever its hash.
    fn run(&self, hash: Sha256Hash, request_offset: u64) -> Option<RequestMessage> {
        // The newest line before the request's own is the one the request can have named.
        let last = self
            .runs
            .hashed
            .get(&hash)?
            .iter()
            .filter(|line| self.runs.whole.contains(line))
            .filter_map(|line| self.lines.get(line))
            .filter(|line| line.thread_offset < request_offset)
            .max_by_key(|line| line.cursor())?;
        let start = self.runs.starts.get(&last.id)?;
        if !self.lines.contains_key(start) {
            return None;
        }
        let mut run: Vec<MessageRow> = self
            .runs
            .lines
            .get(start)?
            .iter()
            .filter_map(|line| self.lines.get(line))
            .filter(|line| line.cursor() <= last.cursor())
            .cloned()
            .collect();
        run.sort_by_key(MessageRow::cursor);
        Some(RequestMessage::Transcript {
            role: last.role,
            lines: run,
        })
    }
}

/// A request's system prompt and tools, from its shape part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestShape {
    /// The shape's part.
    pub part: EventId,
    /// The system prompt, as JSON text, masked; `None` when the shape holds none.
    pub system: Option<String>,
    /// The tools, as JSON text, masked; `None` when the shape holds none.
    pub tools: Option<String>,
    /// The part row's revision.
    pub revision: PickedRevision,
}

/// The fields of a shape's body, as written.
#[derive(Deserialize)]
struct ShapeBody {
    #[serde(default)]
    system: Option<Box<RawValue>>,
    #[serde(default)]
    tools: Option<Box<RawValue>>,
}

impl RequestShape {
    /// The shape of shape part `row`; its fields are `None` when its body isn't a JSON object.
    fn new(row: &RequestPartRow) -> Self {
        // Raw, so the text reads exactly as stored: a number or a lone surrogate keeps its form.
        let text = |value: Box<RawValue>| String::from(Box::<str>::from(value));
        let (system, tools) = serde_json::from_str::<ShapeBody>(&row.body)
            .map_or((None, None), |body| {
                (body.system.map(text), body.tools.map(text))
            });
        Self {
            part: row.id,
            system,
            tools,
            revision: row.revision(),
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use scry_schema::HarnessKind;
    use scry_schema::test_util::sha256_hash as hash;

    use super::*;

    fn id<E>(byte: u8) -> scry_schema::EventId<E> {
        scry_schema::EventId::from_bytes([byte; 16])
    }

    fn attempt(n: u8, base: Option<u8>, keep: u32, tail: &[u8]) -> AttemptRow {
        AttemptRow {
            id: id(n),
            base: RequestBase::from_columns(base.map(id), keep).expect("a valid base"),
            tail: tail.iter().copied().map(hash).collect(),
            shape_hash: None,
            withheld: Vec::new(),
            source_offset: u64::from(n) * 1000,
        }
    }

    /// Every message of `messages`, as its hash's byte, or 0 where unresolved.
    fn bytes(messages: &RequestHashes) -> Vec<u8> {
        messages
            .page(0, messages.message_count())
            .iter()
            .map(|entry| entry.hash.map_or(0, |hash| hash.as_bytes()[0]))
            .collect()
    }

    #[test]
    fn a_request_keeps_its_bases_first_messages_then_adds_its_tail() {
        let attempts = [
            attempt(2, Some(1), 2, &[14, 15]),
            attempt(1, None, 0, &[11, 12, 13]),
        ];
        let first = RequestHashes::walk(&attempts, id(1)).expect("a stored attempt");
        assert_eq!(bytes(&first), [11, 12, 13]);
        assert_eq!(first.own_from(), 0);

        let second = RequestHashes::walk(&attempts, id(2)).expect("a stored attempt");
        assert_eq!(bytes(&second), [11, 12, 14, 15]);
        assert_eq!(second.message_count(), 4);
        assert_eq!(second.own_from(), 2);
        assert_eq!(
            second.page(1, 3),
            [
                RequestEntry {
                    index: 1,
                    hash: Some(hash(12))
                },
                RequestEntry {
                    index: 2,
                    hash: Some(hash(14))
                },
            ]
        );
        assert_eq!(second.page(4, 10), []);
        assert_eq!(RequestHashes::walk(&attempts, id(3)), None);
    }

    #[test]
    fn a_missing_base_a_cycle_and_a_short_base_read_unresolved_from_there() {
        // Attempt 5's base isn't stored: its kept messages have no hashes, its tail does.
        let missing = [attempt(6, Some(5), 2, &[30]), attempt(5, Some(4), 3, &[20])];
        let walked = RequestHashes::walk(&missing, id(6)).expect("a stored attempt");
        assert_eq!(bytes(&walked), [0, 0, 30]);
        let walked = RequestHashes::walk(&missing, id(5)).expect("a stored attempt");
        assert_eq!(bytes(&walked), [0, 0, 0, 20]);

        // 7 and 8 name each other: the walk stops where it would come back, so 8's kept message is
        // unresolved and 7 keeps it.
        let cycle = [attempt(7, Some(8), 1, &[40]), attempt(8, Some(7), 1, &[50])];
        let walked = RequestHashes::walk(&cycle, id(7)).expect("a stored attempt");
        assert_eq!(bytes(&walked), [0, 40]);

        // Attempt 10 keeps more than its base holds; a huge keep stays one span.
        let short = [
            attempt(9, None, 0, &[60]),
            attempt(10, Some(9), 3, &[70]),
            attempt(11, Some(12), u32::MAX, &[80]),
        ];
        let walked = RequestHashes::walk(&short, id(10)).expect("a stored attempt");
        assert_eq!(bytes(&walked), [60, 0, 0, 70]);
        let huge = RequestHashes::walk(&short, id(11)).expect("a stored attempt");
        assert_eq!(huge.message_count(), u64::from(u32::MAX) + 1);
        assert_eq!(
            huge.page(u64::from(u32::MAX) - 1, u64::MAX),
            [
                RequestEntry {
                    index: u64::from(u32::MAX) - 1,
                    hash: None
                },
                RequestEntry {
                    index: u64::from(u32::MAX),
                    hash: Some(hash(80))
                },
            ]
        );
    }

    fn line(n: u8, role: MessageRole, offset: u64, blocks: &str) -> MessageRow {
        MessageRow {
            id: id(n),
            turn_id: None,
            parent_id: None,
            ts: DateTime::UNIX_EPOCH,
            role,
            harness: HarnessKind::ClaudeCode,
            is_sidechain: false,
            is_injected: Some(false),
            is_api_error: false,
            llm_call_id: None,
            thread_offset: offset,
            blocks: Some(blocks.to_owned()),
            normalizer_version: Some(11),
            content_hash: Some(u64::from(n)),
            withheld_by: None,
            withheld_length: None,
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one page holding every kind of request message"
    )]
    fn a_page_resolves_runs_blobs_and_unresolved_hashes() {
        use MessageRole::{Assistant, User};

        // Lines 1 and 2 are one assistant run; 3 and 4 two user runs of the same blocks, before
        // and after the request's line at offset 350.
        let text = |text: &str| format!(r#"[{{"type":"text","text":"{text}"}}]"#);
        let lines = [
            line(1, Assistant, 100, &text("Looking.")),
            line(2, Assistant, 200, &text("Done.")),
            line(3, User, 300, &text("Again.")),
            line(4, User, 400, &text("Again.")),
        ];
        let rows = [
            RunLineRow {
                line: id(1),
                run_start: id(1),
                hash: hash(1),
                is_whole: true,
            },
            RunLineRow {
                line: id(2),
                run_start: id(1),
                hash: hash(2),
                is_whole: true,
            },
            RunLineRow {
                line: id(3),
                run_start: id(3),
                hash: hash(3),
                is_whole: true,
            },
            RunLineRow {
                line: id(4),
                run_start: id(4),
                hash: hash(3),
                is_whole: true,
            },
        ];
        let runs = Runs::new(&rows);
        let entries = [
            RequestEntry {
                index: 0,
                hash: Some(hash(2)),
            },
            RequestEntry {
                index: 1,
                hash: Some(hash(3)),
            },
            RequestEntry {
                index: 2,
                hash: Some(hash(9)),
            },
            RequestEntry {
                index: 3,
                hash: Some(hash(8)),
            },
            RequestEntry {
                index: 4,
                hash: None,
            },
        ];
        assert_eq!(runs.lines_of(&entries), [id(1), id(2), id(3), id(4)]);

        let blob = RequestPartRow {
            id: id(90),
            body: r#"{"role":"system","content":"Be brief."}"#.to_owned(),
            normalizer_version: 11,
            content_hash: 7,
        };
        let sources = RequestSources {
            runs,
            blobs: BTreeMap::from([(hash(9), blob)]),
            lines: lines.iter().map(|line| (line.id, line.clone())).collect(),
            tools: PageTools::default(),
            has_unlinked_turns: false,
        };
        let items: Vec<RequestMessage> = sources
            .items(&entries, 350)
            .into_iter()
            .map(|item| item.message)
            .collect();
        assert_eq!(
            items,
            [
                // The run up to and with line 2.
                RequestMessage::Transcript {
                    role: Assistant,
                    lines: vec![lines[0].clone(), lines[1].clone()],
                },
                // The line before the request's own, of two with the same hash.
                RequestMessage::Transcript {
                    role: User,
                    lines: vec![lines[2].clone()],
                },
                RequestMessage::Blob {
                    part: id(90),
                    role: Some(MessageRole::System),
                    blocks: vec![ContentBlock::Text("Be brief.".to_owned())],
                    revision: PickedRevision {
                        normalizer_version: 11,
                        content_hash: 7,
                    },
                },
                RequestMessage::Unresolved {
                    hash: hash(8),
                    reason: UnresolvedReason::NotFound,
                },
                RequestMessage::Unnamed,
            ]
        );
    }

    #[test]
    fn a_hash_no_line_holds_reads_pending_while_a_turn_before_is_unlinked() {
        let entries = [RequestEntry {
            index: 0,
            hash: Some(hash(8)),
        }];
        for (has_unlinked_turns, reason) in [
            (true, UnresolvedReason::Pending),
            (false, UnresolvedReason::NotFound),
        ] {
            let sources = RequestSources {
                runs: Runs::default(),
                blobs: BTreeMap::new(),
                lines: BTreeMap::new(),
                tools: PageTools::default(),
                has_unlinked_turns,
            };
            assert_eq!(
                sources.items(&entries, 350)[0].message,
                RequestMessage::Unresolved {
                    hash: hash(8),
                    reason,
                }
            );
        }
    }

    // A whole run whose line comes after the request is never what the request sent, though its
    // hash matches: the request's message is its blob when one is stored, else unresolved.
    #[test]
    fn a_line_after_the_request_never_resolves_its_hash() {
        use MessageRole::User;

        let lines = [line(1, User, 500, r#"[{"type":"text","text":"Go."}]"#)];
        let rows = [RunLineRow {
            line: id(1),
            run_start: id(1),
            hash: hash(1),
            is_whole: true,
        }];
        let blob = RequestPartRow {
            id: id(90),
            body: r#"{"role":"user","content":"Go."}"#.to_owned(),
            normalizer_version: 11,
            content_hash: 7,
        };
        let entries = [RequestEntry {
            index: 0,
            hash: Some(hash(1)),
        }];
        for (blobs, has_unlinked_turns) in [
            (BTreeMap::new(), false),
            (BTreeMap::new(), true),
            (BTreeMap::from([(hash(1), blob)]), false),
        ] {
            let sources = RequestSources {
                runs: Runs::new(&rows),
                blobs,
                lines: lines.iter().map(|line| (line.id, line.clone())).collect(),
                tools: PageTools::default(),
                has_unlinked_turns,
            };
            let [item] =
                <[RequestItem; 1]>::try_from(sources.items(&entries, 450)).expect("one item");
            let expected = match (sources.blobs.get(&hash(1)), has_unlinked_turns) {
                (Some(blob), _) => blob.message(&sources.tools),
                (None, true) => RequestMessage::Unresolved {
                    hash: hash(1),
                    reason: UnresolvedReason::Pending,
                },
                (None, false) => RequestMessage::Unresolved {
                    hash: hash(1),
                    reason: UnresolvedReason::NotFound,
                },
            };
            assert_eq!(item.message, expected);
            assert!(
                !matches!(item.message, RequestMessage::Transcript { .. }),
                "never the later line"
            );
        }
    }

    #[test]
    fn a_hash_resolves_only_to_a_run_whole_up_to_its_line() {
        use MessageRole::User;

        // Line 2 continues a run from line 1, whose turn has no run-hash row: over its read bound,
        // or superseded, so `run_lines_sql` reads the run as not whole up to it. Line 3 starts and
        // ends a run of its own, whose blocks line 4 repeats before the request's line at 450, in a
        // run a line between splits.
        let text = r#"[{"type":"text","text":"Go."}]"#;
        let lines = [
            line(1, User, 100, text),
            line(2, User, 200, text),
            line(3, User, 300, text),
            line(4, User, 400, text),
        ];
        let rows = [
            RunLineRow {
                line: id(2),
                run_start: id(1),
                hash: hash(2),
                is_whole: false,
            },
            RunLineRow {
                line: id(3),
                run_start: id(3),
                hash: hash(3),
                is_whole: true,
            },
            RunLineRow {
                line: id(4),
                run_start: id(4),
                hash: hash(3),
                is_whole: false,
            },
        ];
        let sources = RequestSources {
            runs: Runs::new(&rows),
            blobs: BTreeMap::new(),
            lines: lines.iter().map(|line| (line.id, line.clone())).collect(),
            tools: PageTools::default(),
            has_unlinked_turns: false,
        };
        let entries = [
            RequestEntry {
                index: 0,
                hash: Some(hash(2)),
            },
            RequestEntry {
                index: 1,
                hash: Some(hash(3)),
            },
        ];
        let items: Vec<RequestMessage> = sources
            .items(&entries, 450)
            .into_iter()
            .map(|item| item.message)
            .collect();
        assert_eq!(
            items,
            [
                RequestMessage::Unresolved {
                    hash: hash(2),
                    reason: UnresolvedReason::NotFound,
                },
                RequestMessage::Transcript {
                    role: User,
                    lines: vec![lines[2].clone()],
                },
            ]
        );
    }

    #[test]
    fn a_parts_read_gives_each_row_the_kind_and_hash_its_id_was_derived_from() {
        let read = CallRequest {
            tenant: "00000000-0000-0000-0000-000000000007"
                .parse()
                .expect("a tenant id"),
            session: id(1),
            call: id(2),
        };
        let native: NativeId = "s-1".parse().expect("a native id");
        let parts_read = read.parts(&native, &[hash(3), hash(4)], Some(hash(5)));
        let row = |kind, hash| RequestPartRow {
            id: ClaudeCodeRequestPartRow::derive_id(&native, kind, hash),
            body: r#"{"system":"Be brief."}"#.to_owned(),
            normalizer_version: 1,
            content_hash: 1,
        };
        // Blob 4 isn't stored, so the read returns no row for it.
        let RequestParts { blobs, shape } = parts_read.by_kind(vec![
            row(ClaudeCodeRequestPartKind::Shape, hash(5)),
            row(ClaudeCodeRequestPartKind::Blob, hash(3)),
        ]);
        assert_eq!(
            blobs.into_keys().collect::<Vec<_>>(),
            [hash(3)],
            "the blob keyed by its own hash"
        );
        assert_eq!(
            shape.map(|shape| shape.part),
            Some(ClaudeCodeRequestPartRow::derive_id(
                &native,
                ClaudeCodeRequestPartKind::Shape,
                hash(5)
            ))
        );
    }

    #[test]
    fn a_blob_or_shape_that_does_not_read_as_json_keeps_its_text() {
        let tools = PageTools::default();
        let blob = RequestPartRow {
            id: id(1),
            body: "not json".to_owned(),
            normalizer_version: 11,
            content_hash: 1,
        };
        assert_eq!(
            blob.message(&tools),
            RequestMessage::Blob {
                part: id(1),
                role: None,
                blocks: vec![ContentBlock::Other {
                    block_type: String::new(),
                    raw: "not json".to_owned(),
                }],
                revision: blob.revision(),
            }
        );
        let shape = |body: &str| {
            RequestShape::new(&RequestPartRow {
                id: id(1),
                body: body.to_owned(),
                normalizer_version: 11,
                content_hash: 1,
            })
        };
        let read = shape(r#"{"system":[{"type":"text","text":"x"}],"tools":[{"n":1e21}]}"#);
        assert_eq!(
            read.system.as_deref(),
            Some(r#"[{"type":"text","text":"x"}]"#)
        );
        assert_eq!(read.tools.as_deref(), Some(r#"[{"n":1e21}]"#));
        let unread = shape("[]");
        assert_eq!((unread.system, unread.tools), (None, None));
    }

    proptest::proptest! {
        // Both read stored harness JSON: a value, never a panic.
        #[test]
        fn reading_any_blob_or_shape_body_never_panics(body in proptest::prelude::any::<String>()) {
            let part = RequestPartRow {
                id: id(1),
                body,
                normalizer_version: 11,
                content_hash: 1,
            };
            let _ = part.message(&PageTools::default());
            let _ = RequestShape::new(&part);
        }
    }
}
