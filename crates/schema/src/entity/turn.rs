//! `core_turn`, its end fact `core_turn_end` and Codex's cost facet `core_codex_turn_cost`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{RowHeader, Speed, StepHeader, StepStatus};
use crate::class::Column;
use crate::{NativeId, SessionId, TurnId};

string_enum! {
    /// Claude Code's fast-mode state, from an SDK `system/init` or `result`.
    pub enum FastModeState {
        /// Fast mode is on.
        On => "on",
        /// Fast mode is off.
        Off => "off",
        /// Fast mode is cooling down after a rate limit.
        Cooldown => "cooldown",
    }
}

string_enum! {
    /// Who started a turn: a person's prompt, or the harness, as when Claude Code resumes the
    /// agent loop on a background task's result.
    pub enum TurnStarter {
        /// A person's prompt.
        Person => "person",
        /// Anything but a person's prompt in this session: the harness itself, a schedule, a
        /// background task's result, or another session's or agent's message.
        Harness => "harness",
    }
}

/// A `core_turn` row: one agent loop, from the record that started it to its final response,
/// whether a person's prompt or the harness started it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The step header; `turn_id` is null, since the row is the turn.
    #[serde(flatten)]
    pub step: StepHeader,
    /// The harness's own turn id (Claude Code `promptId`, Codex `turn_id`).
    pub native_id: NativeId,
    /// Who started the turn, where the harness says.
    pub started_by: Option<TurnStarter>,
    /// The model's context window in tokens at the turn's start, as Codex states it
    /// (`task_started.model_context_window`).
    pub codex_model_context_window: Option<u64>,
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("native_id"),
    Column::meta("started_by"),
    Column::meta("codex_model_context_window"),
];

/// A `core_turn_end` row: one report of a turn's end.
///
/// A harness can report a turn's end more than once, as Claude Code's transcript and hooks each
/// do, so the turn's end is its latest report. Its `event_id` is the report's own, the turn's
/// where the harness reports a turn's end once; `turn_id` names the turn when the record does,
/// else the linking stage links it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnEndRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The turn, when the end record names it.
    pub turn_id: Option<TurnId>,
    /// When the turn ended.
    pub end_time: DateTime<Utc>,
    /// How it ended.
    pub status: StepStatus,
    /// Claude Code's fast-mode state at the turn's end, where an SDK stream is captured.
    pub claude_code_fast_mode_state: Option<FastModeState>,
    /// Milliseconds from the turn's start to the model's first token, as Codex reports it
    /// (`task_complete.time_to_first_token_ms`).
    pub codex_ttft_ms: Option<u64>,
}

pub(super) const END_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("end_time"),
    Column::meta("status"),
    Column::meta("claude_code_fast_mode_state"),
    Column::meta("codex_ttft_ms"),
];

/// A `core_codex_turn_cost` row: `codex.turn_cost` as received, under the turn's `event_id`.
/// Never summed with `cost_estimated`, which is computed at query time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexTurnCostRow {
    /// The row header; `event_id` is the turn's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The turn.
    pub turn_id: TurnId,
    /// The reported cost in nano-dollars (Codex reports micro-dollars).
    pub cost_reported_nano_usd: u64,
    /// The speed Codex priced the turn at, when it says.
    pub speed: Option<Speed>,
}

pub(super) const CODEX_COST_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("cost_reported_nano_usd"),
    Column::meta("speed"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, id, step, time};

    pub(crate) fn turn_row() -> TurnRow {
        TurnRow {
            header: header(CoreTable::Turn, "t-1"),
            step: StepHeader {
                turn_id: None,
                ..step()
            },
            native_id: "t-1".parse().expect("valid id"),
            started_by: Some(TurnStarter::Harness),
            codex_model_context_window: Some(258_400),
        }
    }

    #[test]
    fn turn_round_trip() {
        assert_round_trip(CoreTable::Turn, &turn_row());
    }

    pub(crate) fn turn_end_row() -> TurnEndRow {
        TurnEndRow {
            header: header(CoreTable::Turn, "t-1"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            end_time: time(8),
            status: StepStatus::Error,
            claude_code_fast_mode_state: Some(FastModeState::Cooldown),
            codex_ttft_ms: Some(840),
        }
    }

    #[test]
    fn turn_end_round_trip() {
        assert_round_trip(CoreTable::TurnEnd, &turn_end_row());
    }

    pub(crate) fn codex_turn_cost_row() -> CodexTurnCostRow {
        CodexTurnCostRow {
            header: header(CoreTable::Turn, "t-1"),
            session_id: id("s-1"),
            turn_id: id("t-1"),
            cost_reported_nano_usd: 41_000_000,
            speed: Some(Speed::Fast),
        }
    }

    #[test]
    fn codex_turn_cost_round_trip() {
        assert_round_trip(CoreTable::CodexTurnCost, &codex_turn_cost_row());
    }
}
