//! A session's root through its parents, for a session whose record names none, such as a fork,
//! and for a subagent whose record names its parent, when that parent is a fork.

use scry_pipeline::{LinkInput, Linker, Related};
use scry_schema::{CoreTable, Link, LinkerId, UnitKind};

/// Links a session to its tree's root when its row names another root or none: a fork, or a
/// fork's subagent. It links nothing for a root, for a session whose row already names the
/// root, or until the sessions above it have arrived, when a late ancestor relinks it.
pub(crate) struct RootSession {
    id: LinkerId,
}

impl RootSession {
    pub(crate) fn new() -> Self {
        Self {
            id: "claude-code.root_session"
                .parse()
                .expect("a valid linker id"),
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

    // A fork sits below the session it was forked from, so the climb goes past it.
    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        input.root_session_edge(|_| false).into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use scry_schema::CoreRow;
    use scry_schema::test_util::root_session_edge;
    use serde_json::{Value, json};

    use super::*;
    use crate::link::conversation::link_session;
    use crate::normalize::conversation::records::{rows, transcript};

    /// The session rows of one transcript `line`.
    fn session_rows(line: &Value) -> Vec<CoreRow> {
        rows(&transcript(&[line.to_string()]))
            .into_iter()
            .filter(|row| row.table() == CoreTable::Session)
            .collect()
    }

    /// The session rows of root session `s-1`.
    fn root() -> Vec<CoreRow> {
        session_rows(
            &json!({ "type": "user", "uuid": "u-0", "sessionId": "s-1", "timestamp": "2026-11-02T17:00:00.000Z", "message": { "role": "user", "content": "Hi." } }),
        )
    }

    /// The session rows of `session`'s subagent `agent`, whose line names `session` as its root.
    fn subagent(agent: &str, session: &str) -> Vec<CoreRow> {
        session_rows(&json!({
            "type": "user", "uuid": format!("{agent}-u"), "sessionId": session, "agentId": agent,
            "isSidechain": true, "timestamp": "2026-11-02T17:00:00.000Z",
            "message": { "role": "user", "content": "Find it." },
        }))
    }

    /// The session rows of a session `native` whose first line was copied from `forked_from`.
    fn fork(native: &str, forked_from: &str) -> Vec<CoreRow> {
        session_rows(&json!({
            "type": "user", "uuid": format!("{native}-u"), "sessionId": native,
            "timestamp": "2026-11-02T17:00:00.000Z", "promptId": "p-1",
            "forkedFrom": { "sessionId": forked_from, "messageUuid": "u-0" },
            "message": { "role": "user", "content": "Hi." },
        }))
    }

    #[test]
    fn a_fork_of_a_fork_links_to_the_first_session_once_every_ancestor_arrived() {
        let (root, middle, leaf) = (root(), fork("s-2", "s-1"), fork("s-3", "s-2"));
        assert_eq!(
            link_session(&RootSession::new(), &leaf, &middle),
            Vec::new(),
            "the root is still missing"
        );
        let related: Vec<CoreRow> = middle.iter().chain(&root).cloned().collect();
        assert_eq!(
            link_session(&RootSession::new(), &leaf, &related),
            [root_session_edge(
                leaf[0].header().event_id,
                root[0].session_id().expect("a session")
            )]
        );
        assert_eq!(
            link_session(&RootSession::new(), &root, &[]),
            Vec::new(),
            "a root links nothing"
        );
    }

    #[test]
    fn a_fork_of_a_subagent_links_to_the_root_the_subagent_names() {
        let leaf = fork("s-f", "a-1");
        // The subagent's row names the root, so the root's own row needn't have arrived.
        assert_eq!(
            link_session(&RootSession::new(), &leaf, &subagent("a-1", "s-1")),
            [root_session_edge(
                leaf[0].header().event_id,
                root()[0].session_id().expect("a session")
            )]
        );
    }

    #[test]
    fn a_subagent_of_a_fork_links_past_the_fork_its_line_names_once_the_root_arrived() {
        // The subagent's line names the fork `s-f` as its root; the fork sits below `s-1`.
        let (leaf, forked) = (subagent("a-9", "s-f"), fork("s-f", "s-1"));
        assert_eq!(
            link_session(&RootSession::new(), &leaf, &forked),
            Vec::new(),
            "the fork's root is still missing"
        );
        let related: Vec<CoreRow> = forked.iter().chain(&root()).cloned().collect();
        assert_eq!(
            link_session(&RootSession::new(), &leaf, &related),
            [root_session_edge(
                leaf[0].header().event_id,
                root()[0].session_id().expect("a session")
            )]
        );
    }

    #[test]
    fn a_subagent_whose_line_names_its_root_and_a_cycle_link_nothing() {
        assert_eq!(
            link_session(&RootSession::new(), &subagent("a-1", "s-1"), &[]),
            Vec::new()
        );
        assert_eq!(
            link_session(&RootSession::new(), &subagent("a-1", "s-1"), &root()),
            Vec::new(),
            "its named root is the root"
        );
        let cycle: Vec<CoreRow> = fork("s-a", "s-b")
            .into_iter()
            .chain(fork("s-b", "s-a"))
            .collect();
        assert_eq!(
            link_session(&RootSession::new(), &fork("s-c", "s-a"), &cycle),
            Vec::new()
        );
    }
}
