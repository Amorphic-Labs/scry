//! The delegation rule: a session T3 Code ran for a thread another agent started through T3
//! Code's MCP tools links to the session that agent ran in.

use scry_pipeline::{LinkInput, Linker, Related};
use scry_schema::{CoreRow, CoreTable, EdgeKind, Link, LinkerId, UnitKind};

/// Links a session to the session that delegated it, as its newest orchestrator row names it.
pub(crate) struct Delegate {
    id: LinkerId,
}

impl Delegate {
    pub(crate) fn new() -> Self {
        Self {
            id: "t3code.delegate".parse().expect("a valid linker id"),
        }
    }
}

impl Linker for Delegate {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        1
    }

    fn unit(&self) -> UnitKind {
        UnitKind::Session
    }

    fn reads(&self) -> &[CoreTable] {
        &[CoreTable::SessionOrchestrator]
    }

    fn related(&self) -> Related {
        Related::Nothing
    }

    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        // A thread's lineage is fixed once set, but its first message can come after its first
        // read, so the newest row knows best, ordered as scry-query's `NEWEST_ROW_ORDER` orders
        // rows: by time, then raw block and offset.
        let newest = input
            .rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::SessionOrchestrator(row) => Some(row),
                _ => None,
            })
            .max_by_key(|row| {
                (
                    row.header.ts,
                    row.header.raw_ref.block,
                    row.header.raw_ref.offset,
                )
            });
        newest
            .and_then(|row| {
                Some(Link::Edge {
                    kind: EdgeKind::Delegate,
                    child: row.session_id.into(),
                    parent: row.delegated_by?.into(),
                })
            })
            .into_iter()
            .collect()
    }
}
