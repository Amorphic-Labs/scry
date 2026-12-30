//! The linking stage's rules.

use std::collections::HashMap;
use std::time::Duration;

use scry_schema::{
    CoreRow, CoreTable, EdgeKind, Link, LinkerId, SessionId, SessionRow, StreamName, Unit, UnitKind,
};

use crate::RawRecord;

/// A pure linking rule over one settled unit.
///
/// The loop fetches every input and owns settling; `link` does no I/O and reads no clock, so
/// the same rule could run as query-time SQL or as a backfill and decide the same links. Each
/// linker has its own cursor loop and settle tasks: the loop queues units for this linker only,
/// and only from rows that the harness supplying it wrote
/// ([`ExtId::writes`](scry_schema::ExtId::writes)), except that a session row of
/// any harness queues this harness's sessions below it.
pub trait Linker: Send + Sync {
    /// The rule's id, which with its version keys its batches.
    fn id(&self) -> &LinkerId;

    /// The version; a bump relinks every unit. Versions only increase: undoing a rule change
    /// ships as a higher version, because a lower one's batches would never be newest.
    fn version(&self) -> u32;

    /// The unit it links.
    fn unit(&self) -> UnitKind;

    /// The core tables whose rows of the unit it reads.
    fn reads(&self) -> &[CoreTable];

    /// The dependencies beyond rows selected by the unit's native identity.
    fn related(&self) -> Related;

    /// The longest wait from the first enqueue while rows keep arriving. `None` leaves
    /// the wait uncapped. The server sets its own bound for [`Related::CodexSpanTraces`].
    fn wait_max(&self) -> Option<Duration> {
        None
    }

    /// The streams of file lines whose raw records it reads: for each session of the unit's rows
    /// of these streams, the loop hands it in [`LinkInput::raw`] every record of one range of the
    /// session's file, read by the raw table's key, never by a scan ([`SessionLines`]). Additive:
    /// a linker reads only core tables unless it names a stream, and none by default.
    fn raw_line_streams(&self) -> &[StreamName] {
        &[]
    }

    /// Whether a turn linker links its turn in every session that can name it, not only the
    /// unit's own: the session's tree root and the sessions below it that name that root, as a
    /// Claude Code subagent's lines carry its parent's turn. Each session's related rows and raw
    /// lines are read as its own. The loop ignores it for a session unit. Additive: false by
    /// default.
    fn links_turn_in_every_session(&self) -> bool {
        false
    }

    /// The links the unit's rows show. Linkers emit edges, marks and hashes;
    /// [`LinkBatch::rows`](scry_schema::LinkBatch::rows) adds the batch's header row.
    fn link(&self, input: &LinkInput<'_>) -> Vec<Link>;
}

/// Dependencies beyond rows selected by the unit's native identity. Every input row counts
/// once in the unit's version and digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Related {
    /// Only the unit's own rows.
    Nothing,
    /// Every `core_session` row above the unit's session, through `parent_session_id`, of
    /// any harness. Only a session linker whose [`reads`](Linker::reads) include
    /// `core_session` declares it: a late ancestor re-queues sessions, and its row reaches the
    /// linker only through that cursor.
    SessionAncestors,
    /// Every Codex span in the traces of the turn's spans. The unit reader already includes
    /// these rows; consuming any owned span in those traces requeues their known turns.
    CodexSpanTraces,
    /// For each session of the unit's rows, its `core_message` rows from its latest `assistant`
    /// message before its first message of the unit, by `source_offset`, up to that first message:
    /// that `assistant` message, then the lines of a run of user lines still open at the unit's
    /// start, which Claude Code sends with the unit's first lines as one message, and the notices
    /// and attachments between them. With no `assistant` message before, they reach back to the
    /// file's start. Over the loop's cap, the unit's raw lines read as [`RawLines::OverBound`],
    /// whatever streams the linker names. Nothing requeues the unit for them: a session's file is
    /// written in order, so they arrive before the unit's own lines.
    MessagesSinceLastAssistant,
}

/// One settled unit's rows, as the loop hands them to a linker.
#[derive(Clone, Copy, Debug)]
pub struct LinkInput<'a> {
    /// The unit.
    pub unit: Unit,
    /// The unit's rows from the tables the linker reads.
    pub rows: &'a [CoreRow],
    /// The other units' rows it declared.
    pub related: &'a [CoreRow],
    /// The raw lines of each session of `rows` and `related`; none read for a linker that
    /// [reads no stream's raw lines](Linker::raw_line_streams).
    pub raw: RawLines<'a>,
}

/// The raw lines a linker that [reads raw lines](Linker::raw_line_streams) gets for its unit.
#[derive(Clone, Copy, Debug)]
pub enum RawLines<'a> {
    /// The lines of each session the unit's rows and related rows of the linker's streams
    /// belong to; a range from the file's start may lack opening lines that write no row.
    Read(&'a [SessionLines]),
    /// The unit's related rows or their raw lines exceed the loop's bound, so none were read:
    /// the linker links nothing a partial read would decide, and marks why.
    OverBound,
}

/// The raw records of one range of a session's file, one per byte offset, in file order.
///
/// The loop hands a linker the range from the session's last `assistant` line before the unit
/// (the file's start when it has none) through its last line of the unit, the lines no row came
/// from included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionLines {
    /// The session whose file holds them.
    pub session: SessionId,
    /// The lines, by their offset.
    lines: Box<[FileLine]>,
}

impl SessionLines {
    /// `session`'s lines in `records`, a file's records as read: one per byte offset
    /// (`scry.offset`), in file order. A line captured twice is one line, kept from its earliest
    /// record by block and block offset, and a record with no offset is none.
    pub fn new(session: SessionId, records: Vec<RawRecord>) -> Self {
        let mut lines: Vec<FileLine> = records
            .into_iter()
            .filter_map(|record| {
                Some(FileLine {
                    file_offset: record.file_offset()?,
                    record,
                })
            })
            .collect();
        lines.sort_by_key(|line| (line.file_offset, line.record.block, line.record.offset));
        lines.dedup_by_key(|line| line.file_offset);
        Self {
            session,
            lines: lines.into(),
        }
    }

    /// The lines, in file order.
    pub fn lines(&self) -> &[FileLine] {
        &self.lines
    }
}

/// One line of a file: its raw record, at its byte offset in the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLine {
    file_offset: u64,
    record: RawRecord,
}

impl FileLine {
    /// Its byte offset in the file (`scry.offset`).
    pub const fn file_offset(&self) -> u64 {
        self.file_offset
    }

    /// Its raw record.
    pub const fn record(&self) -> &RawRecord {
        &self.record
    }
}

impl LinkInput<'_> {
    /// The `root_session` edge from a session unit's session to its tree's root, climbing through
    /// the session rows in `related`. A session without a parent roots its own tree, and so does
    /// one below a parent that `roots_own_tree` picks out. A root a record names stands until that
    /// session's row arrives, and the climb goes on from there.
    ///
    /// `None` for a session that roots its own tree or whose row already names the root, while a
    /// session on the way has no row, for a cycle in bad data, and for a unit with no session row.
    pub fn root_session_edge(&self, roots_own_tree: impl Fn(&SessionRow) -> bool) -> Option<Link> {
        // A session unit's only `core_session` row is the session's own.
        let session = self.rows.iter().find_map(|row| match row {
            CoreRow::Session(session) => Some(session),
            _ => None,
        })?;
        let ancestors: HashMap<SessionId, Above> = self
            .related
            .iter()
            .filter_map(|row| match row {
                CoreRow::Session(ancestor) => {
                    Some((ancestor.id(), Above::of(ancestor, &roots_own_tree)))
                }
                _ => None,
            })
            .collect();
        let root = tree_root(Above::of(session, &roots_own_tree), &ancestors)?;
        (Some(root) != session.root_session_id).then(|| Link::Edge {
            kind: EdgeKind::RootSession,
            child: session.header.event_id,
            parent: root.into(),
        })
    }
}

/// What a session's row says about the sessions above it.
#[derive(Clone, Copy, Debug)]
enum Above {
    /// Its record names a root, which may itself sit below another session (a Claude Code
    /// subagent's names its parent, which may be a fork), so the climb goes on from there once
    /// that session's row arrives.
    NamedRoot(SessionId),
    /// It sits below this session.
    Parent(SessionId),
    /// It roots its own tree.
    IsRoot,
}

impl Above {
    fn of(session: &SessionRow, roots_own_tree: impl Fn(&SessionRow) -> bool) -> Self {
        match (session.root_session_id, session.parent_session_id) {
            (Some(root), _) => Self::NamedRoot(root),
            (None, Some(parent)) if !roots_own_tree(session) => Self::Parent(parent),
            (None, _) => Self::IsRoot,
        }
    }
}

/// The root of the tree above a session whose row says `above`, read from its ancestors'
/// rows. `None` for a root itself, and while a session on the way has no row, except that a
/// root a record names stands until its own row arrives. It climbs at most once per ancestor,
/// so a cycle in bad data gives `None`.
fn tree_root(above: Above, ancestors: &HashMap<SessionId, Above>) -> Option<SessionId> {
    let (mut next, mut named_root) = match above {
        Above::IsRoot => return None,
        Above::Parent(parent) => (parent, None),
        Above::NamedRoot(root) => (root, Some(root)),
    };
    for _ in 0..=ancestors.len() {
        match ancestors.get(&next) {
            Some(&Above::Parent(parent)) => (next, named_root) = (parent, None),
            Some(&Above::NamedRoot(root)) => (next, named_root) = (root, Some(root)),
            Some(Above::IsRoot) => return Some(next),
            None => return named_root,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use chrono::DateTime;
    use scry_schema::test_util::root_session_edge;
    use scry_schema::{HarnessKind, Owner, RawRef, RawTable, Relation, RowHeader, TenantId};
    use uuid::Uuid;

    use super::*;

    struct TurnLinker(LinkerId);

    impl Linker for TurnLinker {
        fn id(&self) -> &LinkerId {
            &self.0
        }

        fn version(&self) -> u32 {
            1
        }

        fn unit(&self) -> UnitKind {
            UnitKind::Turn
        }

        fn reads(&self) -> &[CoreTable] {
            &[CoreTable::Message]
        }

        fn related(&self) -> Related {
            Related::Nothing
        }

        fn link(&self, _: &LinkInput<'_>) -> Vec<Link> {
            Vec::new()
        }
    }

    #[test]
    fn a_turn_linker_defaults_to_core_rows_in_its_own_session() {
        let linker = TurnLinker("synthetic.turn".parse().expect("a valid linker id"));
        assert!(!linker.links_turn_in_every_session());
        assert_eq!(linker.raw_line_streams(), []);
    }

    fn kind() -> HarnessKind {
        "synthetic".parse().expect("a valid kind")
    }

    fn id(native: &str) -> SessionId {
        SessionId::derive(
            Owner::Harness(&kind()),
            &[&native.parse().expect("a valid native id")],
        )
    }

    /// The row of session `native`, below `parent` when given, naming `root` when given.
    fn session(native: &str, parent: Option<(&str, Relation)>, root: Option<&str>) -> CoreRow {
        CoreRow::Session(Box::new(SessionRow {
            header: RowHeader {
                tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
                event_id: id(native).into(),
                ts: DateTime::UNIX_EPOCH,
                host: None,
                stream: "synthetic.transcript".parse().expect("a valid stream"),
                harness_version: None,
                normalizer_version: 1,
                raw_ref: RawRef {
                    table: RawTable::Logs,
                    block: 0,
                    offset: 0,
                },
                attributes: BTreeMap::new(),
            },
            native_id: native.parse().expect("a valid native id"),
            harness: kind(),
            entrypoint: None,
            cwd: None,
            git_branch: None,
            codex_git_commit: None,
            git_repository_url: None,
            parent_session_id: parent.map(|(parent, _)| id(parent)),
            root_session_id: root.map(id),
            relation: parent.map(|(_, relation)| relation),
            spawned_by: None,
            agent_type: None,
        }))
    }

    fn subagent_of(parent: &str) -> (&str, Relation) {
        (parent, Relation::Subagent)
    }

    /// The edge `rows`' session gets from `related`, where a fork roots its own tree.
    fn edge(rows: &[CoreRow], related: &[CoreRow]) -> Option<Link> {
        let input = LinkInput {
            unit: Unit::Session(
                rows.first()
                    .and_then(CoreRow::session_id)
                    .unwrap_or(id("none")),
            ),
            rows,
            related,
            raw: RawLines::Read(&[]),
        };
        input.root_session_edge(|session| session.relation == Some(Relation::Fork))
    }

    fn root_edge(child: &str, root: &str) -> Link {
        root_session_edge(id(child).into(), id(root))
    }

    #[test]
    fn a_session_links_to_its_root_once_every_ancestor_arrived() {
        let rows = [session("s-3", Some(subagent_of("s-2")), None)];
        let parent = session("s-2", Some(subagent_of("s-1")), None);
        assert_eq!(edge(&rows, std::slice::from_ref(&parent)), None);
        assert_eq!(
            edge(&rows, &[parent, session("s-1", None, None)]),
            Some(root_edge("s-3", "s-1"))
        );
    }

    #[test]
    fn a_named_root_stands_until_its_row_arrives_and_the_climb_goes_on_from_it() {
        let rows = [session("s-3", Some(subagent_of("s-2")), None)];
        let parent = session("s-2", Some(subagent_of("s-1")), Some("s-1"));
        assert_eq!(
            edge(&rows, std::slice::from_ref(&parent)),
            Some(root_edge("s-3", "s-1"))
        );
        let below = session("s-1", Some(subagent_of("s-0")), None);
        assert_eq!(
            edge(&rows, &[parent.clone(), below.clone()]),
            None,
            "the named root's own parent is still missing"
        );
        let top = session("s-0", None, None);
        assert_eq!(
            edge(&rows, &[parent, below.clone(), top.clone()]),
            Some(root_edge("s-3", "s-0"))
        );

        // A session whose own row names the root links only once the climb passes it.
        let named = [session("s-2", Some(subagent_of("s-1")), Some("s-1"))];
        assert_eq!(edge(&named, &[]), None);
        assert_eq!(edge(&named, &[session("s-1", None, None)]), None);
        assert_eq!(edge(&named, &[below, top]), Some(root_edge("s-2", "s-0")));
    }

    #[test]
    fn a_session_the_rule_picks_out_roots_its_own_tree() {
        let fork = session("s-fork", Some(("s-1", Relation::Fork)), None);
        let root = session("s-1", None, None);
        assert_eq!(
            edge(std::slice::from_ref(&fork), std::slice::from_ref(&root)),
            None
        );
        let child = [session("s-child", Some(subagent_of("s-fork")), None)];
        assert_eq!(
            edge(&child, &[fork.clone(), root.clone()]),
            Some(root_edge("s-child", "s-fork"))
        );

        // Under a rule that picks out nothing, the climb goes past the fork.
        let input = LinkInput {
            unit: Unit::Session(id("s-child")),
            rows: &child,
            related: &[fork, root],
            raw: RawLines::Read(&[]),
        };
        assert_eq!(
            input.root_session_edge(|_| false),
            Some(root_edge("s-child", "s-1"))
        );
    }

    #[test]
    fn a_root_a_cycle_or_no_session_links_nothing() {
        assert_eq!(edge(&[session("s-1", None, None)], &[]), None);
        let cycle = [
            session("s-a", Some(subagent_of("s-b")), None),
            session("s-b", Some(subagent_of("s-a")), None),
        ];
        assert_eq!(
            edge(&[session("s-c", Some(subagent_of("s-a")), None)], &cycle),
            None
        );
        assert_eq!(edge(&[], &[]), None);
    }

    /// A file line at byte offset `at` of the file, held at `block` and `offset` of the raw
    /// table, or a record with no file offset when `at` is `None`.
    fn record(at: Option<u64>, block: u64, offset: u64) -> RawRecord {
        let attributes = at
            .map(|at| (crate::envelope::OFFSET.to_owned(), at.to_string()))
            .into_iter()
            .collect();
        RawRecord {
            block,
            offset,
            tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
            stream: "synthetic.transcript".parse().expect("a valid stream"),
            resource: BTreeMap::new(),
            host: None,
            harness_version: None,
            signal: crate::RawSignal::Log(crate::RawLog {
                timestamp: DateTime::UNIX_EPOCH,
                event_name: String::new(),
                body: "{}".to_owned(),
                attributes,
                trace_id: None,
                span_id: None,
            }),
        }
    }

    #[test]
    fn a_files_lines_are_one_per_offset_in_file_order_from_the_earliest_record() {
        let lines = SessionLines::new(
            id("s-1"),
            vec![
                record(Some(20), 1, 0),
                record(Some(3), 4, 0),
                record(None, 1, 1),
                // The line at 20 captured again, later.
                record(Some(20), 5, 0),
                record(Some(3), 2, 7),
            ],
        );
        let kept: Vec<(u64, RawRef)> = lines
            .lines()
            .iter()
            .map(|line| (line.file_offset(), line.record().raw_ref()))
            .collect();
        let at = |block, offset| RawRef {
            table: RawTable::Logs,
            block,
            offset,
        };
        assert_eq!(kept, [(3, at(2, 7)), (20, at(1, 0))]);
    }
}
