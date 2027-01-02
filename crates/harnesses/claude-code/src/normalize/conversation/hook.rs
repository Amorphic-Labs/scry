//! Hook payloads to turn ends (`Stop`, `StopFailure`), which the transcript reports too, and
//! session ends (`SessionEnd`, `SubagentStop`), which hooks own, and the quota Claude Code hands
//! its status line command.

use std::collections::BTreeMap;
use std::sync::Arc;

use scry_pipeline::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawSignal, RowContext, RuleName, SkipRule,
    SkippedRecord, envelope,
};
use scry_schema::{
    CoreRow, CoreTable, EventId, NativeId, NormalizerId, SessionEndRow, StepStatus, TurnEndRow,
};
use serde::Deserialize;

use super::{owner, session_id, turn_id};
use crate::capture::lenient;
use crate::normalize::Identity;
use crate::normalize::inventory::{CONVERSATION_HOOK, HOOK_KINDS};
use crate::status_line::{self, STATUS_LINE};

/// Maps the hooks that end a turn or a session, the hook kinds this module reads.
pub(crate) struct HookNormalizer(Identity);

impl HookNormalizer {
    pub(crate) fn new() -> Self {
        Self(Identity::new(CONVERSATION_HOOK, [Arc::clone(&HOOK_KINDS)]))
    }
}

/// A `Stop` or `StopFailure` run outside a prompt's loop, which has no turn to end.
const NO_PROMPT: SkipRule = SkipRule {
    name: RuleName::new("no_prompt"),
    source: "code.claude.com/docs/en/hooks: `prompt_id` names the prompt whose loop stopped",
    record: SkippedRecord::NothingToWrite,
};

/// A payload's fields this module reads. 2.1.312's hook input schema types `agent_id` and
/// `prompt_id` as any text, so one that is no id, such as an empty one, is ignored.
#[derive(Deserialize)]
struct Payload {
    hook_event_name: HookName,
    session_id: NativeId,
    #[serde(default, deserialize_with = "lenient")]
    agent_id: Option<NativeId>,
    #[serde(default, deserialize_with = "lenient")]
    prompt_id: Option<NativeId>,
    #[serde(default)]
    reason: Option<String>,
}

/// The hook events this normalizer maps: [`HookName`]'s variants but `Other`.
pub(crate) const READ_HOOKS: [&str; 5] = [
    "Stop",
    "StopFailure",
    "SessionEnd",
    "SubagentStop",
    STATUS_LINE,
];

#[derive(Clone, Copy, Debug, Deserialize)]
enum HookName {
    Stop,
    StopFailure,
    SessionEnd,
    SubagentStop,
    StatusLine,
    #[serde(other)]
    Other,
}

impl Normalizer for HookNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        4
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let Ok(payload) = serde_json::from_str::<Payload>(&log.body) else {
            return MapOutcome::Malformed;
        };
        // Inside a subagent, `agent_id` names its session.
        let native_session = payload.agent_id.as_ref().unwrap_or(&payload.session_id);
        let session = session_id(native_session);
        // A hook carries no time of its own; the record's is when the agent received it.
        let at = log.timestamp;
        // Each `Stop` run reports the turn's end again, and the transcript reports it too, so the
        // row is the run's own, keyed on the id scry's capture hook minted for it: runs received
        // in one batch share a time, and a resent run keeps its row. The latest end is the turn's.
        // A session's end is keyed the same way: `SessionEnd` runs as each process ends, and
        // `--resume` continues the session under its `session_id`, as a continued subagent keeps
        // its `agentId` (`toolUseResult.resumedAgentId`), so the latest end is the session's.
        let hook_id = log
            .attributes
            .get(envelope::HOOK_ID)
            .and_then(|id| id.parse::<NativeId>().ok());
        let turn_end = |prompt: &NativeId, run: &NativeId, status| {
            let turn = turn_id(prompt);
            let event_id = EventId::derive_in(CoreTable::TurnEnd, owner(), &[prompt, run]);
            CoreRow::TurnEnd(Box::new(TurnEndRow {
                header: record.header(event_id, at, BTreeMap::new()),
                session_id: session,
                turn_id: Some(turn),
                end_time: at,
                status,
                claude_code_fast_mode_state: None,
                codex_ttft_ms: None,
            }))
        };
        // `other` is the catch-all of 2.1.312's `SessionEnd` reasons (`clear`, `resume`, `logout`,
        // `prompt_input_exit`, `other`), so it names no reason.
        let reason = payload
            .reason
            .as_deref()
            .filter(|&reason| reason != "other");
        let session_end = |ended: &NativeId, run: &NativeId| {
            let event_id = EventId::derive_in(CoreTable::SessionEnd, owner(), &[ended, run]);
            CoreRow::SessionEnd(Box::new(SessionEndRow {
                header: record.header(event_id, at, BTreeMap::new()),
                session_id: session_id(ended),
                end_time: at,
                status: StepStatus::Ok,
                reason: reason.map(Into::into),
            }))
        };
        let rows = match (payload.hook_event_name, &payload.prompt_id, &hook_id) {
            (HookName::Stop, Some(prompt), Some(run)) => {
                MappedRows::from(turn_end(prompt, run, StepStatus::Ok))
            }
            (HookName::StopFailure, Some(prompt), Some(run)) => {
                MappedRows::from(turn_end(prompt, run, StepStatus::Error))
            }
            (HookName::SessionEnd, _, Some(run)) => {
                MappedRows::from(session_end(native_session, run))
            }
            (HookName::SubagentStop, _, Some(run)) => match &payload.agent_id {
                Some(agent) => MappedRows::from(session_end(agent, run)),
                // `SubagentStop` always names its agent.
                None => return MapOutcome::Malformed,
            },
            (HookName::StatusLine, _, Some(run)) => {
                let Ok(line) = serde_json::from_str::<status_line::Record<'_>>(&log.body) else {
                    return MapOutcome::Malformed;
                };
                let rows = super::quota::status_line_samples(record, &line, run, at);
                return MappedRows::new(rows).map_or(
                    MapOutcome::Skipped(super::quota::NO_QUOTA_WINDOW),
                    MapOutcome::Mapped,
                );
            }
            // scry's capture hook names every run.
            (HookName::Stop | HookName::StopFailure, Some(_), None)
            | (HookName::SessionEnd | HookName::SubagentStop | HookName::StatusLine, _, None) => {
                return MapOutcome::Malformed;
            }
            (HookName::Stop | HookName::StopFailure, None, _) => {
                return MapOutcome::Skipped(NO_PROMPT);
            }
            (HookName::Other, _, _) => return MapOutcome::Unmapped,
        };
        MapOutcome::Mapped(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_read_hook_is_a_hook_this_normalizer_maps() {
        for hook in READ_HOOKS {
            let name: HookName =
                serde_json::from_value(serde_json::Value::from(hook)).expect("a hook name");
            assert!(!matches!(name, HookName::Other), "{hook}");
        }
    }
}
