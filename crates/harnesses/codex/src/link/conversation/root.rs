//! A subagent session's root through its parents. A fork starts its own tree, so the climb stops
//! at a fork, and a fork itself links nothing.

use scry_pipeline::{LinkInput, Linker, Related};
use scry_schema::{CoreTable, Link, LinkerId, Relation, UnitKind};

/// Links a session below a parent to its tree's root once every session above it has
/// arrived; until then it links nothing, and a late ancestor relinks it.
pub(crate) struct RootSession {
    id: LinkerId,
}

impl RootSession {
    pub(crate) fn new() -> Self {
        Self {
            id: "codex.root_session".parse().expect("a valid linker id"),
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
        input
            .root_session_edge(|session| session.relation == Some(Relation::Fork))
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use scry_schema::test_util::root_session_edge;
    use scry_schema::{CoreRow, HarnessKind, SessionId, SessionRow, Unit};

    use super::*;
    use crate::normalize::conversation::session_id;
    use crate::test_rows::{header, native};

    fn id(thread: &str) -> SessionId {
        session_id(&native(thread))
    }

    fn session(thread: &str, parent: Option<(&str, Relation)>, root: Option<&str>) -> CoreRow {
        CoreRow::Session(Box::new(SessionRow {
            header: header(id(thread).into(), DateTime::UNIX_EPOCH),
            native_id: native(thread),
            harness: HarnessKind::Codex,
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

    fn link(thread: &str, rows: &[CoreRow], related: &[CoreRow]) -> Vec<Link> {
        RootSession::new().link(&LinkInput {
            unit: Unit::Session(id(thread)),
            rows,
            related,
            raw: scry_pipeline::RawLines::Read(&[]),
        })
    }

    #[test]
    fn a_subagent_links_to_the_root_once_every_ancestor_arrived() {
        let rows = [session("s-3", Some(("s-2", Relation::Subagent)), None)];
        let parent = session("s-2", Some(("s-1", Relation::Subagent)), None);
        assert_eq!(link("s-3", &rows, std::slice::from_ref(&parent)), []);
        assert_eq!(
            link("s-3", &rows, &[parent, session("s-1", None, None)]),
            [root_session_edge(id("s-3").into(), id("s-1"))]
        );
    }

    #[test]
    fn a_fork_roots_its_own_tree() {
        // A fork links nothing, and a subagent below a fork climbs no further than the fork.
        let fork = session("s-fork", Some(("s-1", Relation::Fork)), None);
        assert_eq!(
            link(
                "s-fork",
                std::slice::from_ref(&fork),
                &[session("s-1", None, None)]
            ),
            []
        );
        let child = [session(
            "s-child",
            Some(("s-fork", Relation::Subagent)),
            None,
        )];
        assert_eq!(
            link("s-child", &child, &[fork, session("s-1", None, None)]),
            [root_session_edge(id("s-child").into(), id("s-fork"))]
        );
    }

    #[test]
    fn an_ancestors_named_root_is_linked_and_a_session_naming_its_own_links_nothing() {
        let named = [session(
            "s-2",
            Some(("s-1", Relation::Subagent)),
            Some("s-0"),
        )];
        assert_eq!(
            link("s-2", &named, &[]),
            [],
            "its own record names the root"
        );
        let rows = [session("s-3", Some(("s-2", Relation::Subagent)), None)];
        let parent = session("s-2", Some(("s-1", Relation::Subagent)), Some("s-0"));
        assert_eq!(
            link("s-3", &rows, &[parent]),
            [root_session_edge(id("s-3").into(), id("s-0"))]
        );
    }

    #[test]
    fn a_cycle_or_no_session_links_nothing() {
        let cycle = [
            session("s-a", Some(("s-b", Relation::Subagent)), None),
            session("s-b", Some(("s-a", Relation::Subagent)), None),
        ];
        let rows = [session("s-c", Some(("s-a", Relation::Subagent)), None)];
        assert_eq!(link("s-c", &rows, &cycle), []);
        assert_eq!(link("s-1", &[], &[]), []);
    }
}
