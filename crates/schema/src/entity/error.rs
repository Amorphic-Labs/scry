//! `core_error`: a request that failed, or a try that failed or was cancelled; a failure's
//! fingerprint, which `core_error`, `core_tool_call_end`, `core_codex_tool_call_item` and
//! `core_hook_run` carry; and `core_content_errors`, its message template.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{
    CodexToolCallItemRow, CoreRow, HookRunRow, Provider, RowHeader, Speed, StepStatus,
    ToolCallEndRow,
};
use crate::class::Column;
use crate::event_id::separated_digest;
use crate::name::check_non_empty;
use crate::{CoreTable, HarnessKind, LlmCallId, NativeId, SessionId, TurnId};

string_newtype! {
    /// An error's class, as the harness or provider names it (`overloaded_error`,
    /// `rate_limit_error`, `stream_disconnected`).
    pub struct ErrorClass, checked by check_non_empty;
}

string_newtype! {
    /// The API's own code for an error, finer than its class (Claude Code's `apiErrorCode`, the
    /// API's `error.details.error_code`).
    pub struct ApiErrorCode, checked by check_api_error_code;
}

/// Checks `^[a-z][a-z0-9_]{0,63}$`, the form of the codes Claude Code writes, so no message text
/// reaches the meta column.
fn check_api_error_code(code: &str) -> Result<(), &'static str> {
    let is_code = code.len() <= 64
        && code.starts_with(|c: char| c.is_ascii_lowercase())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if is_code {
        Ok(())
    } else {
        Err("a lowercase code such as `credit_balance_too_low`")
    }
}

/// A failure's group within its table and harness: a hash of the row's own error facts.
///
/// It fits in 53 bits, so a JSON reader keeps it exact. Set only on a failure, so a row without
/// one is no failure: an end that succeeded, was denied or was cancelled, or a try that failed
/// or was cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ErrorFingerprint(u64);

/// The facts a failure row is grouped by, read from the row itself; the tool, category and
/// shell programs join it at read time on its `event_id`.
#[derive(Clone, Copy, Debug)]
pub(super) struct ErrorFacts<'a> {
    pub(super) class: Option<&'a ErrorClass>,
    pub(super) api_error_code: Option<&'a ApiErrorCode>,
    pub(super) http_status: Option<u16>,
    pub(super) exit_code: Option<i32>,
    /// The template of the row's `core_content_errors` row, when the other facts don't tell the
    /// failure apart.
    pub(super) message_template: Option<&'a str>,
}

impl ErrorFingerprint {
    /// The bits a fingerprint holds, so it travels as an exact JSON number.
    const BITS: u32 = 53;

    /// The fingerprint of a failure in `table` of `harness` with `facts`: the first 53 bits,
    /// big-endian, of SHA-256 over `error␟<entity>␟<harness>␟<class>␟<api_error_code>␟
    /// <http_status>␟<exit_code>␟<message_template>`, an absent part empty, as an `event_id`
    /// key is derived.
    pub(super) fn derive(table: CoreTable, harness: &HarnessKind, facts: ErrorFacts<'_>) -> Self {
        let ErrorFacts {
            class,
            api_error_code,
            http_status,
            exit_code,
            message_template,
        } = facts;
        let parts: [&str; 7] = [
            table.entity(),
            harness.as_str(),
            class.map_or("", ErrorClass::as_str),
            api_error_code.map_or("", ApiErrorCode::as_str),
            &http_status.map_or_default(|status| status.to_string()),
            &exit_code.map_or_default(|code| code.to_string()),
            message_template.unwrap_or_default(),
        ];
        let [b0, b1, b2, b3, b4, b5, b6, b7, ..] = separated_digest(b"error", parts);
        Self(u64::from_be_bytes([b0, b1, b2, b3, b4, b5, b6, b7]) >> (u64::BITS - Self::BITS))
    }
}

/// A `core_error` row: a request that failed, or a try that failed or was cancelled.
///
/// A failed request comes from Claude Code's `isApiErrorMessage` line or OTel `api_error`, or a
/// Codex turn's error; a try from a Codex `PostModelRequest` hook or a Claude Code
/// `system/api_error` retry notice. Only a row with an `error_fingerprint` is a final failure: a
/// try, and the error of a Codex turn that stayed interrupted, carry none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session.
    pub session_id: SessionId,
    /// The turn, when the record names it.
    pub turn_id: Option<TurnId>,
    /// The call that failed, when the record names it.
    pub llm_call_id: Option<LlmCallId>,
    /// The error's class.
    pub class: Option<ErrorClass>,
    /// The HTTP status.
    pub http_status: Option<u16>,
    /// The API's own code for the error, finer than its class.
    pub api_error_code: Option<ApiErrorCode>,
    /// The failure's fingerprint; none on a try or an interrupted turn's error.
    pub error_fingerprint: Option<ErrorFingerprint>,
    /// The provider that answered.
    pub provider: Option<Provider>,
    /// Whether the harness retries it.
    pub is_retryable: Option<bool>,
    /// The speed the request asked for (OTel `api_error`'s `speed`).
    pub requested_speed: Option<Speed>,
    /// Whether the request was billed with no usage reported, so its cost is unknown: kept out
    /// of totals and counted beside them.
    pub is_cost_unknown: bool,
    /// Claude Code's `agentId`: null in a session's main transcript, set in a subagent's.
    pub claude_code_agent_id: Option<NativeId>,
    /// The record's byte offset in its file (`scry.offset`), which orders it among its file's
    /// rows.
    pub source_offset: Option<u64>,
}

impl ErrorRow {
    /// The fingerprint of this failure in `harness`'s rows: over its class, API code and HTTP
    /// status, and the template of its `core_content_errors` row, if it has one. Only a final
    /// failure carries it: [`FallibleRow::InterimError`] writes a try or an interrupted turn's
    /// error without one.
    pub fn fingerprint(
        &self,
        harness: &HarnessKind,
        message_template: Option<&str>,
    ) -> ErrorFingerprint {
        ErrorFingerprint::derive(
            CoreTable::Error,
            harness,
            ErrorFacts {
                class: self.class.as_ref(),
                api_error_code: self.api_error_code.as_ref(),
                http_status: self.http_status,
                exit_code: None,
                message_template,
            },
        )
    }
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("llm_call_id"),
    Column::meta("class"),
    Column::meta("http_status"),
    Column::meta("api_error_code"),
    // Meta, though it hashes the message template too: the hash holds none of its text.
    Column::meta("error_fingerprint"),
    Column::meta("provider"),
    Column::meta("is_retryable"),
    Column::meta("requested_speed"),
    Column::meta("is_cost_unknown"),
    Column::meta("claude_code_agent_id"),
    Column::meta("source_offset"),
];

/// A `core_content_errors` row: a failure's message template, under the failure row's
/// `event_id` (a `core_error`, `core_tool_call_end`, `core_codex_tool_call_item` or
/// `core_hook_run` row).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentErrorRow {
    /// The row header; `event_id` is the failure row's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, so its failures read without a join.
    pub session_id: SessionId,
    /// The template of the failure's message (`scry_pipeline::message_template`).
    pub message_template: Box<str>,
    /// The secret values masked out of the content columns, by the index their
    /// `[secret:<rule>:<index>]` placeholders name; empty when nothing was masked.
    pub secrets: Box<[Box<str>]>,
}

/// A row that can record a failure: an error, a tool call's end or Codex item, or a hook run,
/// which [`FallibleRow::rows`] writes with a fingerprint when it failed for good and with its
/// message's template.
#[derive(Debug)]
pub enum FallibleRow {
    /// A request or turn that failed for good.
    Error(ErrorRow),
    /// A try that failed or a turn that was interrupted: its call or turn hasn't failed for good,
    /// so no fingerprint groups it.
    InterimError(ErrorRow),
    /// A tool call's end, which failed only when its status is `error`.
    ToolCallEnd(ToolCallEndRow),
    /// A Codex tool call's item facet, which failed only when its status is `error`. A failure
    /// with no message and no exit code (an MCP result's `isError`, a failed patch or agent call)
    /// keeps no template, so all such failures share one fingerprint.
    CodexToolCallItem(CodexToolCallItemRow),
    /// A hook run, which failed only when its status is `error`.
    HookRun(HookRunRow),
}

impl FallibleRow {
    /// The rows in `harness`'s data: the row, with a fingerprint when it failed for good,
    /// then the `core_content_errors` row of `message_template` under the row's
    /// `event_id`. A tool call's end or Codex item keeps a template only when it failed with no
    /// exit code, which groups it otherwise, and `message_template` runs only when the row keeps
    /// one.
    pub fn rows(
        self,
        harness: &HarnessKind,
        message_template: impl FnOnce() -> Option<Box<str>>,
    ) -> Vec<CoreRow> {
        let content = |failure: &RowHeader, session_id, template: Option<Box<str>>| {
            template.map(|message_template| {
                CoreRow::ContentErrors(Box::new(ContentErrorRow {
                    header: RowHeader {
                        attributes: BTreeMap::new(),
                        ..failure.clone()
                    },
                    session_id,
                    message_template,
                    secrets: Box::default(),
                }))
            })
        };
        let (row, content) = match self {
            Self::Error(mut row) => {
                let template = message_template();
                row.error_fingerprint = Some(row.fingerprint(harness, template.as_deref()));
                let content = content(&row.header, row.session_id, template);
                (CoreRow::Error(Box::new(row)), content)
            }
            Self::InterimError(mut row) => {
                row.error_fingerprint = None;
                let content = content(&row.header, row.session_id, message_template());
                (CoreRow::Error(Box::new(row)), content)
            }
            Self::ToolCallEnd(mut end) => {
                let template =
                    template_without_exit_code(end.status, end.exit_code, message_template);
                end.error_fingerprint = end.fingerprint(harness, template.as_deref());
                let content = content(&end.header, end.session_id, template);
                (CoreRow::ToolCallEnd(Box::new(end)), content)
            }
            Self::CodexToolCallItem(mut item) => {
                // A facet without a status, an inner command's, leaves the failure to its end.
                let template = item.status.and_then(|status| {
                    template_without_exit_code(status, item.exit_code, message_template)
                });
                item.error_fingerprint = item.fingerprint(harness, template.as_deref());
                let content = content(&item.header, item.session_id, template);
                (CoreRow::CodexToolCallItem(Box::new(item)), content)
            }
            Self::HookRun(mut run) => {
                let template = message_template();
                run.error_fingerprint = run.fingerprint(harness, template.as_deref());
                let content = content(&run.header, run.step.session_id, template);
                (CoreRow::HookRun(Box::new(run)), content)
            }
        };
        std::iter::once(row).chain(content).collect()
    }
}

/// The template of a tool call that failed with no exit code, which groups it otherwise;
/// `message_template` runs only then.
fn template_without_exit_code(
    status: StepStatus,
    exit_code: Option<i32>,
    message_template: impl FnOnce() -> Option<Box<str>>,
) -> Option<Box<str>> {
    match (status, exit_code) {
        (StepStatus::Error, None) => message_template(),
        _ => None,
    }
}

pub(super) const CONTENT_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    // A template keeps the message's words, which can name a file or a person.
    Column::content("message_template"),
    Column::secret("secrets"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::StepHeader;
    use crate::entity::fixtures::{assert_round_trip, header, id, time};
    use crate::entity::tool_call::tests::codex_tool_call_item_row;

    pub(crate) fn error_row() -> ErrorRow {
        ErrorRow {
            header: header(CoreTable::Error, "req-0"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            llm_call_id: None,
            class: Some("overloaded_error".parse().expect("valid class")),
            http_status: Some(529),
            api_error_code: Some("credit_balance_too_low".parse().expect("valid code")),
            error_fingerprint: Some(ErrorFingerprint::derive(
                CoreTable::Error,
                &HarnessKind::ClaudeCode,
                ErrorFacts {
                    class: None,
                    api_error_code: None,
                    http_status: Some(529),
                    exit_code: None,
                    message_template: None,
                },
            )),
            provider: Some("anthropic".parse().expect("valid provider")),
            is_retryable: Some(true),
            requested_speed: Some(Speed::Fast),
            is_cost_unknown: false,
            claude_code_agent_id: None,
            source_offset: Some(2048),
        }
    }

    #[test]
    fn error_round_trip() {
        assert_round_trip(CoreTable::Error, &error_row());
    }

    /// A try's error in `s-1`, with an attribute only the failure row carries.
    fn try_error() -> ErrorRow {
        let mut header = header(CoreTable::Error, "req-0");
        header
            .attributes
            .insert("codex.status".to_owned(), "failed".to_owned());
        ErrorRow {
            header,
            session_id: id("s-1"),
            turn_id: None,
            llm_call_id: None,
            class: None,
            http_status: None,
            api_error_code: None,
            error_fingerprint: None,
            provider: None,
            is_retryable: None,
            requested_speed: None,
            is_cost_unknown: false,
            claude_code_agent_id: None,
            source_offset: None,
        }
    }

    /// A tool call's end in `s-1`.
    fn end(status: StepStatus, exit_code: Option<i32>) -> ToolCallEndRow {
        ToolCallEndRow {
            header: header(CoreTable::ToolCallEnd, "toolu_1"),
            session_id: id("s-1"),
            turn_id: None,
            end_time: time(1),
            status,
            result_size_bytes: None,
            spawned_session_id: None,
            spawned_agent_type: None,
            exit_code,
            error_fingerprint: None,
        }
    }

    /// A `Stop` hook's run in `s-1`.
    fn run(status: StepStatus, exit_code: Option<i32>) -> HookRunRow {
        HookRunRow {
            header: header(CoreTable::HookRun, "u-1"),
            step: StepHeader {
                session_id: id("s-1"),
                root_session_id: None,
                turn_id: None,
                parent_event_id: None,
                start_time: time(1),
                end_time: Some(time(1)),
                status,
                trace_id: None,
                span_id: None,
            },
            event: "Stop".parse().expect("a valid hook event"),
            command: None,
            exit_code,
            duration_ms: None,
            error_fingerprint: None,
        }
    }

    #[test]
    fn fallible_rows_carry_a_fingerprint_only_when_final_and_a_template_where_it_groups() {
        let harness = HarnessKind::ClaudeCode;
        let template = "Failed after <num> tries";
        let error = try_error();
        let item = |exit_code| CodexToolCallItemRow {
            exit_code,
            ..codex_tool_call_item_row()
        };
        // (row, its expected fingerprint, whether it keeps the template)
        let kept = Some(template);
        let cases = [
            (
                FallibleRow::Error(error.clone()),
                Some(error.fingerprint(&harness, kept)),
                true,
            ),
            // A try's error carries no fingerprint, even one its caller set.
            (
                FallibleRow::InterimError(ErrorRow {
                    error_fingerprint: Some(error.fingerprint(&harness, kept)),
                    ..error
                }),
                None,
                true,
            ),
            (
                FallibleRow::ToolCallEnd(end(StepStatus::Error, None)),
                end(StepStatus::Error, None).fingerprint(&harness, kept),
                true,
            ),
            // An exit code groups the failure, so its message isn't read.
            (
                FallibleRow::ToolCallEnd(end(StepStatus::Error, Some(1))),
                end(StepStatus::Error, Some(1)).fingerprint(&harness, None),
                false,
            ),
            (
                FallibleRow::ToolCallEnd(end(StepStatus::Denied, None)),
                None,
                false,
            ),
            (
                FallibleRow::ToolCallEnd(end(StepStatus::Ok, None)),
                None,
                false,
            ),
            (
                FallibleRow::CodexToolCallItem(item(None)),
                item(None).fingerprint(&harness, kept),
                true,
            ),
            (
                FallibleRow::CodexToolCallItem(item(Some(2))),
                item(Some(2)).fingerprint(&harness, None),
                false,
            ),
            // An inner command's facet holds no status: its end records the failure.
            (
                FallibleRow::CodexToolCallItem(CodexToolCallItemRow {
                    status: None,
                    ..item(None)
                }),
                None,
                false,
            ),
            (
                FallibleRow::HookRun(run(StepStatus::Error, Some(2))),
                run(StepStatus::Error, Some(2)).fingerprint(&harness, kept),
                true,
            ),
            (
                FallibleRow::HookRun(run(StepStatus::Cancelled, None)),
                None,
                true,
            ),
        ];
        for (fallible, fingerprint, keeps_template) in cases {
            let case = format!("{fallible:?}");
            let rows = fallible.rows(&harness, || Some(template.into()));
            let (failure_header, failure_fingerprint) = match rows.first() {
                Some(CoreRow::Error(row)) => (&row.header, row.error_fingerprint),
                Some(CoreRow::ToolCallEnd(row)) => (&row.header, row.error_fingerprint),
                Some(CoreRow::CodexToolCallItem(row)) => (&row.header, row.error_fingerprint),
                Some(CoreRow::HookRun(row)) => (&row.header, row.error_fingerprint),
                other => panic!("a failure row first, got {other:?}"),
            };
            assert_eq!(failure_fingerprint, fingerprint, "{case}");
            let expected_content = keeps_template.then(|| ContentErrorRow {
                header: RowHeader {
                    attributes: BTreeMap::new(),
                    ..failure_header.clone()
                },
                session_id: id("s-1"),
                message_template: template.into(),
                secrets: Box::default(),
            });
            let content = match &rows[1..] {
                [] => None,
                [CoreRow::ContentErrors(content)] => Some((**content).clone()),
                other => panic!("at most a content row after the failure, got {other:?}"),
            };
            assert_eq!(content, expected_content, "{case}");
        }
    }

    #[test]
    fn a_core_error_fingerprint_reads_its_own_columns() {
        let class: ErrorClass = "rate_limit".parse().expect("valid class");
        let code: ApiErrorCode = "too_many".parse().expect("valid code");
        let row = ErrorRow {
            header: header(CoreTable::Error, "req-0"),
            session_id: id("s-1"),
            turn_id: None,
            llm_call_id: None,
            class: Some(class.clone()),
            http_status: Some(429),
            api_error_code: Some(code.clone()),
            error_fingerprint: None,
            provider: None,
            is_retryable: None,
            requested_speed: None,
            is_cost_unknown: false,
            claude_code_agent_id: None,
            source_offset: None,
        };
        let harness = HarnessKind::ClaudeCode;
        assert_eq!(
            row.fingerprint(&harness, Some("<num>")),
            ErrorFingerprint::derive(
                CoreTable::Error,
                &harness,
                ErrorFacts {
                    class: Some(&class),
                    api_error_code: Some(&code),
                    http_status: Some(429),
                    exit_code: None,
                    message_template: Some("<num>"),
                },
            )
        );
        let other_status = ErrorRow {
            http_status: Some(529),
            ..row.clone()
        };
        assert_ne!(
            row.fingerprint(&harness, None),
            other_status.fingerprint(&harness, None)
        );
    }

    pub(crate) fn content_error_row() -> ContentErrorRow {
        ContentErrorRow {
            header: header(CoreTable::Error, "req-0"),
            session_id: id("s-1"),
            message_template: "cat: <path>: No such file or directory".into(),
            secrets: Box::default(),
        }
    }

    #[test]
    fn content_error_round_trip() {
        assert_round_trip(CoreTable::ContentErrors, &content_error_row());
    }

    #[test]
    fn an_api_error_code_is_a_lowercase_code() {
        for code in ["credit_balance_too_low", "a", "x9"] {
            assert!(code.parse::<ApiErrorCode>().is_ok(), "{code}");
        }
        let long = "a".repeat(65);
        for text in [
            "",
            "Credit",
            "9lives",
            "two words",
            "dash-ed",
            long.as_str(),
        ] {
            assert!(text.parse::<ApiErrorCode>().is_err(), "{text}");
        }
    }

    #[test]
    fn a_fingerprint_changes_with_each_fact_and_with_its_table_and_harness() {
        let class: ErrorClass = "rate_limit".parse().expect("valid class");
        let code: ApiErrorCode = "too_many".parse().expect("valid code");
        let facts = ErrorFacts {
            class: Some(&class),
            api_error_code: Some(&code),
            http_status: Some(429),
            exit_code: None,
            message_template: None,
        };
        let base = ErrorFingerprint::derive(CoreTable::Error, &HarnessKind::ClaudeCode, facts);
        assert_eq!(
            base,
            ErrorFingerprint::derive(CoreTable::Error, &HarnessKind::ClaudeCode, facts)
        );
        let others = [
            ErrorFingerprint::derive(CoreTable::HookRun, &HarnessKind::ClaudeCode, facts),
            ErrorFingerprint::derive(CoreTable::Error, &HarnessKind::Codex, facts),
            ErrorFingerprint::derive(
                CoreTable::Error,
                &HarnessKind::ClaudeCode,
                ErrorFacts {
                    http_status: Some(529),
                    ..facts
                },
            ),
            ErrorFingerprint::derive(
                CoreTable::Error,
                &HarnessKind::ClaudeCode,
                ErrorFacts {
                    message_template: Some("<num>"),
                    ..facts
                },
            ),
            // A fact in another part's place hashes apart.
            ErrorFingerprint::derive(
                CoreTable::Error,
                &HarnessKind::ClaudeCode,
                ErrorFacts {
                    http_status: None,
                    exit_code: Some(429),
                    ..facts
                },
            ),
        ];
        for other in others {
            assert_ne!(base, other);
        }
        // The fingerprint's bits are fixed: a rerun after an upgrade must group with stored rows.
        // The second value sets all seven parts, so it also fixes their order and encoding.
        assert_eq!(base.0, 1_893_021_588_742_135);
        let every_part = ErrorFingerprint::derive(
            CoreTable::ToolCallEnd,
            &HarnessKind::Codex,
            ErrorFacts {
                exit_code: Some(2),
                message_template: Some("<num>"),
                ..facts
            },
        );
        assert_eq!(every_part.0, 8_308_311_161_915_128);
    }

    #[test]
    fn a_fingerprint_is_an_exact_json_number() {
        let exact_max = 1_u64 << 53;
        for harness in [HarnessKind::ClaudeCode, HarnessKind::Codex] {
            for template in ["", "<num>", "cat: <path>: No such file or directory"] {
                for exit_code in [None, Some(1), Some(-1)] {
                    let facts = ErrorFacts {
                        class: None,
                        api_error_code: None,
                        http_status: None,
                        exit_code,
                        message_template: Some(template),
                    };
                    let fingerprint =
                        ErrorFingerprint::derive(CoreTable::ToolCallEnd, &harness, facts);
                    assert!(fingerprint.0 < exact_max, "{fingerprint:?}");
                }
            }
        }
    }
}
