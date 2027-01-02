//! tools' endpoints beside its metrics: the error groups of a range, by tool and program
//! (`GET /tools/error-groups`).

#[cfg(test)]
mod stored_tests;

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, Utc};
use scry_feature_tools::{self as tools, ErrorGroupRow, FailureKind, ProbeCount};
use scry_query::TimeRange;
use scry_schema::SessionId;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::sessions::tool_content::ToolFacts;
use super::{ListRange, Params, RangeParams};
use crate::caller::Caller;
use crate::{App, Problem};

/// One error group over the range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ErrorGroup {
    /// A stable id of the group's key, unique in the list.
    pub(crate) id: String,
    /// A short title, such as `rg exited 1` or `Claude Code blocked sleep polling`.
    pub(crate) title: String,
    /// The fingerprint of its latest failure: the first 53 bits of a hash over its facts and
    /// message template. The tool and program split a fingerprint, and a refusal's group holds
    /// many.
    pub(crate) fingerprint: u64,
    /// What its failures are, with the facts their kind has.
    pub(crate) failure: ErrorGroupFailure,
    /// The harness, such as `claude-code`.
    pub(crate) harness: String,
    /// The template of the failures' message; null when they carry none.
    #[schema(required = true)]
    pub(crate) message_template: Option<String>,
    /// How many failures it holds in the range.
    pub(crate) failure_count: u64,
    /// How many sessions they happened in.
    pub(crate) session_count: u64,
    /// The most of them in one session.
    pub(crate) max_in_session: u64,
    /// The first failure's time in the range.
    pub(crate) first_seen_at: DateTime<Utc>,
    /// The latest failure's time in the range.
    pub(crate) last_seen_at: DateTime<Utc>,
    /// The latest failure, at `last_seen_at`, whose tool facts belong to this same session and
    /// event.
    pub(crate) representative: FailureOccurrence,
    /// The tool of the representative occurrence; null when it has none, as for a request or
    /// hook failure.
    #[schema(required = true)]
    pub(crate) representative_tool: Option<ToolFacts>,
}

/// One failure, located by its session and event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct FailureOccurrence {
    /// The session it happened in.
    pub(crate) session_id: String,
    /// The event that recorded it.
    pub(crate) event_id: String,
}

/// A harness rule that refuses tool calls for a policy reason, whose refusals form one group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) enum RefusalRule {
    /// Claude Code refused a `sleep` the agent should wait on with Monitor instead.
    #[serde(rename = "claude_code.sleep_blocker")]
    SleepBlocker,
    /// Claude Code refused a command that could leave the session's or agent's worktree.
    #[serde(rename = "claude_code.worktree_isolation")]
    WorktreeIsolation,
    /// Claude Code's Read refused a file over its token or size limit.
    #[serde(rename = "claude_code.read_size_limit")]
    ReadSizeLimit,
}

impl From<tools::RefusalRule> for RefusalRule {
    fn from(rule: tools::RefusalRule) -> Self {
        match rule {
            tools::RefusalRule::SleepBlocker => Self::SleepBlocker,
            tools::RefusalRule::WorktreeIsolation => Self::WorktreeIsolation,
            tools::RefusalRule::ReadSizeLimit => Self::ReadSizeLimit,
        }
    }
}

/// What an error group's failures are, with the facts that key them for their kind; `kind`
/// names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ErrorGroupFailure {
    /// A model request or turn that failed for good.
    Request {
        /// Its error class; null when the harness named none.
        #[schema(required = true)]
        class: Option<String>,
        /// Its HTTP status; null when none.
        #[schema(required = true)]
        http_status: Option<u16>,
        /// Its API error code, finer than its class; null when none.
        #[schema(required = true)]
        api_error_code: Option<String>,
    },
    /// A tool call that ended in error.
    ToolCall {
        /// The tool, by the name tool semantics gives it; a refusal group's latest; null when
        /// its call has no row.
        #[schema(required = true)]
        tool: Option<String>,
        /// The call's exit code; null when none.
        #[schema(required = true)]
        exit_code: Option<i32>,
        /// The program of a shell call's first stage that isn't plumbing (`cd`, `tail`, `jq`
        /// and the like), else of its last known stage; null for another call or a refusal.
        #[schema(required = true)]
        program: Option<String>,
        /// That stage's subcommand, such as `push` of `git push`; null when none.
        #[schema(required = true)]
        subcommand: Option<String>,
        /// The harness rule that refused the calls; null when the group isn't a refusal's.
        #[schema(required = true)]
        refusal_rule: Option<RefusalRule>,
    },
    /// A hook run that failed.
    HookRun {
        /// The hook's event; null when none.
        #[schema(required = true)]
        hook_event: Option<String>,
        /// The run's exit code; null when none.
        #[schema(required = true)]
        exit_code: Option<i32>,
    },
}

impl From<ErrorGroupRow> for ErrorGroup {
    fn from(row: ErrorGroupRow) -> Self {
        let title = row.title();
        let ErrorGroupRow {
            id,
            is_probe: _,
            fingerprint,
            kind,
            harness,
            class,
            http_status,
            api_error_code,
            exit_code,
            tool,
            program,
            subcommand,
            refusal_rule,
            tool_kind,
            tool_category,
            hook_event,
            message_template,
            failure_count,
            session_count,
            max_in_session,
            first_seen_at,
            last_seen_at,
            representative_session_id,
            representative_event_id,
        } = row;
        let representative_tool = tool.clone().zip(tool_kind).map(|(name, kind)| ToolFacts {
            name,
            tool_kind: kind.into(),
            category: tool_category.map(Into::into),
        });
        let failure = match kind {
            FailureKind::Request => ErrorGroupFailure::Request {
                class,
                http_status,
                api_error_code,
            },
            FailureKind::ToolCall => ErrorGroupFailure::ToolCall {
                tool,
                exit_code,
                program,
                subcommand,
                refusal_rule: refusal_rule.map(Into::into),
            },
            FailureKind::HookRun => ErrorGroupFailure::HookRun {
                hook_event,
                exit_code,
            },
        };
        Self {
            id,
            title,
            fingerprint,
            failure,
            harness: harness.to_string(),
            message_template,
            failure_count,
            session_count,
            max_in_session,
            first_seen_at,
            last_seen_at,
            representative: FailureOccurrence {
                session_id: representative_session_id.to_string(),
                event_id: representative_event_id.to_string(),
            },
            representative_tool,
        }
    }
}

/// How many calls of one probe answered with its exit code, left out of the groups: a program
/// whose exit code 1 means "no match", "differ" or "false", run as a line's last stage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ProbeTotal {
    /// The program, such as `rg`.
    pub(crate) program: String,
    /// Its subcommand, such as `grep` of `git grep`; null when none.
    #[schema(required = true)]
    pub(crate) subcommand: Option<String>,
    /// The exit code that answered.
    pub(crate) exit_code: i32,
    /// How many calls answered with it in the range.
    pub(crate) failure_count: u64,
}

impl From<ProbeCount> for ProbeTotal {
    fn from(
        ProbeCount {
            program,
            subcommand,
            exit_code,
            failure_count,
        }: ProbeCount,
    ) -> Self {
        Self {
            program,
            subcommand,
            exit_code,
            failure_count,
        }
    }
}

// The cap and thresholds the docs state, which the OpenAPI document carries.
const _: () = assert!(
    tools::ERROR_GROUPS_MAX == 200
        && tools::ACTIONABLE_IN_SESSION_MIN == 3
        && tools::ACTIONABLE_SESSIONS_MIN == 5
);

/// The error groups of a range, and the probes left out of them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ErrorGroupList {
    /// At most 200, the most recently seen first.
    pub(crate) error_groups: Vec<ErrorGroup>,
    /// Whether the range holds more groups than the list.
    pub(crate) is_truncated: bool,
    /// The probes left out of the groups, one per program and subcommand, the most frequent
    /// first.
    pub(crate) probe_totals: Vec<ProbeTotal>,
}

/// Which error groups to list.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ErrorGroupsParams {
    /// Only the groups a person would act on: every request's and hook's, and a tool call's,
    /// not a refusal's, with 3 failures in one session or failures in 5 sessions. False when
    /// absent.
    #[serde(default)]
    pub(crate) actionable: bool,
}

/// Lists the range's failures grouped by fingerprint, tool and shell program: failed requests,
/// tool calls and hook runs, with each harness refusal rule as one group and probe exits counted
/// apart.
#[utoipa::path(
    get,
    path = "/api/v0/tools/error-groups",
    tag = "tools",
    params(RangeParams, ErrorGroupsParams),
    responses(
        (status = 200, description = "The error groups", body = ErrorGroupList),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn error_groups(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(ErrorGroupsParams { actionable }): Params<ErrorGroupsParams>,
    ListRange(range): ListRange,
) -> Result<Json<ErrorGroupList>, Problem> {
    Ok(Json(
        read_error_groups(&app, caller, range, actionable, None).await?,
    ))
}

/// Reads the error groups of `range`; only those a person would act on with `actionable`, and only
/// those of `sessions` when given.
pub(crate) async fn read_error_groups(
    app: &App,
    caller: Caller,
    range: TimeRange,
    actionable: bool,
    sessions: Option<&[SessionId]>,
) -> Result<ErrorGroupList, Problem> {
    // The groups carry their failures' message templates, which are content.
    app.content_reader_tenant(caller).await?;
    let rows = app
        .stores
        .clickhouse
        .fetch(&tools::error_groups(range, actionable, sessions))
        .await
        .map_err(Problem::internal)?;
    let tools::ErrorGroupList {
        groups,
        is_truncated,
        probe_counts,
    } = tools::ErrorGroupList::from_read(rows);
    Ok(ErrorGroupList {
        error_groups: groups.into_iter().map(ErrorGroup::from).collect(),
        is_truncated,
        probe_totals: probe_counts.into_iter().map(ProbeTotal::from).collect(),
    })
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use serde_json::json;

    use super::*;

    fn row(kind: FailureKind) -> ErrorGroupRow {
        ErrorGroupRow {
            id: "9".to_owned(),
            is_probe: false,
            fingerprint: 9,
            kind,
            harness: "claude-code".parse().expect("a harness"),
            // A request's, a tool call's and a hook's facts, which another kind never sends.
            class: Some("rate_limit".to_owned()),
            http_status: Some(429),
            api_error_code: None,
            exit_code: Some(2),
            tool: Some("Bash".to_owned()),
            program: Some("rg".to_owned()),
            subcommand: None,
            refusal_rule: None,
            tool_kind: Some(scry_schema::ToolKind::Builtin),
            tool_category: None,
            hook_event: Some("PreToolUse".to_owned()),
            message_template: None,
            failure_count: 4,
            session_count: 2,
            max_in_session: 3,
            first_seen_at: DateTime::UNIX_EPOCH,
            last_seen_at: DateTime::UNIX_EPOCH,
            representative_session_id: "0123456789abcdef0123456789abcdef"
                .parse()
                .expect("a session id"),
            representative_event_id: "0123456789abcdef0123456789abcdef"
                .parse()
                .expect("an event id"),
        }
    }

    #[test]
    fn an_error_group_carries_only_its_kinds_facts() {
        let group =
            serde_json::to_value(ErrorGroup::from(row(FailureKind::HookRun))).expect("serializes");
        assert_eq!(
            group["failure"],
            json!({ "kind": "hook_run", "hook_event": "PreToolUse", "exit_code": 2 })
        );
        assert_eq!(group.get("class"), None);
    }

    #[test]
    fn a_tool_call_group_carries_its_program_title_and_session_spread() {
        let group =
            serde_json::to_value(ErrorGroup::from(row(FailureKind::ToolCall))).expect("serializes");
        assert_eq!(
            group["failure"],
            json!({
                "kind": "tool_call", "tool": "Bash", "exit_code": 2, "program": "rg",
                "subcommand": null, "refusal_rule": null,
            })
        );
        assert_eq!(
            (
                &group["title"],
                &group["max_in_session"],
                &group["session_count"]
            ),
            (&json!("rg exited 2"), &json!(3), &json!(2))
        );
    }
}
