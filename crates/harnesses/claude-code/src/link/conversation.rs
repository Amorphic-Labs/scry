//! The conversation linking rules: a session's root, a failed request attempt to its call
//! with the cut and fallback marks, a compaction's summary request to its compaction, and each
//! transcript message line's run hash.

mod retry;
mod root;
mod run_hash;
mod summary;

use scry_pipeline::Linker;

pub(crate) fn linkers() -> Vec<Box<dyn Linker>> {
    vec![
        Box::new(root::RootSession::new()),
        Box::new(retry::Retry::new()),
        Box::new(summary::Summary::new()),
        Box::new(run_hash::RunHash::new()),
    ]
}

/// Links a session unit as the loop does: `linker` gets the rows among `rows` of the tables it
/// reads, the session of the first of them, and `related`.
#[cfg(test)]
fn link_session(
    linker: &dyn Linker,
    rows: &[scry_schema::CoreRow],
    related: &[scry_schema::CoreRow],
) -> Vec<scry_schema::Link> {
    let read: Vec<_> = rows
        .iter()
        .filter(|row| linker.reads().contains(&row.table()))
        .cloned()
        .collect();
    let session = read[0].session_id().expect("a session");
    linker.link(&scry_pipeline::LinkInput {
        unit: scry_schema::Unit::Session(session),
        rows: &read,
        related,
        raw: scry_pipeline::RawLines::Read(&[]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_harness_runs_every_conversation_linker_at_its_declared_version() {
        // A version change relinks every unit, so it is a deliberate edit here.
        let linkers: Vec<(String, u32)> = linkers()
            .iter()
            .map(|linker| (linker.id().to_string(), linker.version()))
            .collect();
        assert_eq!(
            linkers,
            [
                ("claude-code.root_session".to_owned(), 2),
                ("claude-code.retry".to_owned(), 1),
                ("claude-code.summary".to_owned(), 1),
                ("claude-code.run_hash".to_owned(), 1)
            ]
        );
    }
}
