//! The synthetic harness's linking rule: a subagent session's root through its parents.

use scry_pipeline::{LinkInput, Linker, Related};
use scry_schema::{CoreTable, Link, LinkerId, UnitKind};

/// Links a session below a parent to the root of its tree, once every session above it has
/// arrived; until then it links nothing, and a late ancestor relinks it.
pub(crate) struct RootSession {
    id: LinkerId,
}

impl RootSession {
    pub(crate) fn new() -> Self {
        Self {
            id: "synthetic.root_session".parse().expect("a valid linker id"),
        }
    }
}

impl Linker for RootSession {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        1
    }

    fn unit(&self) -> UnitKind {
        UnitKind::Session
    }

    // The session end settles the unit before the idle timeout.
    fn reads(&self) -> &[CoreTable] {
        &[CoreTable::Session, CoreTable::SessionEnd]
    }

    fn related(&self) -> Related {
        Related::SessionAncestors
    }

    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        input.root_session_edge(|_| false).into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use chrono::DateTime;
    use scry_schema::test_util::root_session_edge;
    use scry_schema::{
        CoreRow, HarnessKind, Owner, RawRef, RawTable, RowHeader, SessionId, SessionRow, Unit,
    };

    use super::*;

    fn id(native: &str) -> SessionId {
        let kind: HarnessKind = "synthetic".parse().expect("valid kind");
        SessionId::derive(Owner::Harness(&kind), &[&native.parse().expect("valid id")])
    }

    fn session(native: &str, parent: Option<&str>, root: Option<&str>) -> CoreRow {
        CoreRow::Session(Box::new(SessionRow {
            header: RowHeader {
                tenant_id: "0b1d6f5e-3c2a-4f7b-9e8d-1a2b3c4d5e6f"
                    .parse()
                    .expect("valid"),
                event_id: id(native).into(),
                ts: DateTime::UNIX_EPOCH,
                host: None,
                stream: "synthetic.transcript".parse().expect("valid"),
                harness_version: None,
                normalizer_version: 1,
                raw_ref: RawRef {
                    table: RawTable::Logs,
                    block: 1,
                    offset: 0,
                },
                attributes: BTreeMap::new(),
            },
            native_id: native.parse().expect("valid id"),
            harness: "synthetic".parse().expect("valid kind"),
            entrypoint: None,
            cwd: None,
            git_branch: None,
            codex_git_commit: None,
            git_repository_url: None,
            parent_session_id: parent.map(id),
            root_session_id: root.map(id),
            relation: None,
            spawned_by: None,
            agent_type: None,
        }))
    }

    fn link(native: &str, rows: &[CoreRow], related: &[CoreRow]) -> Vec<Link> {
        RootSession::new().link(&LinkInput {
            unit: Unit::Session(id(native)),
            rows,
            related,
            raw: scry_pipeline::RawLines::Read(&[]),
        })
    }

    fn root_edge(child: &str, root: &str) -> Vec<Link> {
        vec![root_session_edge(id(child).into(), id(root))]
    }

    #[test]
    fn a_grandchild_links_to_the_root_once_every_ancestor_arrived() {
        let rows = [session("s-3", Some("s-2"), None)];
        assert_eq!(link("s-3", &rows, &[]), Vec::new(), "no ancestor yet");
        let parent = session("s-2", Some("s-1"), None);
        assert_eq!(
            link("s-3", &rows, std::slice::from_ref(&parent)),
            Vec::new(),
            "the root is still missing"
        );
        assert_eq!(
            link("s-3", &rows, &[parent, session("s-1", None, None)]),
            root_edge("s-3", "s-1")
        );
    }

    #[test]
    fn a_child_links_to_its_parent_when_that_is_the_root() {
        let rows = [session("s-2", Some("s-1"), None)];
        assert_eq!(
            link("s-2", &rows, &[session("s-1", None, None)]),
            root_edge("s-2", "s-1")
        );
    }

    #[test]
    fn an_ancestors_named_root_stands_until_its_row_arrives() {
        let rows = [session("s-3", Some("s-2"), None)];
        assert_eq!(
            link("s-3", &rows, &[session("s-2", Some("s-1"), Some("s-0"))]),
            root_edge("s-3", "s-0")
        );
    }

    #[test]
    fn roots_named_roots_and_cycles_link_nothing() {
        assert_eq!(link("s-1", &[session("s-1", None, None)], &[]), Vec::new());
        assert_eq!(
            link(
                "s-2",
                &[session("s-2", Some("s-1"), Some("s-1"))],
                &[session("s-1", None, None)]
            ),
            Vec::new(),
            "a session whose record names its root"
        );
        let cycle = [
            session("s-a", Some("s-b"), None),
            session("s-b", Some("s-a"), None),
        ];
        assert_eq!(
            link("s-c", &[session("s-c", Some("s-a"), None)], &cycle),
            Vec::new()
        );
        assert_eq!(link("s-1", &[], &[]), Vec::new(), "no session row");
    }
}
