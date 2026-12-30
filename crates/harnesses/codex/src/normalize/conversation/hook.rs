//! Hook payloads to failed and cancelled model-request tries, with their messages' templates, to
//! session ends, and to the session's folder as its start states it.

use std::collections::BTreeMap;
use std::sync::Arc;

use scry_pipeline::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawSignal, RowContext, RuleName, SkipRule,
    SkippedRecord, envelope, message_template,
};
use scry_schema::{
    CoreRow, CoreTable, ErrorRow, EventId, FallibleRow, HostPath, NativeId, NormalizerId,
    SessionEndRow, SessionHookRow, StepStatus,
};
use serde::Deserialize;

use super::{KIND, owner, session_id, turn_id};
use crate::capture::ids;
use crate::normalize::{Identity, inventory};

/// Maps `PostModelRequest` hooks of tries that failed or were cancelled, and `SessionEnd` hooks;
/// a payload that doesn't parse is malformed, and one that names no thread unmapped. A try is an
/// attempt a retry may recover, so its row gets no fingerprint: the rollout's turn end reports
/// the turn's failure. From 0.172.0 a compaction's requests fire the hooks too, so their tries
/// are mapped alike and named by their `kind` (0.172.0: `core/src/compact.rs:276-278`). Codex runs
/// `SessionEnd` at each shutdown of a thread
/// (`core/src/session/handlers.rs:338`), so a resumed thread ends again: each run writes its own
/// end, and the latest is the session's. It also maps every [`FACET_HOOK`], which the tools
/// normalizer counts, to the session's hook facet, the only folder a thread with no rollout has
/// (Codex sets a hook's `transcript_path` only from a local rollout,
/// `core/src/session/mod.rs:5527-5539`); a resumed thread's later start writes the same row.
pub(super) struct HookNormalizer(Identity);

impl HookNormalizer {
    pub(super) fn new() -> Self {
        Self(Identity::new(
            inventory::CONVERSATION_HOOK,
            [Arc::clone(&inventory::HOOK_KINDS)],
        ))
    }
}

/// The hook events this normalizer counts: [`Hook`]'s variants but [`Hook::SessionStart`].
pub(crate) const READ_HOOKS: [&str; 2] = ["PostModelRequest", "SessionEnd"];

/// The hook event the tools normalizer counts, by its `source`, that this normalizer also maps,
/// to the session's hook facet: [`Hook::SessionStart`].
pub(crate) const FACET_HOOK: &str = "SessionStart";

#[derive(Deserialize)]
#[serde(tag = "hook_event_name")]
enum Hook {
    PostModelRequest {
        turn_id: NativeId,
        status: TryStatus,
        error: Option<String>,
        /// `sampling`, `foreground_compaction` or `background_compaction`; this and the next
        /// two are absent before 0.172.0 (0.172.0: `hooks/src/events/model_request.rs:110-131`).
        kind: Option<String>,
        /// Codex's id for one model request, kept across its retries and model fallback.
        request_id: Option<String>,
        /// The try's one-based number within its request.
        attempt_number: Option<u32>,
        /// Usage reported for a try cut short (`response.incomplete`), whose call also has a
        /// rollout record.
        token_usage: Option<serde::de::IgnoredAny>,
    },
    /// Its `reason` is always `other` (`hooks/src/events/session_end.rs:24`), so it is not read.
    SessionEnd,
    /// Its `source` is the tools normalizer's, which counts the record and writes a resumed
    /// session's event.
    SessionStart {
        /// A required `String` (`hooks/src/schema.rs:500-503`).
        cwd: HostPath,
    },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TryStatus {
    Completed,
    Failed,
    Cancelled,
}

impl TryStatus {
    /// The status as Codex writes it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl Normalizer for HookNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        6
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let raw = record.raw();
        let RawSignal::Log(log) = &raw.signal else {
            return MapOutcome::Malformed;
        };
        let Ok(hook) = serde_json::from_str::<Hook>(&log.body) else {
            return MapOutcome::Malformed;
        };
        // The thread its `agent_id` names, else its rollout's name or `session_id` (`capture::ids`).
        let thread = ids(raw).session;
        // A try's error and a session's end are keyed on the id scry's hook command minted once
        // for the run, so a resent hook keeps its row.
        let hook_id = log
            .attributes
            .get(envelope::HOOK_ID)
            .and_then(|id| id.parse::<NativeId>().ok());
        let rows = match hook {
            Hook::PostModelRequest {
                turn_id: turn,
                status,
                error,
                kind,
                request_id,
                attempt_number,
                token_usage,
            } => {
                if matches!(status, TryStatus::Completed) {
                    return MapOutcome::Skipped(COMPLETED_TRY);
                }
                // scry's hook command names every run it forwards.
                let Some(hook_id) = hook_id else {
                    return MapOutcome::Malformed;
                };
                let Some(thread) = thread else {
                    return MapOutcome::Unmapped;
                };
                let id = EventId::derive_in(CoreTable::Error, owner(), &[&turn, &hook_id]);
                let attributes = [
                    ("codex.status", Some(status.as_str().to_owned())),
                    ("codex.kind", kind),
                    ("codex.request_id", request_id),
                    (
                        "codex.attempt_number",
                        attempt_number.map(|n| n.to_string()),
                    ),
                ]
                .into_iter()
                .filter_map(|(key, value)| Some((key.to_owned(), value?)))
                .collect();
                let try_error = ErrorRow {
                    header: record.header(id, log.timestamp, attributes),
                    session_id: session_id(&thread),
                    turn_id: Some(turn_id(&turn)),
                    llm_call_id: None,
                    class: None,
                    http_status: None,
                    api_error_code: None,
                    error_fingerprint: None,
                    provider: None,
                    is_retryable: None,
                    requested_speed: None,
                    // A try that failed without usage was still billed for what the server
                    // read. Under Guardian denial reconsideration a 0.169.0 try can hold several
                    // responses, whose usage Codex summed
                    // (0.169.0: core/src/session/turn.rs:3543-3547); from 0.172.0 each response
                    // stream has its own hooks (0.172.0: core/src/hook_runtime/sampling.rs:1-3).
                    is_cost_unknown: token_usage.is_none(),
                    claude_code_agent_id: None,
                    source_offset: None,
                };
                // The error text is content, so only its template is kept, in a content table.
                FallibleRow::InterimError(try_error)
                    .rows(&KIND, || error.as_deref().and_then(message_template))
            }
            Hook::SessionEnd => {
                let Some(hook_id) = hook_id else {
                    return MapOutcome::Malformed;
                };
                let Some(thread) = thread else {
                    return MapOutcome::Unmapped;
                };
                let id = EventId::derive_in(CoreTable::SessionEnd, owner(), &[&thread, &hook_id]);
                let end = CoreRow::SessionEnd(Box::new(SessionEndRow {
                    header: record.header(id, log.timestamp, BTreeMap::new()),
                    session_id: session_id(&thread),
                    end_time: log.timestamp,
                    status: StepStatus::Ok,
                    reason: None,
                }));
                return MapOutcome::Mapped(MappedRows::from(end));
            }
            Hook::SessionStart { cwd } => {
                let Some(thread) = thread else {
                    return MapOutcome::Unmapped;
                };
                let facet = CoreRow::SessionHook(Box::new(SessionHookRow {
                    header: record.header(
                        session_id(&thread).into(),
                        log.timestamp,
                        BTreeMap::new(),
                    ),
                    cwd,
                }));
                return MapOutcome::Mapped(MappedRows::from(facet));
            }
        };
        MapOutcome::Mapped(MappedRows::new(rows).expect("every hook writes its row"))
    }
}

/// A completed try's hook, whose call the rollout's `token_usage_record` writes.
const COMPLETED_TRY: SkipRule = SkipRule {
    name: RuleName::new("completed_try"),
    source: "hooks/src/events/model_request.rs:20-80",
    record: SkippedRecord::Copy,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_read_hook_is_a_hook_this_normalizer_maps() {
        for hook in READ_HOOKS.into_iter().chain([FACET_HOOK]) {
            let payload = serde_json::json!({
                "hook_event_name": hook,
                "turn_id": "turn-1",
                "status": "completed",
                "cwd": "/work",
            });
            assert!(serde_json::from_value::<Hook>(payload).is_ok(), "{hook}");
        }
    }
}
