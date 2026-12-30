//! OTel `tool_decision` events to their tool calls' decisions and the ends of permission waits,
//! `tool_result` events to their tool calls' OTel facets, and `hook_execution_complete` events to
//! their hook event runs.

use std::collections::BTreeMap;
use std::sync::Arc;

use scry_pipeline::{MapOutcome, MappedRows, Normalizer, RawInput, RawLog, RawSignal, RowContext};
use scry_schema::{
    ClaudeCodeHookEventRunRow, CoreRow, CoreTable, DecisionSource, EventId, HookEvent, NativeId,
    NormalizerId, PermissionDecision, StepStatus, ToolCallDecisionRow, ToolCallOtelRow, WaitEndRow,
};

use super::{OWNER, Place, is_user_decision, tool_call_id, wait_end_id};
use crate::capture::ids;
use crate::normalize::Identity;
use crate::normalize::inventory::{OTEL_KINDS, TOOLS_OTEL, event_name};

/// Maps each `tool_decision` event to its tool call's `core_tool_call_decision` facet, whoever
/// decided, and one whose `source` starts with `user_` also to a `core_wait_end` row, keyed on the
/// tool call it names. The wait it ends started at a `PermissionRequest` hook, which names no tool
/// call, so the linker attaches the end. Each `tool_result` event writes its tool call's
/// `core_tool_call_otel` facet, and each `hook_execution_complete` event its
/// `core_claude_code_hook_event_run` row.
pub(super) struct OtelNormalizer(Identity);

scry_pipeline::read_kinds! {
    /// An OTel event this normalizer reads, by `event.name`.
    pub(crate) enum ReadEvent {
        ToolDecision => "tool_decision",
        ToolResult => "tool_result",
        HookExecutionComplete => "hook_execution_complete",
    }
}

impl OtelNormalizer {
    pub(super) fn new() -> Self {
        Self(Identity::new(TOOLS_OTEL, [Arc::clone(&OTEL_KINDS)]))
    }
}

/// Whether a decision's source is `user_*`, which ends a wait.
enum Source {
    /// A `user_*` source: a person at the prompt, or a session or settings rule; `aborted` when
    /// the decision is `user_abort` or `cancelled`, which ends the wait without an answer.
    User { aborted: bool },
    /// A `config`, `classifier` or `hook` source.
    Other,
}

impl Source {
    fn of(source: &DecisionSource, decision: &PermissionDecision) -> Self {
        match (source.as_str(), decision.as_str()) {
            _ if !is_user_decision(source) => Self::Other,
            ("user_abort", _) | (_, "cancelled") => Self::User { aborted: true },
            _ => Self::User { aborted: false },
        }
    }
}

/// The `tool_decision` attributes the decision facet keeps as `claude-code.<attribute>`: the
/// permission mode the call was checked in, and the auto-mode classifier's verdict and category on
/// an auto-mode `config` decision (Claude Code 2.1.312).
const DECISION_ATTRIBUTES: [&str; 3] = [
    "permission_mode",
    "classifier_verdict",
    "classifier_category",
];

impl Normalizer for OtelNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        7
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        match ReadEvent::parse(event_name(log)) {
            Some(ReadEvent::ToolDecision) => decision_rows(record, log),
            Some(ReadEvent::ToolResult) => tool_result_facet(record, log),
            Some(ReadEvent::HookExecutionComplete) => hook_event_run(record, log),
            None => MapOutcome::Unmapped,
        }
    }
}

/// A `tool_result` event's `core_tool_call_otel` facet, under the tool call's `event_id`: the
/// event's `tool_use_id` is the transcript's `tool_use` block id (Claude Code 2.1.312). Its
/// `success` means the call succeeded, which the transcript's end status holds, so only a failure's
/// `error_type` is kept: always a class, never message text (the error's class or name, `Error:`
/// and an errno-style code such as `ENOENT`, `Error` or `UnknownError`). An event without its ids
/// or with a duration that isn't a count is malformed.
fn tool_result_facet(record: RowContext<'_>, log: &RawLog) -> MapOutcome {
    let attribute = |key: &str| log.attributes.get(key).map(String::as_str);
    let native = ids(record.raw());
    let (Some(place), Some(tool_use_id), Ok(duration_ms)) = (
        Place::of(&native),
        native.tool_call,
        attribute("duration_ms").map(str::parse::<u64>).transpose(),
    ) else {
        return MapOutcome::Malformed;
    };
    let facet = ToolCallOtelRow {
        header: record.header(tool_call_id(&tool_use_id), log.timestamp, BTreeMap::new()),
        session_id: place.session,
        turn_id: place.turn,
        duration_ms,
        codex_has_run: None,
        claude_code_error_type: attribute("error_type").and_then(|class| class.parse().ok()),
    };
    MapOutcome::Mapped(MappedRows::from(CoreRow::ToolCallOtel(Box::new(facet))))
}

/// A `hook_execution_complete` event's `core_claude_code_hook_event_run` row, in the session or
/// subagent the hooks ran in. The event names no step, so the row is keyed on its session, its
/// `event.sequence` (the event's number in its process) and its time, which a resumed session's
/// new process can't repeat. `hook_name` is the event, or the event and its match query joined by
/// `:` (`PostToolUse:Bash`). An event without its session, sequence or hook event, or with a count
/// that isn't a number, is malformed.
fn hook_event_run(record: RowContext<'_>, log: &RawLog) -> MapOutcome {
    hook_event_run_row(record, log).map_or(MapOutcome::Malformed, |row| {
        MapOutcome::Mapped(MappedRows::from(CoreRow::ClaudeCodeHookEventRun(Box::new(
            row,
        ))))
    })
}

/// [`hook_event_run`]'s row, or `None` when the event is malformed.
fn hook_event_run_row(record: RowContext<'_>, log: &RawLog) -> Option<ClaudeCodeHookEventRunRow> {
    let attribute = |key: &str| log.attributes.get(key).map(String::as_str);
    // An absent count or flag is null; one that doesn't parse makes the event malformed.
    let count = |key: &str| attribute(key).map(str::parse::<u64>).transpose().ok();
    let flag = |key: &str| attribute(key).map(str::parse::<bool>).transpose().ok();
    let native = ids(record.raw());
    let place = Place::of(&native)?;
    let session = native.session.as_ref()?;
    let sequence: NativeId = attribute("event.sequence")?.parse().ok()?;
    let event: HookEvent = attribute("hook_event")?.parse().ok()?;
    let at: NativeId = log
        .timestamp
        .to_rfc3339()
        .parse()
        .expect("an RFC 3339 time is non-empty");
    let match_query = attribute("hook_name")
        .and_then(|name| name.strip_prefix(event.as_str())?.strip_prefix(':'))
        .filter(|query| !query.is_empty())
        .map(Box::from);
    Some(ClaudeCodeHookEventRunRow {
        header: record.header(
            EventId::derive_in(
                CoreTable::ClaudeCodeHookEventRun,
                OWNER,
                &[session, &sequence, &at],
            ),
            log.timestamp,
            BTreeMap::new(),
        ),
        session_id: place.session,
        turn_id: place.turn,
        event,
        match_query,
        end_time: log.timestamp,
        duration_ms: count("total_duration_ms")?,
        hook_count: count("num_hooks")?,
        success_count: count("num_success")?,
        blocking_count: count("num_blocking")?,
        non_blocking_error_count: count("num_non_blocking_error")?,
        cancelled_count: count("num_cancelled")?,
        stdout_chars: count("stdout_chars")?,
        additional_context_chars: count("additional_context_chars")?,
        system_message_chars: count("system_message_chars")?,
        initial_user_message_chars: count("initial_user_message_chars")?,
        persisted_output_count: count("num_outputs_persisted")?,
        is_managed_only: flag("managed_only")?,
        is_safe_mode: flag("safe_mode")?,
    })
}

/// A `tool_decision` event's `core_tool_call_decision` row, and its `core_wait_end` row when its
/// source is `user_*`.
fn decision_rows(record: RowContext<'_>, log: &RawLog) -> MapOutcome {
    let attribute = |key: &str| log.attributes.get(key).map(String::as_str);
    let native = ids(record.raw());
    let (Some(place), Some(tool_use_id), Some(Ok(decision)), Some(Ok(source))) = (
        Place::of(&native),
        native.tool_call,
        attribute("decision").map(str::parse::<PermissionDecision>),
        attribute("source").map(str::parse::<DecisionSource>),
    ) else {
        return MapOutcome::Malformed;
    };
    let call = tool_call_id(&tool_use_id);
    // A retry can have a different raw position. Keep competing answers even at the same
    // instant, and escape key separators in the harness's free-form decision and source.
    let evidence: NativeId =
        serde_json::to_string(&(place.session, place.turn, log.timestamp, &decision, &source))
            .expect("ids, times and strings serialize to JSON")
            .parse()
            .expect("a JSON array is nonempty and escapes control characters");
    let decision_id = EventId::derive_in(
        CoreTable::ToolCallDecision,
        OWNER,
        &[&tool_use_id, &evidence],
    );
    let attributes = DECISION_ATTRIBUTES
        .into_iter()
        .filter_map(|key| Some((format!("claude-code.{key}"), attribute(key)?.to_owned())))
        .collect();
    let decided = CoreRow::ToolCallDecision(Box::new(ToolCallDecisionRow {
        header: record.header(decision_id, log.timestamp, attributes),
        session_id: place.session,
        turn_id: place.turn,
        tool_call_id: call,
        permission_decision: decision.clone(),
        decision_source: source.clone(),
    }));
    let status = match Source::of(&source, &decision) {
        // Only a `user_*` source ends a wait, though a hook, a recheck or the classifier can
        // also answer an open prompt.
        Source::Other => return MapOutcome::Mapped(MappedRows::from(decided)),
        // An abort while the prompt was open ends the wait without an answer.
        Source::User { aborted: true } => StepStatus::Cancelled,
        Source::User { aborted: false } => StepStatus::Ok,
    };
    let end = CoreRow::WaitEnd(Box::new(WaitEndRow {
        header: record.header(wait_end_id(call), log.timestamp, BTreeMap::new()),
        session_id: place.session,
        turn_id: place.turn,
        end_time: log.timestamp,
        status,
        permission_decision: Some(decision),
        decision_source: Some(source),
    }));
    MapOutcome::Mapped(MappedRows::new(vec![decided, end]).expect("two rows"))
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeZone, Utc};
    use proptest::prelude::*;
    use scry_schema::{ErrorClass, SessionId, TurnId};

    use super::*;
    use crate::normalize::tools::OWNER;
    use scry_pipeline::{RawRecord, RecordOutcome};

    use crate::OTEL;
    use crate::normalize::conversation::records::outcome;
    use crate::normalize::tools::test_support::{map_outcome, native, normalized, record, rows};

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 2, 17, 0, 9)
            .single()
            .expect("a valid time")
    }

    fn event(attributes: &[(&str, &str)]) -> RawRecord {
        record(OTEL, "claude_code.tool_decision", at(), attributes)
    }

    fn map(attributes: &[(&str, &str)]) -> Option<Vec<CoreRow>> {
        rows(&OtelNormalizer::new(), &event(attributes))
    }

    /// A decision on call `toolu_1`, with `attributes` beside its ids and answer.
    fn decision_event_with(decision: &str, source: &str, attributes: &[(&str, &str)]) -> RawRecord {
        let base = [
            ("event.name", "tool_decision"),
            ("session.id", "s-1"),
            ("prompt.id", "p-1"),
            ("tool_use_id", "toolu_1"),
            ("tool_name", "Bash"),
            ("decision", decision),
            ("source", source),
        ];
        let all: Vec<_> = base.into_iter().chain(attributes.iter().copied()).collect();
        event(&all)
    }

    fn decision_event(decision: &str, source: &str) -> RawRecord {
        decision_event_with(decision, source, &[])
    }

    fn decision(answer: &str, source: &str) -> Option<Vec<CoreRow>> {
        rows(&OtelNormalizer::new(), &decision_event(answer, source))
    }

    /// The wait end a `user_*` decision maps to beside its tool call's decision.
    fn end(answer: &str, source: &str) -> WaitEndRow {
        match decision(answer, source).as_deref() {
            Some([CoreRow::ToolCallDecision(_), CoreRow::WaitEnd(end)]) => (**end).clone(),
            other => panic!("a decision and a wait end, got {other:?}"),
        }
    }

    /// The tool call decision, and nothing else, that `raw` maps to.
    fn only_decision(raw: &RawRecord) -> ToolCallDecisionRow {
        match rows(&OtelNormalizer::new(), raw).as_deref() {
            Some([CoreRow::ToolCallDecision(decided)]) => (**decided).clone(),
            other => panic!("one tool call decision, got {other:?}"),
        }
    }

    #[test]
    fn a_user_decision_ends_a_wait_keyed_on_its_tool_call() {
        let end = end("reject", "user_reject");
        assert_eq!(
            end.header.event_id,
            wait_end_id(tool_call_id(&native("toolu_1")))
        );
        assert_eq!(
            (end.session_id, end.turn_id),
            (
                SessionId::derive(OWNER, &[&native("s-1")]),
                Some(TurnId::derive(OWNER, &[&native("p-1")]))
            )
        );
        assert_eq!((end.end_time, end.status), (at(), StepStatus::Ok));
        assert_eq!(
            (
                end.permission_decision
                    .as_ref()
                    .map(PermissionDecision::as_str),
                end.decision_source.as_ref().map(DecisionSource::as_str)
            ),
            (Some("reject"), Some("user_reject"))
        );
    }

    #[test]
    fn an_abort_ends_its_wait_cancelled() {
        for (answer, source) in [("reject", "user_abort"), ("cancelled", "user_temporary")] {
            assert_eq!(
                end(answer, source).status,
                StepStatus::Cancelled,
                "{answer}/{source}"
            );
        }
    }

    #[test]
    fn every_decision_is_its_tool_calls_and_only_a_user_source_ends_a_wait() {
        // The sources Claude Code 2.1.312 sends with no prompt open, and for an answered prompt.
        for (answer, source) in [
            ("accept", "config"),
            ("reject", "config"),
            ("accept", "classifier"),
            ("accept", "hook"),
            ("reject", "hook"),
        ] {
            let raw = decision_event(answer, source);
            let decided = only_decision(&raw);
            assert_eq!(decided.tool_call_id, tool_call_id(&native("toolu_1")));
            assert_ne!(decided.header.event_id, decided.tool_call_id);
            assert_eq!(decided, only_decision(&raw));
            assert_eq!(
                (decided.session_id, decided.turn_id),
                (
                    SessionId::derive(OWNER, &[&native("s-1")]),
                    Some(TurnId::derive(OWNER, &[&native("p-1")]))
                )
            );
            assert_eq!(
                (
                    decided.permission_decision.as_str(),
                    decided.decision_source.as_str()
                ),
                (answer, source)
            );
            // An event without a permission mode or classifier verdict stores none.
            assert_eq!(
                decided.header.attributes,
                BTreeMap::new(),
                "{answer}/{source}"
            );
            assert_eq!(outcome(&raw), RecordOutcome::Mapped, "{answer}/{source}");
        }
        let user_rows = decision("reject", "user_reject").expect("rows");
        let [CoreRow::ToolCallDecision(decided), CoreRow::WaitEnd(_)] = &user_rows[..] else {
            panic!("a decision and a wait end, got {user_rows:?}");
        };
        assert_eq!(
            (
                decided.permission_decision.as_str(),
                decided.decision_source.as_str()
            ),
            ("reject", "user_reject")
        );
    }

    #[test]
    fn a_decision_keeps_its_permission_mode_and_classifier_verdict() {
        let raw = decision_event_with(
            "reject",
            "config",
            &[
                ("permission_mode", "auto"),
                ("classifier_verdict", "block"),
                ("classifier_category", "destructive"),
            ],
        );
        let attributes = only_decision(&raw).header.attributes;
        assert_eq!(
            attributes,
            BTreeMap::from(
                [
                    ("claude-code.permission_mode", "auto"),
                    ("claude-code.classifier_verdict", "block"),
                    ("claude-code.classifier_category", "destructive"),
                ]
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
            )
        );
    }

    #[test]
    fn a_decision_without_its_ids_or_answer_is_malformed() {
        let full = [
            ("event.name", "tool_decision"),
            ("session.id", "s-1"),
            ("tool_use_id", "toolu_1"),
            ("decision", "accept"),
            ("source", "user_temporary"),
        ];
        for missing in ["session.id", "tool_use_id", "decision", "source"] {
            let partial: Vec<_> = full
                .into_iter()
                .filter(|(key, _)| *key != missing)
                .collect();
            let raw = event(&partial);
            assert_eq!(
                map_outcome(&OtelNormalizer::new(), &raw),
                MapOutcome::Malformed,
                "{missing}"
            );
            assert_eq!(outcome(&raw), RecordOutcome::Malformed, "{missing}");
        }
    }

    #[test]
    fn a_decision_named_only_by_its_record_name_ends_its_wait() {
        // OTel's record name says what `event.name` would, as for every other Claude Code event.
        let mut raw = record(
            OTEL,
            "",
            at(),
            &[
                ("session.id", "s-1"),
                ("prompt.id", "p-1"),
                ("tool_use_id", "toolu_1"),
                ("decision", "accept"),
                ("source", "user_permanent"),
            ],
        );
        if let RawSignal::Log(log) = &mut raw.signal {
            "claude_code.tool_decision".clone_into(&mut log.event_name);
        }
        let rows = normalized(std::slice::from_ref(&raw));
        let [CoreRow::ToolCallDecision(_), CoreRow::WaitEnd(end)] = &rows[..] else {
            panic!("a decision and a wait end, got {rows:?}");
        };
        assert_eq!(
            end.header.event_id,
            wait_end_id(tool_call_id(&native("toolu_1")))
        );
        assert_eq!(outcome(&raw), RecordOutcome::Mapped);
    }

    /// A `tool_result` event of call `toolu_1` with `attributes` beside its ids.
    fn tool_result_event(attributes: &[(&str, &str)]) -> RawRecord {
        let ids = [
            ("event.name", "tool_result"),
            ("session.id", "s-1"),
            ("prompt.id", "p-1"),
            ("tool_use_id", "toolu_1"),
            ("tool_name", "Bash"),
        ];
        let all: Vec<_> = ids.into_iter().chain(attributes.iter().copied()).collect();
        record(OTEL, "claude_code.tool_result", at(), &all)
    }

    /// The one facet a `tool_result` event maps to.
    fn facet(attributes: &[(&str, &str)]) -> ToolCallOtelRow {
        match rows(&OtelNormalizer::new(), &tool_result_event(attributes)).as_deref() {
            Some([CoreRow::ToolCallOtel(facet)]) => (**facet).clone(),
            other => panic!("one tool call facet, got {other:?}"),
        }
    }

    #[test]
    fn a_tool_result_writes_its_calls_facet_and_a_failure_its_class() {
        let succeeded = facet(&[("success", "true"), ("duration_ms", "40")]);
        assert_eq!(succeeded.header.event_id, tool_call_id(&native("toolu_1")));
        assert_eq!(
            (succeeded.session_id, succeeded.turn_id),
            (
                SessionId::derive(OWNER, &[&native("s-1")]),
                Some(TurnId::derive(OWNER, &[&native("p-1")]))
            )
        );
        assert_eq!(
            (
                succeeded.duration_ms,
                succeeded.codex_has_run,
                succeeded.claude_code_error_type
            ),
            (Some(40), None, None)
        );
        let failed = facet(&[
            ("success", "false"),
            ("duration_ms", "7"),
            ("error_type", "ShellError"),
            ("error", "Exit code 1"),
        ]);
        assert_eq!(
            (
                failed.duration_ms,
                failed
                    .claude_code_error_type
                    .as_ref()
                    .map(ErrorClass::as_str)
            ),
            (Some(7), Some("ShellError"))
        );
    }

    #[test]
    fn a_tool_result_inside_a_subagent_is_in_the_subagents_session() {
        let in_subagent = facet(&[("success", "true"), ("agent_id", "a-1")]);
        assert_eq!(
            in_subagent.session_id,
            SessionId::derive(OWNER, &[&native("a-1")])
        );
    }

    #[test]
    fn a_tool_result_without_its_ids_or_with_a_bad_duration_is_malformed() {
        let bad_duration = tool_result_event(&[("duration_ms", "soon")]);
        let mut records = vec![bad_duration];
        for missing in ["session.id", "tool_use_id"] {
            let mut raw = tool_result_event(&[]);
            if let RawSignal::Log(log) = &mut raw.signal {
                log.attributes.remove(missing);
            }
            records.push(raw);
        }
        for raw in records {
            assert_eq!(
                map_outcome(&OtelNormalizer::new(), &raw),
                MapOutcome::Malformed
            );
            assert_eq!(outcome(&raw), RecordOutcome::Malformed);
        }
    }

    /// A `hook_execution_complete` event as 2.1.312 sends it, with `own` on top.
    fn hook_event(own: &[(&str, &str)]) -> RawRecord {
        let attributes: Vec<(&str, &str)> = [
            ("event.name", "hook_execution_complete"),
            ("event.sequence", "7"),
            ("session.id", "s-1"),
            ("agent_id", "a-1"),
            ("prompt.id", "p-1"),
            ("hook_event", "PostToolUse"),
            ("hook_name", "PostToolUse:Bash"),
            ("num_hooks", "5"),
            ("num_success", "3"),
            ("num_blocking", "1"),
            ("num_non_blocking_error", "1"),
            ("num_cancelled", "0"),
            ("total_duration_ms", "518"),
            ("stdout_chars", "120"),
            ("additional_context_chars", "12"),
            ("system_message_chars", "7"),
            ("initial_user_message_chars", "0"),
            ("num_outputs_persisted", "1"),
            ("managed_only", "false"),
            ("safe_mode", "true"),
        ]
        .into_iter()
        .chain(own.iter().copied())
        .collect();
        record(
            OTEL,
            "claude_code.hook_execution_complete",
            at(),
            &attributes,
        )
    }

    /// The one hook event run `raw` maps to.
    fn hook_event_run_of(raw: &RawRecord) -> ClaudeCodeHookEventRunRow {
        match rows(&OtelNormalizer::new(), raw).as_deref() {
            Some([CoreRow::ClaudeCodeHookEventRun(run)]) => (**run).clone(),
            other => panic!("one hook event run, got {other:?}"),
        }
    }

    #[test]
    fn a_hook_event_run_keeps_its_counts_sizes_and_match_query_in_its_subagent() {
        let run = hook_event_run_of(&hook_event(&[]));
        assert_eq!(
            (run.session_id, run.turn_id, run.end_time),
            (
                SessionId::derive(OWNER, &[&native("a-1")]),
                Some(TurnId::derive(OWNER, &[&native("p-1")])),
                at()
            )
        );
        assert_eq!(
            (run.event.as_str(), run.match_query.as_deref()),
            ("PostToolUse", Some("Bash"))
        );
        assert_eq!(
            [
                run.duration_ms,
                run.hook_count,
                run.success_count,
                run.blocking_count,
                run.non_blocking_error_count,
                run.cancelled_count,
                run.stdout_chars,
                run.additional_context_chars,
                run.system_message_chars,
                run.initial_user_message_chars,
                run.persisted_output_count,
            ],
            [518, 5, 3, 1, 1, 0, 120, 12, 7, 0, 1].map(Some)
        );
        assert_eq!(
            (run.is_managed_only, run.is_safe_mode),
            (Some(false), Some(true))
        );

        // An event with no match query names none.
        let stop = hook_event_run_of(&hook_event(&[
            ("hook_event", "Stop"),
            ("hook_name", "Stop"),
        ]));
        assert_eq!(stop.match_query, None);
    }

    #[test]
    fn hook_event_runs_differ_by_sequence_and_time_and_repeat_on_a_rerun() {
        let id = |raw: &RawRecord| hook_event_run_of(raw).header.event_id;
        let first = hook_event(&[]);
        assert_eq!(id(&first), id(&first.clone()));
        assert_ne!(id(&first), id(&hook_event(&[("event.sequence", "8")])));
        let mut later = hook_event(&[]);
        if let RawSignal::Log(log) = &mut later.signal {
            log.timestamp += chrono::TimeDelta::seconds(1);
        }
        assert_ne!(id(&first), id(&later));
    }

    #[test]
    fn a_hook_event_without_its_ids_or_with_a_bad_count_is_malformed() {
        let mut records = vec![
            hook_event(&[("num_hooks", "five")]),
            hook_event(&[("managed_only", "maybe")]),
        ];
        for missing in [
            &["session.id", "agent_id"][..],
            &["event.sequence"],
            &["hook_event"],
        ] {
            let mut raw = hook_event(&[]);
            if let RawSignal::Log(log) = &mut raw.signal {
                for key in missing {
                    log.attributes.remove(*key);
                }
            }
            records.push(raw);
        }
        for raw in records {
            assert_eq!(outcome(&raw), RecordOutcome::Malformed);
        }
    }

    #[test]
    fn a_hook_event_missing_a_count_or_flag_keeps_it_unknown() {
        let mut raw = hook_event(&[]);
        if let RawSignal::Log(log) = &mut raw.signal {
            log.attributes.remove("num_hooks");
            log.attributes.remove("safe_mode");
        }
        let run = hook_event_run_of(&raw);
        assert_eq!(
            (run.hook_count, run.is_safe_mode, run.duration_ms),
            (None, None, Some(518))
        );
    }

    proptest! {
        #[test]
        fn map_never_panics(
            values in prop::collection::vec(any::<String>(), 6),
        ) {
            let keys = ["event.name", "session.id", "prompt.id", "tool_use_id", "decision", "source"];
            let attributes: Vec<_> = keys.into_iter().zip(values.iter().map(String::as_str)).collect();
            let _ = map(&attributes);
            let _ = decision(&values[0], &values[1]);
            let result = [("duration_ms", values[2].as_str()), ("error_type", values[3].as_str())];
            let _ = rows(&OtelNormalizer::new(), &tool_result_event(&result));
            let hook = [
                ("event.sequence", values[0].as_str()),
                ("hook_event", values[1].as_str()),
                ("hook_name", values[2].as_str()),
                ("num_hooks", values[3].as_str()),
                ("total_duration_ms", values[4].as_str()),
                ("safe_mode", values[5].as_str()),
            ];
            let _ = rows(&OtelNormalizer::new(), &hook_event(&hook));
        }
    }
}
