//! `core_uncounted_record`: the records no total counts, each with the reason.

use serde::{Deserialize, Serialize};

use crate::class::Column;
use crate::{HostPath, LlmCallId, RecordKind, RowHeader, SessionId};

string_enum! {
    /// Why a record, or the tokens in it, count toward no total.
    pub enum UncountedReason {
        /// The record isn't one its harness writes: cut short, no JSON, or a field it always has
        /// missing or of another type.
        Damaged => "damaged",
        /// A reply with a token count below zero or past what its model can take. Its text is
        /// shown, and none of its tokens count.
        ImplausibleTokens => "implausible_tokens",
        /// A kind of line this version of scry doesn't know.
        UnknownKind => "unknown_kind",
        /// Past the largest record the agent sends, so only its size was sent.
        TooLarge => "too_large",
    }
}

/// A `core_uncounted_record` row: one record that no total counts, and where it is.
///
/// The normalizer that counts the record writes it, under an `event_id` from the record's content,
/// its place and the reason
/// ([`EventId::for_uncounted_record`](crate::EventId::for_uncounted_record)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UncountedRecordRow {
    /// The row header; `ts` is the record's own time, or when the agent read one that states none.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session the record names; `None` when none can be read.
    pub session_id: Option<SessionId>,
    /// The record's kind; `None` when none can be read.
    pub record_kind: Option<RecordKind>,
    /// The call whose reply it is, which other records can hold too: Claude Code writes a line for
    /// each block of a reply. `None` when it names none.
    pub llm_call_id: Option<LlmCallId>,
    /// Why it isn't counted.
    pub reason: UncountedReason,
    /// The file the record is a line of; `None` for a record of no file.
    pub file: Option<HostPath>,
    /// The line's number in the file, from 1; `None` for a line an older agent sent, which didn't
    /// count them.
    pub line: Option<u64>,
    /// The line's byte offset in the file.
    pub source_offset: Option<u64>,
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("record_kind"),
    Column::meta("llm_call_id"),
    Column::meta("reason"),
    Column::identity("file"),
    Column::meta("line"),
    Column::meta("source_offset"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, id};

    pub(crate) fn uncounted_record_row() -> UncountedRecordRow {
        UncountedRecordRow {
            header: header(CoreTable::UncountedRecord, "x-1"),
            session_id: Some(id("s-1")),
            record_kind: Some("assistant".parse().expect("valid kind")),
            llm_call_id: Some(id("req-1")),
            reason: UncountedReason::ImplausibleTokens,
            file: Some("/work/s-1.jsonl".parse().expect("a valid path")),
            line: Some(7),
            source_offset: Some(4_096),
        }
    }

    #[test]
    fn uncounted_record_round_trip() {
        assert_round_trip(CoreTable::UncountedRecord, &uncounted_record_row());
        assert_round_trip(
            CoreTable::UncountedRecord,
            &UncountedRecordRow {
                session_id: None,
                record_kind: None,
                llm_call_id: None,
                file: None,
                line: None,
                source_offset: None,
                ..uncounted_record_row()
            },
        );
    }
}
