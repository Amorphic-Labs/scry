//! `core_link`: the linking stage's output, written one batch per (linker, unit).

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::class::Column;
use crate::{CoreRow, EventId, LinkerId, SessionId, Sha256Hash, TenantId, TurnId, UnitDigest};

string_enum! {
    /// What a linker links at once, settled by its end fact or an idle timeout. Its text is
    /// stored in `link_queue.unit_kind`.
    pub enum UnitKind {
        /// A turn and the rows that name it.
        Turn => "turn",
        /// A session and the rows that name it.
        Session => "session",
    }
}

/// One link unit: a turn or a session, by its id. A turn carries its session too, so reading
/// the unit's rows filters on the sort key's leading columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Unit {
    /// A turn and the rows that name it.
    Turn {
        /// The session the turn belongs to.
        session: SessionId,
        /// The turn.
        turn: TurnId,
    },
    /// A session and the rows that name it.
    Session(SessionId),
}

impl Unit {
    /// The unit's kind.
    pub const fn kind(self) -> UnitKind {
        match self {
            Self::Turn { .. } => UnitKind::Turn,
            Self::Session(_) => UnitKind::Session,
        }
    }

    /// The unit's `event_id`.
    pub const fn id(self) -> EventId {
        match self {
            Self::Turn { turn, .. } => turn.retype(),
            Self::Session(session) => session.retype(),
        }
    }

    /// The session the unit belongs to, or is.
    pub const fn session(self) -> SessionId {
        match self {
            Self::Turn { session, .. } | Self::Session(session) => session,
        }
    }
}

impl CoreRow {
    /// The row's unit of `kind`: its session, or its turn when the row names one.
    pub fn unit(&self, kind: UnitKind) -> Option<Unit> {
        match kind {
            UnitKind::Session => self.session_id().map(Unit::Session),
            UnitKind::Turn => Some(Unit::Turn {
                session: self.session_id()?,
                turn: self.turn_id()?,
            }),
        }
    }
}

/// The id of Codex's linker that alone writes [`EdgeKind::TierOf`] edges, which core's call
/// lines read by that id.
pub const CODEX_TIER_LINKER: &str = "codex.tier";

/// The id of Codex's turn linker that alone writes [`EdgeKind::SpanOf`] edges, which core's call
/// lines read by that id.
pub const CODEX_SPAN_LINKER: &str = "codex.span";

/// The id of Claude Code's linker that alone writes [`EdgeKind::AttemptOf`] edges, which core's
/// call lines read by that id.
pub const CLAUDE_CODE_RETRY_LINKER: &str = "claude-code.retry";

/// The id of Claude Code's turn linker that alone writes [`HashKind::RunHash`] hashes and
/// [`EdgeKind::RunStart`] edges, which the request reader reads by that id.
pub const CLAUDE_CODE_RUN_HASH_LINKER: &str = "claude-code.run_hash";

/// The ids of the linkers that alone write [`EdgeKind::EndOf`] edges, Claude Code's by turn and
/// Codex's by session, which every reader of waits reads by those ids.
pub const CLAUDE_CODE_WAIT_LINKER: &str = "claude-code.wait";
/// Codex's, as [`CLAUDE_CODE_WAIT_LINKER`] says.
pub const CODEX_WAIT_LINKER: &str = "codex.tools.waits";

string_enum! {
    /// What an edge says about its child and parent. An edge kind never shares its text with
    /// a mark kind.
    pub enum EdgeKind {
        /// A session (child) belongs to the tree whose root is the parent session.
        RootSession => "root_session",
        /// A Claude Code failed attempt (a `core_claude_code_api_request` row) is an attempt of
        /// the parent call.
        AttemptOf => "attempt_of",
        /// A Codex try's span row belongs to the parent call.
        SpanOf => "span_of",
        /// A Codex `response.completed` facet gives the parent call its requested tier.
        TierOf => "tier_of",
        /// A Codex inner command, or a Claude Code wait, belongs to the parent tool call.
        ParentToolCall => "parent_tool_call",
        /// A session an orchestrator delegated (T3 Code) to the session that delegated it.
        Delegate => "delegate",
        /// An end fact (child) whose record can't take its entity's `event_id` ends the parent
        /// entity: a Claude Code `core_wait_end` from OTel `tool_decision` ends its wait.
        EndOf => "end_of",
        /// A compaction's summary request (child) whose compaction record can't name it
        /// belongs to the parent compaction: a Claude Code summary request, which only OTel
        /// records.
        SummaryOf => "summary_of",
        /// A Claude Code transcript line (child) is in the run of lines Claude Code sends as one
        /// message that starts at the parent line, itself for the run's first line (Claude Code
        /// 2.1.325's request replay records).
        RunStart => "run_start",
    }
}

string_enum! {
    /// What a mark says about its row.
    pub enum MarkKind {
        /// A Claude Code call whose response was cut, standing with placeholder output.
        CutCall => "cut_call",
        /// A Claude Code call that a non-streaming fallback answered.
        FallbackCall => "fallback_call",
        /// A Codex span row whose tokens differ from the call at its position, so it is
        /// never attached.
        FlaggedSpan => "flagged_span",
        /// A Claude Code transcript line of a turn whose lines exceed the run-hash linker's read
        /// bound, so it has no run hash and no run start: unlinked, never linked from a partial
        /// read.
        RunHashBound => "run_hash_bound",
        /// A session's first line of the unit, whose raw lines the link loop read again without
        /// their read-time window because the lines the window read skipped a byte of the file:
        /// a clock that stepped back mid-file, a line captured out of order, or a blank line; or
        /// because they lacked a message's own record and either held no line at its offset or
        /// failed the byte check for any reason. The second read's lines stand whatever its first
        /// offset, since the lines it lacks write no row. The loop writes it, whatever the linker.
        RawLinesNotContiguous => "raw_lines_not_contiguous",
        /// As [`Self::RawLinesNotContiguous`], because a line's length in its file isn't known
        /// from its stored record: an oversized line's placeholder, or a body that isn't a JSON
        /// object, such as a line that isn't UTF-8, which raw stores base64-encoded.
        RawLinesLengthUnknown => "raw_lines_length_unknown",
        /// As [`Self::RawLinesNotContiguous`], because the window's lines held every byte of the
        /// range but the record kept at a message's offset wasn't the message's own, such as
        /// another host's line at the same path and offset.
        RawLineRecordMismatch => "raw_line_record_mismatch",
    }
}

string_enum! {
    /// What a hash says about its row. A hash kind never shares its text with an edge or mark
    /// kind.
    pub enum HashKind {
        /// The hash of the transcript run up to and with the row's line, as Claude Code's request
        /// replay records name it: a Claude Code `user` or `assistant` message's line.
        RunHash => "run_hash",
    }
}

/// One fact a linker derives from a settled unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Link {
    /// `child` belongs to `parent`: a failed attempt to its call, a session to its root.
    Edge {
        /// What the edge says.
        kind: EdgeKind,
        /// The row the edge is about.
        child: EventId,
        /// The row it points to.
        parent: EventId,
    },
    /// A fact about `child` alone that only its settled unit shows.
    Mark {
        /// What the mark says.
        kind: MarkKind,
        /// The row the mark is about.
        child: EventId,
    },
    /// A hash of `child` that only its settled unit's rows, read with their raw lines, give;
    /// never text.
    Hash {
        /// What the hash says.
        kind: HashKind,
        /// The row the hash is about.
        child: EventId,
        /// The hash.
        hash: Sha256Hash,
    },
}

/// What a linker read for one unit, which every row of the batch carries.
///
/// Queries read the newest batch per (`linker`, `unit`): the highest (`linker_version`,
/// `generation`), ties broken by the higher `_block_number`. Linker versions only increase, so a
/// unit keeps its old version's batch until it is relinked at the new one. The settle pass reads
/// its queue entry's generation before it reads the unit's rows, so a batch with a higher
/// generation read every row a lower one did, whichever was written last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkBatch {
    tenant_id: TenantId,
    linker: LinkerId,
    linker_version: u32,
    unit: EventId,
    generation: u64,
    unit_version: u64,
    unit_digest: UnitDigest,
}

impl LinkBatch {
    /// The batch of `linker` at `linker_version` for `unit`, settling the queue entry at
    /// `generation`, from the core rows it `read`: the unit's own and those it declared from
    /// other units. Its `unit_version` counts them and its `unit_digest` hashes them
    /// ([`UnitDigest::of`]), so both describe the same rows. The batch stores the unit's
    /// `event_id` ([`Unit::id`]).
    pub fn new<'a>(
        tenant_id: TenantId,
        linker: LinkerId,
        linker_version: u32,
        unit: Unit,
        generation: u64,
        read: impl IntoIterator<Item = &'a CoreRow>,
    ) -> Self {
        let read: Vec<&CoreRow> = read.into_iter().collect();
        Self {
            tenant_id,
            linker,
            linker_version,
            unit: unit.id(),
            generation,
            unit_version: u64::try_from(read.len()).expect("a row count fits in u64"),
            unit_digest: UnitDigest::of(read),
        }
    }

    /// The data owner.
    pub const fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    /// The linking rule.
    pub const fn linker(&self) -> &LinkerId {
        &self.linker
    }

    /// The rule's version.
    pub const fn linker_version(&self) -> u32 {
        self.linker_version
    }

    /// The unit's `event_id`: a turn or a session.
    pub const fn unit(&self) -> EventId {
        self.unit
    }

    /// The link queue generation the batch settles, which orders a unit's batches.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// How many core rows the linker read. Stored for reading, not for ordering batches: a
    /// replay swaps a core table for a new version, so a relink can read fewer rows.
    pub const fn unit_version(&self) -> u64 {
        self.unit_version
    }

    /// The hash of the rows the linker read.
    pub const fn unit_digest(&self) -> UnitDigest {
        self.unit_digest
    }

    /// The batch's stored rows: its header row first, then one row per link.
    pub fn rows<'a>(&'a self, links: &'a [Link]) -> impl Iterator<Item = LinkRow> + 'a {
        let entries =
            std::iter::once(BatchEntry::Header).chain(links.iter().copied().map(BatchEntry::Link));
        // Every stored row carries its batch's columns.
        entries.map(|entry| LinkRow {
            batch: self.clone(),
            entry,
        })
    }
}

/// One row of a batch: its header row, which every batch has even when it links nothing, or
/// one link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchEntry {
    /// The batch's own row, link kind `batch`, so a relink that drops every link still
    /// replaces the old batch.
    Header,
    /// A link the linker made.
    Link(Link),
}

/// A `core_link` row. Stored flat: `kind` is `batch` on the header row, else the link kind,
/// `parent_event_id` is set only on edges and `hash` only on hashes.
///
/// A batch's rows go in one insert, so they share a `_block_number`, which orders the batches
/// of a (`linker`, `unit`) ([`LinkBatch`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "FlatLinkRow", into = "FlatLinkRow")]
pub struct LinkRow {
    /// The batch the row belongs to.
    pub batch: LinkBatch,
    /// What the row says.
    pub entry: BatchEntry,
}

impl LinkRow {
    /// The table link rows live in.
    pub const TABLE: &'static str = "core_link";

    /// The table's columns with their data classes, in the stored row's serde field order.
    pub const COLUMNS: &'static [Column] = &[
        Column::meta("tenant_id"),
        Column::meta("linker"),
        Column::meta("linker_version"),
        Column::meta("unit"),
        Column::meta("generation"),
        Column::meta("unit_version"),
        Column::meta("unit_digest"),
        Column::meta("kind"),
        Column::meta("child_event_id"),
        Column::meta("parent_event_id"),
        Column::meta("hash"),
    ];
}

const HEADER_KIND: &str = "batch";

/// A stored link row that breaks the batch rules.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidLinkRowError {
    /// `kind` names no entry.
    #[error("unknown link kind `{kind}`")]
    UnknownKind {
        /// The stored kind.
        kind: Box<str>,
    },
    /// An edge without a parent, or a header row, mark or hash with one.
    #[error("link kind `{kind}` with a parent that doesn't fit it")]
    Parent {
        /// The stored kind.
        kind: Box<str>,
    },
    /// A hash without its hash, or a header row, edge or mark with one.
    #[error("link kind `{kind}` with a hash that doesn't fit it")]
    Hash {
        /// The stored kind.
        kind: Box<str>,
    },
    /// A header row whose child isn't the batch's unit.
    #[error("header row whose child isn't its unit")]
    HeaderChild,
}

#[derive(Serialize, Deserialize)]
struct FlatLinkRow {
    tenant_id: TenantId,
    linker: LinkerId,
    linker_version: u32,
    unit: EventId,
    generation: u64,
    unit_version: u64,
    unit_digest: UnitDigest,
    kind: Box<str>,
    child_event_id: EventId,
    parent_event_id: Option<EventId>,
    hash: Option<Sha256Hash>,
}

impl From<LinkRow> for FlatLinkRow {
    fn from(row: LinkRow) -> Self {
        let LinkRow { batch, entry } = row;
        let (kind, child, parent, hash) = match entry {
            BatchEntry::Header => (HEADER_KIND, batch.unit, None, None),
            BatchEntry::Link(Link::Edge {
                kind,
                child,
                parent,
            }) => (kind.as_str(), child, Some(parent), None),
            BatchEntry::Link(Link::Mark { kind, child }) => (kind.as_str(), child, None, None),
            BatchEntry::Link(Link::Hash { kind, child, hash }) => {
                (kind.as_str(), child, None, Some(hash))
            }
        };
        let LinkBatch {
            tenant_id,
            linker,
            linker_version,
            unit,
            generation,
            unit_version,
            unit_digest,
        } = batch;
        Self {
            tenant_id,
            linker,
            linker_version,
            unit,
            generation,
            unit_version,
            unit_digest,
            kind: kind.into(),
            child_event_id: child,
            parent_event_id: parent,
            hash,
        }
    }
}

impl TryFrom<FlatLinkRow> for LinkRow {
    type Error = InvalidLinkRowError;

    fn try_from(flat: FlatLinkRow) -> Result<Self, Self::Error> {
        let FlatLinkRow {
            tenant_id,
            linker,
            linker_version,
            unit,
            generation,
            unit_version,
            unit_digest,
            kind,
            child_event_id: child,
            parent_event_id,
            hash,
        } = flat;
        let parent_error = || InvalidLinkRowError::Parent { kind: kind.clone() };
        let hash_error = || InvalidLinkRowError::Hash { kind: kind.clone() };
        // Only an edge has a parent and only a hash has a hash.
        let entry = if let Ok(hash_kind) = kind.parse::<HashKind>() {
            if parent_event_id.is_some() {
                return Err(parent_error());
            }
            let hash = hash.ok_or_else(hash_error)?;
            BatchEntry::Link(Link::Hash {
                kind: hash_kind,
                child,
                hash,
            })
        } else if hash.is_some() {
            return Err(hash_error());
        } else if &*kind == HEADER_KIND {
            if parent_event_id.is_some() {
                return Err(parent_error());
            }
            if child != unit {
                return Err(InvalidLinkRowError::HeaderChild);
            }
            BatchEntry::Header
        } else if let Ok(edge) = kind.parse::<EdgeKind>() {
            let parent = parent_event_id.ok_or_else(parent_error)?;
            BatchEntry::Link(Link::Edge {
                kind: edge,
                child,
                parent,
            })
        } else if let Ok(mark) = kind.parse::<MarkKind>() {
            if parent_event_id.is_some() {
                return Err(parent_error());
            }
            BatchEntry::Link(Link::Mark { kind: mark, child })
        } else {
            return Err(InvalidLinkRowError::UnknownKind { kind });
        };
        let batch = LinkBatch {
            tenant_id,
            linker,
            linker_version,
            unit,
            generation,
            unit_version,
            unit_digest,
        };
        Ok(Self { batch, entry })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::entity::fixtures::{assert_round_trip_in, header, id, id_in, session_end, step};
    use crate::{CoreTable, LlmCallRow, StepHeader, TokenBuckets, TurnRow};

    fn assert_round_trip(row: &LinkRow) {
        assert_round_trip_in(LinkRow::TABLE, LinkRow::COLUMNS.iter().copied(), row);
    }

    fn batch() -> LinkBatch {
        LinkBatch::new(
            TenantId::from_uuid(uuid::Uuid::from_u128(7)),
            "synthetic.root_session".parse().expect("valid id"),
            1,
            Unit::Session(id("s-2")),
            3,
            [&session_end("s-1", 1), &session_end("s-2", 1)],
        )
    }

    #[test]
    fn a_batch_counts_and_hashes_the_rows_it_read() {
        let read = [session_end("s-1", 1), session_end("s-2", 1)];
        let batch = batch();
        assert_eq!(batch.unit_version(), 2);
        assert_eq!(batch.unit_digest(), UnitDigest::of(&read));
        let fewer = LinkBatch::new(
            batch.tenant_id(),
            batch.linker().clone(),
            batch.linker_version(),
            Unit::Session(id("s-2")),
            batch.generation(),
            &read[..1],
        );
        assert_eq!(fewer.unit_version(), 1);
        assert_ne!(fewer.unit_digest(), batch.unit_digest());
    }

    #[test]
    fn a_batch_stores_its_header_row_first() {
        let batch = batch();
        let edge = Link::Edge {
            kind: EdgeKind::RootSession,
            child: id_in(CoreTable::Session, "s-2"),
            parent: id_in(CoreTable::Session, "s-1"),
        };
        let entries: Vec<BatchEntry> = batch.rows(&[edge]).map(|row| row.entry).collect();
        assert_eq!(entries, [BatchEntry::Header, BatchEntry::Link(edge)]);
        assert!(batch.rows(&[edge]).all(|row| row.batch == batch));
        let empty: Vec<BatchEntry> = batch.rows(&[]).map(|row| row.entry).collect();
        assert_eq!(empty, [BatchEntry::Header]);
    }

    #[test]
    fn header_and_edge_rows_round_trip() {
        assert_round_trip(&LinkRow {
            batch: batch(),
            entry: BatchEntry::Header,
        });
        let edge = Link::Edge {
            kind: EdgeKind::RootSession,
            child: id_in(CoreTable::Session, "s-2"),
            parent: id_in(CoreTable::Session, "s-1"),
        };
        assert_round_trip(&LinkRow {
            batch: batch(),
            entry: BatchEntry::Link(edge),
        });
    }

    #[test]
    fn header_row_is_stored_with_the_unit_as_child() {
        let json = serde_json::to_value(LinkRow {
            batch: batch(),
            entry: BatchEntry::Header,
        })
        .expect("serializes");
        assert_eq!(json["kind"], json!("batch"));
        assert_eq!(json["child_event_id"], json["unit"]);
        assert_eq!(json["parent_event_id"], json!(null));
    }

    #[test]
    fn rows_that_break_the_rules_fail_to_parse() {
        let mut edge_without_parent = serde_json::to_value(LinkRow {
            batch: batch(),
            entry: BatchEntry::Header,
        })
        .expect("serializes");
        edge_without_parent["kind"] = json!("root_session");
        assert!(serde_json::from_value::<LinkRow>(edge_without_parent).is_err());

        let mut unknown = serde_json::to_value(LinkRow {
            batch: batch(),
            entry: BatchEntry::Header,
        })
        .expect("serializes");
        unknown["kind"] = json!("nonsense");
        assert!(serde_json::from_value::<LinkRow>(unknown).is_err());

        let mut wrong_child = serde_json::to_value(LinkRow {
            batch: batch(),
            entry: BatchEntry::Header,
        })
        .expect("serializes");
        wrong_child["child_event_id"] = json!(id_in(CoreTable::Session, "other").to_string());
        assert!(serde_json::from_value::<LinkRow>(wrong_child).is_err());
    }

    #[test]
    fn unit_kind_text_round_trips() {
        for kind in UnitKind::ALL {
            assert_eq!(kind.to_string().parse::<UnitKind>(), Ok(*kind));
        }
        for bad in ["", "Turn", "turns"] {
            assert!(bad.parse::<UnitKind>().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_row_names_its_units() {
        let end = session_end("s-1", 1);
        assert_eq!(end.unit(UnitKind::Session), Some(Unit::Session(id("s-1"))));
        assert_eq!(end.unit(UnitKind::Turn), None);

        let call = CoreRow::LlmCall(Box::new(LlmCallRow {
            header: header(CoreTable::LlmCall, "req-1"),
            step: step(),
            request_id: "req-1".parse().expect("valid id"),
            claude_code_api_request_id: None,
            claude_code_agent_id: None,
            claude_code_agent_name: None,
            source_offset: None,
            requested_model: None,
            served_model: None,
            reasoning_effort: None,
            output_reasoning: None,
            tokens: TokenBuckets::default(),
            service_tier: None,
            claude_code_inference_geo: None,
            speed: None,
            requested_speed: None,
        }));
        let turn = call.unit(UnitKind::Turn).expect("the step names its turn");
        assert_eq!(
            turn,
            Unit::Turn {
                session: id("s-1"),
                turn: id("t-1")
            }
        );
        assert_eq!(turn.session(), id("s-1"));
        assert_eq!(
            (turn.kind(), turn.id()),
            (UnitKind::Turn, id_in(CoreTable::Turn, "t-1"))
        );

        let turn_row = CoreRow::Turn(Box::new(TurnRow {
            header: header(CoreTable::Turn, "t-2"),
            step: StepHeader {
                turn_id: None,
                ..step()
            },
            native_id: "t-2".parse().expect("valid id"),
            started_by: None,
            codex_model_context_window: None,
        }));
        assert_eq!(
            turn_row.unit(UnitKind::Turn),
            Some(Unit::Turn {
                session: id("s-1"),
                turn: id("t-2")
            })
        );
    }

    #[test]
    fn link_kinds_never_share_a_text() {
        let mut texts: Vec<&str> = EdgeKind::ALL.iter().map(|kind| kind.as_str()).collect();
        texts.extend(MarkKind::ALL.iter().map(|kind| kind.as_str()));
        texts.extend(HashKind::ALL.iter().map(|kind| kind.as_str()));
        texts.push(HEADER_KIND);
        let count = texts.len();
        texts.sort_unstable();
        texts.dedup();
        assert_eq!(texts.len(), count, "{texts:?}");
    }

    #[test]
    fn a_mark_round_trips_without_a_parent() {
        let row = batch()
            .rows(&[Link::Mark {
                kind: MarkKind::CutCall,
                child: id_in(CoreTable::LlmCall, "req-1"),
            }])
            .last()
            .expect("a mark row");
        assert_round_trip(&row);
    }

    #[test]
    fn a_hash_round_trips_and_stores_only_its_hash() {
        let hash = Sha256Hash::from_bytes([9; 32]);
        let row = batch()
            .rows(&[Link::Hash {
                kind: HashKind::RunHash,
                child: id_in(CoreTable::Message, "u-1"),
                hash,
            }])
            .last()
            .expect("a hash row");
        assert_round_trip(&row);
        let json = serde_json::to_value(&row).expect("serializes");
        assert_eq!(json["kind"], json!("run_hash"));
        assert_eq!(json["hash"], json!(hash.to_string()));
        assert_eq!(json["parent_event_id"], json!(null));

        // A hash row needs its hash and takes no parent, and no other row takes a hash.
        let mut without_hash = json.clone();
        without_hash["hash"] = json!(null);
        assert!(serde_json::from_value::<LinkRow>(without_hash).is_err());
        let mut with_parent = json;
        with_parent["parent_event_id"] = json!(id_in(CoreTable::Session, "s-1").to_string());
        assert!(serde_json::from_value::<LinkRow>(with_parent).is_err());
        let mut header_with_hash = serde_json::to_value(LinkRow {
            batch: batch(),
            entry: BatchEntry::Header,
        })
        .expect("serializes");
        header_with_hash["hash"] = json!(hash.to_string());
        assert!(serde_json::from_value::<LinkRow>(header_with_hash).is_err());
    }
}
