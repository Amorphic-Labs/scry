//! `core_compaction`: a harness shrinking a session's context.

use serde::{Deserialize, Serialize};

use super::{RowHeader, StepHeader};
use crate::LlmCallId;
use crate::class::Column;

string_enum! {
    /// What started a compaction.
    pub enum CompactionTrigger {
        /// The person asked for it.
        Manual => "manual",
        /// The harness started it at its context threshold.
        Auto => "auto",
    }
}

/// A `core_compaction` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The step header.
    #[serde(flatten)]
    pub step: StepHeader,
    /// What started it.
    pub trigger: Option<CompactionTrigger>,
    /// The summary call, when the record names it (Codex `compaction_response_id`), else a
    /// `summary_of` link (Claude Code).
    pub llm_call_id: Option<LlmCallId>,
    /// The context's tokens before: the summary call's input.
    pub tokens_before: Option<u64>,
    /// The context's tokens after, where the harness counts them (Claude Code `postTokens`).
    pub tokens_after: Option<u64>,
    /// The harness's own estimate of the tokens after, where it only estimates (Codex).
    pub tokens_after_estimated: Option<u64>,
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("trigger"),
    Column::meta("llm_call_id"),
    Column::meta("tokens_before"),
    Column::meta("tokens_after"),
    Column::meta("tokens_after_estimated"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, id, step};

    pub(crate) fn compaction_row() -> CompactionRow {
        CompactionRow {
            header: header(CoreTable::Compaction, "c-1"),
            step: step(),
            trigger: Some(CompactionTrigger::Auto),
            llm_call_id: Some(id("req-9")),
            tokens_before: Some(180_000),
            tokens_after: None,
            tokens_after_estimated: Some(3_100),
        }
    }

    #[test]
    fn compaction_round_trip() {
        assert_round_trip(CoreTable::Compaction, &compaction_row());
    }
}
