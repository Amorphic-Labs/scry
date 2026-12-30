//! OTel `codex.tool_decision` events to the end of the permission wait they decided, and to the
//! tool call of an inner command the decision declined, which no rollout line records; and
//! `codex.tool_result` events to their tool call's OTel facet.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_pipeline::{
    MapOutcome, MappedRows, NativeIds, Normalizer, RawInput, RawLog, RawSignal, RowContext,
};
use scry_schema::{
    CoreRow, DecisionSource, NativeId, NormalizerId, PermissionDecision, StepStatus,
    ToolCallDecisionRow, ToolCallOtelRow, ToolCallRow, ToolName, WaitEndRow,
};

use super::category::category;
use super::{
    CALL_ID, ToolOrigin, decision_of, is_inner_command, session, step, tool_call, wait_end_of,
};
use crate::capture;
use crate::normalize::{Identity, inventory};

/// A decision's verdict, from the `decision` Codex writes (`ReviewDecision::to_opaque_string`).
#[derive(Clone, Copy)]
enum Verdict {
    /// `approved`, `approved_for_session`, or an approval that also amends a policy.
    Approved,
    /// `denied`, or a denial that also amends the network policy.
    Denied,
    TimedOut,
    Abort,
    /// A decision Codex 0.169.0 doesn't write.
    Other,
}

impl Verdict {
    /// The status of a call the decision stopped before it ran: denied by the decider, or
    /// cancelled when the approval was aborted or timed out; `None` when it didn't stop it.
    const fn declined_status(self) -> Option<StepStatus> {
        match self {
            Self::Denied => Some(StepStatus::Denied),
            Self::TimedOut | Self::Abort => Some(StepStatus::Cancelled),
            Self::Approved | Self::Other => None,
        }
    }

    /// The status of the wait the decision ended.
    const fn wait_status(self) -> StepStatus {
        match self {
            Self::Abort => StepStatus::Cancelled,
            Self::TimedOut => StepStatus::Error,
            Self::Approved | Self::Denied | Self::Other => StepStatus::Ok,
        }
    }
}

impl From<&PermissionDecision> for Verdict {
    fn from(decision: &PermissionDecision) -> Self {
        match decision.as_str() {
            "abort" => Self::Abort,
            "timed_out" => Self::TimedOut,
            text if text.starts_with("denied") => Self::Denied,
            text if text.starts_with("approved") => Self::Approved,
            _ => Self::Other,
        }
    }
}

/// Who decided, from the `source` Codex writes (`ToolDecisionSource`).
#[derive(Clone, Copy)]
enum Decider {
    User,
    AutomatedReviewer,
    /// The configured policy, which also approves every call that needed no approval.
    Config,
    /// A source Codex 0.169.0 doesn't write.
    Other,
}

impl From<&DecisionSource> for Decider {
    fn from(source: &DecisionSource) -> Self {
        match source.as_str() {
            "User" => Self::User,
            "AutomatedReviewer" => Self::AutomatedReviewer,
            "Config" => Self::Config,
            _ => Self::Other,
        }
    }
}

scry_pipeline::read_kinds! {
    /// A log event this normalizer reads, by `event.name` (`inventory::OTEL_LOG_KINDS`).
    pub(crate) enum ReadEvent {
        ToolDecision => "codex.tool_decision",
        ToolResult => "codex.tool_result",
    }
}

/// Maps a `codex.tool_decision` that ended a permission wait to a `core_wait_end`, which a
/// linker pairs with its `PermissionRequest` wait, a declined inner command to its
/// `core_tool_call` and its decision to `core_tool_call_decision`, and a configured approval to
/// its call's `core_tool_call_decision`; and a `codex.tool_result` to its tool call's
/// `core_tool_call_otel`.
pub(super) struct OtelNormalizer(Identity);

impl OtelNormalizer {
    pub(super) fn new() -> Self {
        Self(Identity::new(
            inventory::TOOLS_OTEL,
            [Arc::clone(&inventory::OTEL_LOG_KINDS)],
        ))
    }
}

impl Normalizer for OtelNormalizer {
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
        let raw = record.raw();
        let RawSignal::Log(log) = &raw.signal else {
            return MapOutcome::Malformed;
        };
        let ids = capture::ids(raw);
        match ReadEvent::parse(capture::event_name(log)) {
            Some(ReadEvent::ToolDecision) => decision_rows(record, log, ids),
            Some(ReadEvent::ToolResult) => tool_result_facet(record, log, ids),
            None => MapOutcome::Unmapped,
        }
    }
}

/// A tool call's OTel facet: how long it ran and whether the tool reports it ran. Codex always
/// writes the thread, the call and `success`; an event without them or with a duration that
/// isn't a count is malformed.
fn tool_result_facet(record: RowContext<'_>, log: &RawLog, ids: NativeIds) -> MapOutcome {
    let attribute = |key: &str| log.attributes.get(key).map(String::as_str);
    let (Some(thread), Some(call_id), Some(Ok(has_run)), Ok(duration_ms)) = (
        ids.session,
        ids.tool_call,
        attribute("success").map(str::parse::<bool>),
        attribute("duration_ms").map(str::parse::<u64>).transpose(),
    ) else {
        return MapOutcome::Malformed;
    };
    MapOutcome::Mapped(MappedRows::from(CoreRow::ToolCallOtel(Box::new(
        ToolCallOtelRow {
            header: record.header(tool_call(&call_id), log.timestamp, BTreeMap::new()),
            session_id: session(&thread),
            // Codex names no turn on a tool's result.
            turn_id: None,
            duration_ms,
            codex_has_run: Some(has_run),
            claude_code_error_type: None,
        },
    ))))
}

/// A permission decision's wait end, the tool call and decision of an inner command it
/// declined, and the decision of a call the configuration approved.
fn decision_rows(record: RowContext<'_>, log: &RawLog, ids: NativeIds) -> MapOutcome {
    let attribute = |key: &str| log.attributes.get(key).map(String::as_str);
    let (Some(thread), Some(call_id), Some(Ok(decision)), Some(Ok(name))) = (
        ids.session,
        ids.tool_call,
        attribute("decision").map(str::parse::<PermissionDecision>),
        attribute("tool_name").map(str::parse::<ToolName>),
    ) else {
        return MapOutcome::Malformed;
    };
    let Ok(source) = attribute("source")
        .map(str::parse::<DecisionSource>)
        .transpose()
    else {
        return MapOutcome::Malformed;
    };
    // One call can be decided twice, so the decision's own time, RFC 3339 text
    // (`otel/src/events/shared.rs:68-70`), tells the two apart and orders them for the readers.
    let Some(decided_text) = attribute("event.timestamp") else {
        return MapOutcome::Malformed;
    };
    let (Ok(decided), Ok(decided_at)) = (
        decided_text.parse::<NativeId>(),
        decided_text.parse::<DateTime<Utc>>(),
    ) else {
        return MapOutcome::Malformed;
    };
    let session_id = session(&thread);
    let verdict = Verdict::from(&decision);
    let tool_call_id = tool_call(&call_id);
    let decision_id = decision_of(&call_id, &decided);
    let decision_row = |permission_decision, decision_source| {
        CoreRow::ToolCallDecision(Box::new(ToolCallDecisionRow {
            header: record.header(decision_id, decided_at, BTreeMap::new()),
            session_id,
            turn_id: None,
            tool_call_id,
            permission_decision,
            decision_source,
        }))
    };

    // Codex logs a `Config` approval for each call its policy lets run unasked
    // (`core/src/tools/orchestrator.rs:190-197`), so a hook's approval of a call that needs no
    // person's (0.169.0: `core/src/tools/approvals.rs:609-615, 985`) can't be told apart from it
    // and ends no wait: a wait a user's own hook allowed stays open. Either way the
    // configuration approved the call, as Claude Code's `config` decisions do.
    let declined = verdict.declined_status();
    if declined.is_none()
        && let Some(source) = source
            .clone()
            .filter(|source| matches!(Decider::from(source), Decider::Config))
    {
        return MapOutcome::Mapped(MappedRows::from(decision_row(decision, source)));
    }

    // Every other decision on the approval path ends a wait: a person's, a reviewer's and a
    // network approval's.
    let attributes = BTreeMap::from([(CALL_ID.to_owned(), call_id.as_str().to_owned())]);
    let wait_end = CoreRow::WaitEnd(Box::new(WaitEndRow {
        header: record.header(wait_end_of(&call_id, &decided), log.timestamp, attributes),
        session_id,
        turn_id: None,
        end_time: log.timestamp,
        status: verdict.wait_status(),
        permission_decision: Some(decision.clone()),
        decision_source: source.clone(),
    }));
    // A decline with a source stops the command before it runs. A network approval names no
    // source and is decided while the command runs, so its rollout line has the row.
    let (Some(status), Some(source)) = (declined.filter(|_| is_inner_command(&call_id)), source)
    else {
        return MapOutcome::Mapped(MappedRows::from(wait_end));
    };
    let ToolOrigin {
        kind,
        server,
        namespace,
    } = ToolOrigin::new(attribute("tool_namespace"), name.as_str());
    let category = category(attribute("tool_namespace"), name.as_str(), kind);
    let call = CoreRow::ToolCall(Box::new(ToolCallRow {
        header: record.header(tool_call_id, log.timestamp, BTreeMap::new()),
        // The command never ran.
        step: step(session_id, None, log.timestamp, Some(log.timestamp), status),
        native_id: call_id,
        name,
        kind,
        category,
        server,
        codex_namespace: namespace,
        skill_name: None,
        requested_agent_type: None,
        // The event names no arguments.
        arguments_size_bytes: None,
        arguments_digest: None,
    }));
    let rows = vec![wait_end, call, decision_row(decision, source)];
    MapOutcome::Mapped(MappedRows::new(rows).expect("three rows"))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use scry_schema::{CoreTable, EventId, ToolCategory};

    use super::*;
    use crate::OTEL;
    use scry_pipeline::RecordOutcome;

    use crate::normalize::inventory::tests::outcome;
    use crate::normalize::tools::tests::{at, log, rows};
    use crate::test_rows::{THREAD, native};

    /// The event Codex logs for each permission decision on a tool call.
    const TOOL_DECISION: &str = "codex.tool_decision";

    const DECIDED: &str = "2026-10-01T00:00:09.000Z";

    /// A `codex.tool_decision` on `call_id`, naming its `source` and its `event.timestamp` when
    /// given.
    fn decision(
        call_id: &str,
        decision: &str,
        source: Option<&str>,
        decided: Option<&str>,
    ) -> scry_pipeline::RawRecord {
        let attributes: Vec<(&str, &str)> = [
            ("conversation.id", THREAD),
            ("call_id", call_id),
            ("tool_name", "exec_command"),
            ("decision", decision),
            ("event.name", TOOL_DECISION),
        ]
        .into_iter()
        .chain(source.map(|source| ("source", source)))
        .chain(decided.map(|decided| ("event.timestamp", decided)))
        .collect();
        // As Codex writes it: the name in an attribute, the record's own name empty.
        log(OTEL, at(9), "", "", &[], &attributes)
    }

    #[test]
    fn a_persons_denial_of_an_inner_command_ends_its_wait_and_owns_its_tool_call_and_decision() {
        let raw = decision("exec-1", "denied", Some("User"), Some(DECIDED));
        let [
            CoreRow::WaitEnd(end),
            CoreRow::ToolCall(call),
            CoreRow::ToolCallDecision(decided),
        ] = &rows(&OtelNormalizer::new(), &raw)[..]
        else {
            panic!("a wait end, a tool call and its decision");
        };
        assert_eq!(call.arguments_size_bytes, None);
        assert_eq!(
            end.header.event_id,
            wait_end_of(&native("exec-1"), &native(DECIDED))
        );
        assert_eq!(end.header.attributes[CALL_ID], "exec-1");
        assert_eq!(end.session_id, session(&native(THREAD)));
        assert_eq!((end.turn_id, end.status), (None, StepStatus::Ok));
        assert_eq!(
            end.permission_decision
                .as_ref()
                .map(PermissionDecision::as_str),
            Some("denied")
        );
        assert_eq!(
            end.decision_source.as_ref().map(DecisionSource::as_str),
            Some("User")
        );
        assert_eq!(call.header.event_id, tool_call(&native("exec-1")));
        assert_eq!(call.step.status, StepStatus::Denied);
        assert_eq!(call.category, Some(ToolCategory::Shell));
        assert_eq!(
            (decided.header.event_id, decided.tool_call_id),
            (
                decision_of(&native("exec-1"), &native(DECIDED)),
                call.header.event_id
            )
        );
        assert_eq!(
            (
                Some(&decided.permission_decision),
                Some(&decided.decision_source)
            ),
            (
                end.permission_decision.as_ref(),
                end.decision_source.as_ref()
            )
        );
        // An aborted or expired approval stops the command too, but nobody refused it.
        for verdict in ["abort", "timed_out"] {
            let raw = decision("exec-1", verdict, Some("User"), Some(DECIDED));
            let [_, CoreRow::ToolCall(call), _] = &rows(&OtelNormalizer::new(), &raw)[..] else {
                panic!("a wait end, a tool call and its decision");
            };
            assert_eq!(call.step.status, StepStatus::Cancelled, "{verdict}");
        }
    }

    #[test]
    fn every_decision_a_wait_asked_for_ends_it_and_a_declined_inner_command_is_a_tool_call() {
        // Each decision, and the tables of the rows it maps to.
        let cases = [
            (
                "exec-1",
                "approved",
                Some("User"),
                &[CoreTable::WaitEnd][..],
            ),
            (
                "exec-1",
                "approved",
                Some("AutomatedReviewer"),
                &[CoreTable::WaitEnd],
            ),
            ("exec-1", "approved", None, &[CoreTable::WaitEnd]),
            ("call_1", "abort", Some("User"), &[CoreTable::WaitEnd]),
            (
                "exec-1",
                "denied",
                Some("Config"),
                &[
                    CoreTable::WaitEnd,
                    CoreTable::ToolCall,
                    CoreTable::ToolCallDecision,
                ],
            ),
            (
                "exec-1",
                "denied",
                Some("AutomatedReviewer"),
                &[
                    CoreTable::WaitEnd,
                    CoreTable::ToolCall,
                    CoreTable::ToolCallDecision,
                ],
            ),
        ];
        for (call_id, verdict, source, tables) in cases {
            let raw = decision(call_id, verdict, source, Some(DECIDED));
            let mapped: Vec<CoreTable> = rows(&OtelNormalizer::new(), &raw)
                .iter()
                .map(CoreRow::table)
                .collect();
            assert_eq!(mapped, tables, "{call_id} {verdict} by {source:?}");
        }
        let [CoreRow::WaitEnd(end)] = &rows(
            &OtelNormalizer::new(),
            &decision("exec-1", "approved", None, Some(DECIDED)),
        )[..] else {
            panic!("a wait end");
        };
        assert_eq!(
            end.decision_source, None,
            "a network approval names no source"
        );
        for (verdict, status) in [
            ("abort", StepStatus::Cancelled),
            ("timed_out", StepStatus::Error),
        ] {
            let [CoreRow::WaitEnd(end)] = &rows(
                &OtelNormalizer::new(),
                &decision("call_1", verdict, Some("User"), Some(DECIDED)),
            )[..] else {
                panic!("a wait end");
            };
            assert_eq!(end.status, status, "{verdict}");
        }
    }

    #[test]
    fn a_decision_named_only_on_its_record_maps() {
        let raw = log(
            OTEL,
            at(9),
            TOOL_DECISION,
            "",
            &[],
            &[
                ("conversation.id", THREAD),
                ("call_id", "exec-1"),
                ("tool_name", "exec_command"),
                ("decision", "approved"),
                ("source", "User"),
                ("event.timestamp", DECIDED),
            ],
        );
        assert!(matches!(
            &rows(&OtelNormalizer::new(), &raw)[..],
            [CoreRow::WaitEnd(_)]
        ));
    }

    #[test]
    fn a_network_denial_leaves_the_inner_commands_row_to_its_rollout_line() {
        let raw = decision("exec-1", "denied", None, Some(DECIDED));
        assert!(matches!(
            &rows(&OtelNormalizer::new(), &raw)[..],
            [CoreRow::WaitEnd(_)]
        ));
    }

    #[test]
    fn two_decisions_on_one_call_end_two_waits() {
        let ends: Vec<EventId> = ["2026-10-01T00:00:09.000Z", "2026-10-01T00:00:12.000Z"]
            .into_iter()
            .flat_map(|decided| {
                rows(
                    &OtelNormalizer::new(),
                    &decision("exec-1", "approved", Some("User"), Some(decided)),
                )
            })
            .map(|row| row.header().event_id)
            .collect();
        assert_ne!(ends[0], ends[1], "one wait end for each decision");
        assert_eq!(
            ends,
            [
                wait_end_of(&native("exec-1"), &native("2026-10-01T00:00:09.000Z")),
                wait_end_of(&native("exec-1"), &native("2026-10-01T00:00:12.000Z")),
            ]
        );
    }

    #[test]
    fn a_config_approval_is_its_calls_decision_and_ends_no_wait() {
        // A hook's approval can't be told from a call that needed none, so neither ends a wait.
        for call_id in ["call_1", "exec-1"] {
            let raw = decision(call_id, "approved", Some("Config"), Some(DECIDED));
            let [CoreRow::ToolCallDecision(decided)] = &rows(&OtelNormalizer::new(), &raw)[..]
            else {
                panic!("the call's decision alone");
            };
            assert_eq!(
                (
                    decided.header.event_id,
                    decided.tool_call_id,
                    decided.session_id,
                    decided.permission_decision.as_str(),
                    decided.decision_source.as_str()
                ),
                (
                    decision_of(&native(call_id), &native(DECIDED)),
                    tool_call(&native(call_id)),
                    session(&native(THREAD)),
                    "approved",
                    "Config"
                ),
                "{call_id}"
            );
            assert_eq!(outcome(&raw), RecordOutcome::Mapped, "{call_id}");
        }
    }

    #[test]
    fn a_persons_decline_after_a_config_approval_of_the_same_call_is_its_latest_decision() {
        // Codex logs `Config` for a known-safe command it runs sandboxed, then asks the person
        // before retrying it unsandboxed (0.169.0: `core/src/tools/orchestrator.rs:195-202,
        // 439-531`).
        const RETRIED: &str = "2026-10-01T00:00:10.000Z";
        // The records' own times are equal, as `decision` writes them: the decisions' times order
        // them.
        let approved = decision("exec-1", "approved", Some("Config"), Some(DECIDED));
        let declined = decision("exec-1", "denied", Some("User"), Some(RETRIED));
        let decisions: Vec<_> = [approved, declined]
            .iter()
            .flat_map(|raw| rows(&OtelNormalizer::new(), raw))
            .filter_map(|row| match row {
                CoreRow::ToolCallDecision(decided) => Some(*decided),
                _ => None,
            })
            .collect();
        let [first, latest] = &decisions[..] else {
            panic!("both decisions");
        };
        assert_ne!(
            first.header.event_id, latest.header.event_id,
            "both are kept"
        );
        assert_eq!(first.tool_call_id, latest.tool_call_id);
        assert_eq!(
            [first.header.ts, latest.header.ts]
                .map(|ts| ts.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
            [DECIDED, RETRIED]
        );
        assert_eq!(
            (
                latest.permission_decision.as_str(),
                latest.decision_source.as_str()
            ),
            ("denied", "User")
        );
    }

    #[test]
    fn a_broken_decision_is_malformed() {
        let unnamed = log(
            OTEL,
            at(9),
            TOOL_DECISION,
            "",
            &[],
            &[("decision", "denied")],
        );
        assert_eq!(
            outcome(&unnamed),
            RecordOutcome::Malformed,
            "no thread, call or tool"
        );
        assert_eq!(
            outcome(&decision("exec-1", "approved", Some("User"), None)),
            RecordOutcome::Malformed,
            "no event.timestamp"
        );
    }

    /// A `codex.tool_result` on `call_id` that ran for `duration_ms`, with `success` when given,
    /// as Codex writes it.
    fn tool_result(
        call_id: Option<&str>,
        success: Option<&str>,
        duration_ms: &str,
    ) -> scry_pipeline::RawRecord {
        let attributes: Vec<(&str, &str)> = [
            ("event.name", "codex.tool_result"),
            ("conversation.id", THREAD),
            ("tool_name", "exec"),
            ("duration_ms", duration_ms),
        ]
        .into_iter()
        .chain(call_id.map(|call_id| ("call_id", call_id)))
        .chain(success.map(|success| ("success", success)))
        .collect();
        log(OTEL, at(9), "", "", &[], &attributes)
    }

    #[test]
    fn a_tool_result_is_its_tool_calls_facet_with_the_tools_own_verdict() {
        for (success, has_run) in [("true", true), ("false", false)] {
            let raw = tool_result(Some("call_1"), Some(success), "150");
            let [CoreRow::ToolCallOtel(facet)] = &rows(&OtelNormalizer::new(), &raw)[..] else {
                panic!("one tool call facet");
            };
            assert_eq!(facet.header.event_id, tool_call(&native("call_1")));
            assert_eq!(facet.session_id, session(&native(THREAD)));
            assert_eq!(
                (facet.turn_id, facet.duration_ms, facet.codex_has_run),
                (None, Some(150), Some(has_run)),
                "{success}"
            );
        }
    }

    #[test]
    fn a_tool_result_without_its_call_or_verdict_or_with_a_bad_duration_is_malformed() {
        for raw in [
            tool_result(None, Some("true"), "150"),
            tool_result(Some("call_1"), None, "150"),
            tool_result(Some("call_1"), Some("yes"), "150"),
            tool_result(Some("call_1"), Some("true"), "soon"),
        ] {
            assert_eq!(outcome(&raw), RecordOutcome::Malformed, "{raw:?}");
        }
    }

    proptest! {
        #[test]
        fn map_never_panics(value in any::<String>()) {
            let raw = decision(&value, &value, Some(&value), Some(&value));
            let _ = OtelNormalizer::new().map(RowContext::new(&raw, 1));
            let raw = tool_result(Some(&value), Some(&value), &value);
            let _ = OtelNormalizer::new().map(RowContext::new(&raw, 1));
        }
    }
}
