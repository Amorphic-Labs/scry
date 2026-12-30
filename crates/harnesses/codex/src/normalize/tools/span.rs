//! Codex spans to the code-mode cell each tool call started, ran in or waited on: the model-level
//! `exec` call's `code_mode.handler.execute` span, the model-level `wait` call's
//! `code_mode.handler.wait` span, and each inner command's
//! `codex.code_mode.nested_tool_dispatched` span event (Codex 0.165.0).

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_pipeline::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawSignal, RowContext, RuleName, SkipRule,
    SkippedRecord,
};
use scry_schema::{
    CodexCellId, CodexCellRole, CodexToolCallCellRow, CoreRow, NormalizerId, StepStatus,
};
use serde::Deserialize;
use serde::de::IntoDeserializer;

use super::{session, tool_call, turn};
use crate::capture;
use crate::normalize::Identity;
use crate::normalize::inventory::{self, EXECUTE, NESTED, WAIT};

const CELL_ID: &str = "cell.id";
const OUTCOME: &str = "outcome";

/// Maps each `code_mode.handler.execute` and `code_mode.handler.wait` span to its `exec` or
/// `wait` call's `core_codex_tool_call_cell` row, with the call's outcome, and each
/// `codex.code_mode.nested_tool_dispatched` event, on any span, to its inner command's; a linker
/// joins an inner command to its `exec` call by session, turn and cell. A span or event missing
/// one of its ids or its outcome is malformed, except a handler span that names no live cell.
pub(super) struct CellNormalizer(Identity);

impl CellNormalizer {
    pub(super) fn new() -> Self {
        Self(Identity::new(
            inventory::TOOLS_CELL,
            [Arc::clone(&inventory::OTEL_SPAN_KINDS)],
        ))
    }
}

impl Normalizer for CellNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        5
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Span(span) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let role = match span.name.as_str() {
            EXECUTE => Some(CodexCellRole::Exec),
            WAIT => Some(CodexCellRole::Wait),
            _ => None,
        };
        // Codex records a handler span's `cell.id` only once its cell is live, so a span without
        // one writes nothing; Codex writes every other id on every span and event.
        let handler = match role {
            Some(role) if span.attributes.contains_key(CELL_ID) => {
                let Some(outcome) = span.attributes.get(OUTCOME) else {
                    return MapOutcome::Malformed;
                };
                let Ok(outcome) = outcome.parse::<CodeModeOutcome>() else {
                    return MapOutcome::Unmapped;
                };
                Some(
                    cell(&record, &span.attributes, span.start, role).map(|cell| {
                        CodexToolCallCellRow {
                            status: Some(outcome.step_status()),
                            ..cell
                        }
                    }),
                )
            }
            _ => None,
        };
        let nested = span
            .events
            .iter()
            .filter(|event| event.name == NESTED)
            .map(|event| {
                cell(
                    &record,
                    &event.attributes,
                    event.timestamp,
                    CodexCellRole::Nested,
                )
            });
        let Some(rows) = handler
            .into_iter()
            .chain(nested)
            .map(|cell| Some(CoreRow::CodexToolCallCell(Box::new(cell?))))
            .collect()
        else {
            return MapOutcome::Malformed;
        };
        MappedRows::new(rows).map_or(MapOutcome::Skipped(NO_LIVE_CELL), MapOutcome::Mapped)
    }
}

/// A handler span that names no live cell: an `exec` call's whose source or namespaces didn't
/// parse or whose cell never started, or a `wait` call's whose cell had already ended or whose
/// arguments didn't parse. Such a span still states its call's `outcome`, which no row and no
/// extra field keeps (`outcome` is a column field of the kind), so the call reads `unknown`.
const NO_LIVE_CELL: SkipRule = SkipRule {
    name: RuleName::new("no_live_cell"),
    source: "core/src/tools/code_mode/execute_handler.rs:48-49, 84, 102-104, 201-212; \
             wait_handler.rs:82-93, 152-158",
    record: SkippedRecord::NothingToWrite,
};

/// A code-mode handler span's last `outcome`: Codex declares `interrupted` when the span opens,
/// which a call whose future is dropped keeps, and records `completed` or `failed` when the call
/// returns (core/src/tools/code_mode/telemetry.rs:50-58). A span with any other word counts as
/// unmapped and writes no cell row, so an `exec` call's inner commands lose their link to it
/// until this enum learns the word and the span input is replayed.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CodeModeOutcome {
    Completed,
    Failed,
    Interrupted,
}

impl CodeModeOutcome {
    /// The step status it records.
    const fn step_status(self) -> StepStatus {
        match self {
            Self::Completed => StepStatus::Ok,
            Self::Failed => StepStatus::Error,
            Self::Interrupted => StepStatus::Cancelled,
        }
    }
}

impl FromStr for CodeModeOutcome {
    type Err = serde::de::value::Error;

    /// Fails on a value Codex 0.169.0 never writes.
    fn from_str(outcome: &str) -> Result<Self, Self::Err> {
        Self::deserialize(outcome.into_deserializer())
    }
}

/// The cell row a span or event's ids name, with no status, or `None` when an id is missing or
/// doesn't parse.
fn cell(
    record: &RowContext<'_>,
    attributes: &BTreeMap<String, String>,
    ts: DateTime<Utc>,
    role: CodexCellRole,
) -> Option<CodexToolCallCellRow> {
    let ids = capture::otel_ids(attributes);
    let (thread, turn_id, call_id) = (ids.session?, ids.turn?, ids.tool_call?);
    let cell_id = attributes.get(CELL_ID)?.parse::<CodexCellId>().ok()?;
    Some(CodexToolCallCellRow {
        header: record.header(tool_call(&call_id), ts, BTreeMap::new()),
        session_id: session(&thread),
        turn_id: turn(&turn_id),
        cell_id,
        role,
        status: None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use scry_pipeline::{RawRecord, RawSpan, RawSpanEvent};

    use super::*;
    use crate::OTEL;
    use scry_pipeline::RecordOutcome;

    use crate::normalize::inventory::PHASE_TIMING;
    use crate::normalize::inventory::tests::outcome;
    use crate::normalize::tools::tests::{at, record, rows};
    use crate::test_rows::{THREAD, native, pairs};

    /// A span named `name` with `attributes`, holding `events`, each a name and its attributes.
    pub(crate) fn span(
        name: &str,
        attributes: &[(&str, &str)],
        events: &[(&str, &[(&str, &str)])],
    ) -> RawRecord {
        let signal = RawSignal::Span(Box::new(RawSpan {
            start: at(1),
            duration_ns: 1_000_000_000,
            trace_id: "0af7651916cd43dd8448eb211c80319c"
                .parse()
                .expect("a valid trace id"),
            span_id: "b7ad6b7169203331".parse().expect("a valid span id"),
            parent_span_id: None,
            name: name.to_owned(),
            status_code: "Ok".to_owned(),
            attributes: pairs(attributes),
            events: events
                .iter()
                .map(|(name, attributes)| RawSpanEvent {
                    timestamp: at(2),
                    name: (*name).to_owned(),
                    attributes: pairs(attributes),
                })
                .collect(),
        }));
        record(OTEL, &[], signal)
    }

    /// A `name` handler span of call `call` in `turn`, naming cell `cell` and ending with
    /// `span_outcome`.
    fn code_mode_handler(
        name: &str,
        call: &str,
        turn: &str,
        cell: &str,
        span_outcome: &str,
    ) -> RawRecord {
        span(
            name,
            &[
                ("conversation.id", THREAD),
                ("turn_id", turn),
                ("call_id", call),
                ("cell.id", cell),
                ("outcome", span_outcome),
            ],
            &[],
        )
    }

    /// An `exec` call's span in `turn`, starting cell `cell`, that completed.
    pub(crate) fn execute(call: &str, turn: &str, cell: &str) -> RawRecord {
        code_mode_handler(EXECUTE, call, turn, cell, "completed")
    }

    /// A `wait` call's span in `turn`, waiting on cell `cell`, that completed.
    pub(crate) fn wait(call: &str, turn: &str, cell: &str) -> RawRecord {
        code_mode_handler(WAIT, call, turn, cell, "completed")
    }

    /// A span holding the dispatch of inner command `call` in `turn`'s cell `cell`.
    pub(crate) fn dispatch(call: &str, turn: &str, cell: &str) -> RawRecord {
        span(
            "code_mode.grpc.callback",
            &[],
            &[(
                NESTED,
                &[
                    ("conversation.id", THREAD),
                    ("turn_id", turn),
                    ("call_id", call),
                    ("cell.id", cell),
                ],
            )],
        )
    }

    #[test]
    fn an_exec_span_and_a_dispatch_each_name_their_calls_cell() {
        let [CoreRow::CodexToolCallCell(exec)] =
            &rows(&CellNormalizer::new(), &execute("call_1", "turn-1", "1"))[..]
        else {
            panic!("one cell row");
        };
        assert_eq!(exec.header.event_id, tool_call(&native("call_1")));
        assert_eq!(exec.session_id, session(&native(THREAD)));
        assert_eq!(exec.turn_id, turn(&native("turn-1")));
        assert_eq!(
            (exec.cell_id.as_str(), exec.role, exec.status),
            ("1", CodexCellRole::Exec, Some(StepStatus::Ok))
        );

        let [CoreRow::CodexToolCallCell(nested)] =
            &rows(&CellNormalizer::new(), &dispatch("exec-1", "turn-1", "1"))[..]
        else {
            panic!("one cell row");
        };
        assert_eq!(nested.header.event_id, tool_call(&native("exec-1")));
        assert_eq!(
            (
                nested.cell_id.as_str(),
                nested.role,
                nested.header.ts,
                nested.status
            ),
            ("1", CodexCellRole::Nested, at(2), None)
        );
    }

    #[test]
    fn a_handler_span_takes_its_calls_status_from_its_outcome() {
        for (name, role) in [(EXECUTE, CodexCellRole::Exec), (WAIT, CodexCellRole::Wait)] {
            for (span_outcome, status) in [
                ("completed", StepStatus::Ok),
                ("failed", StepStatus::Error),
                ("interrupted", StepStatus::Cancelled),
            ] {
                let raw = code_mode_handler(name, "call_1", "turn-1", "2", span_outcome);
                let [CoreRow::CodexToolCallCell(cell)] = &rows(&CellNormalizer::new(), &raw)[..]
                else {
                    panic!("one cell row");
                };
                assert_eq!(cell.header.event_id, tool_call(&native("call_1")));
                assert_eq!(
                    (cell.cell_id.as_str(), cell.role, cell.status),
                    ("2", role, Some(status)),
                    "{name} {span_outcome}"
                );
            }
        }
    }

    #[test]
    fn a_handler_span_with_no_live_cell_is_skipped() {
        for name in [EXECUTE, WAIT] {
            let no_cell = span(
                name,
                &[
                    ("conversation.id", THREAD),
                    ("turn_id", "turn-1"),
                    ("call_id", "call_1"),
                    ("outcome", "failed"),
                ],
                &[],
            );
            assert_eq!(outcome(&no_cell), RecordOutcome::Skipped(NO_LIVE_CELL));
        }
    }

    #[test]
    fn a_span_missing_an_id_or_its_outcome_is_malformed() {
        let malformed = [
            span(
                EXECUTE,
                &[
                    ("turn_id", "turn-1"),
                    ("call_id", "call_1"),
                    ("cell.id", "1"),
                    ("outcome", "completed"),
                ],
                &[],
            ),
            span(
                WAIT,
                &[
                    ("conversation.id", THREAD),
                    ("turn_id", "turn-1"),
                    ("call_id", "call_1"),
                    ("cell.id", "1"),
                ],
                &[],
            ),
            span(
                "code_mode.grpc.callback",
                &[],
                &[(NESTED, &[("cell.id", "1")])],
            ),
        ];
        for raw in &malformed {
            assert_eq!(outcome(raw), RecordOutcome::Malformed, "{raw:?}");
        }
    }

    #[test]
    fn a_handler_span_with_an_outcome_codex_never_writes_is_unmapped() {
        assert_eq!(
            outcome(&code_mode_handler(
                WAIT,
                "call_1",
                "turn-1",
                "1",
                "timed_out"
            )),
            RecordOutcome::Unmapped,
            "an outcome Codex 0.169.0 never writes"
        );
    }

    #[test]
    fn an_unlisted_span_is_a_phase_span() {
        assert_eq!(
            outcome(&span("run_turn", &[], &[])),
            RecordOutcome::Skipped(PHASE_TIMING)
        );
    }
}
