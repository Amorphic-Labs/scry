//! The tools feature: every tool, shell program, MCP server, skill, subagent type and hook, with
//! calls, failures by status and error type, p50 and p95 duration, permission waits and the spend
//! the harness attributes. Its metric definitions and SQL live here; the server's `features.rs`
//! collects them.
//!
//! Every dimension reads a stored column: a failure's class is its status, Claude Code's
//! `error_type` and its exit code as the normalizers wrote them. The error groups read those
//! failures grouped by tool and program.

mod error_groups;

use error_groups::lead_stage_index_sql;
pub use error_groups::{
    ACTIONABLE_IN_SESSION_MIN, ACTIONABLE_SESSIONS_MIN, ERROR_GROUPS_MAX, ErrorGroupList,
    ErrorGroupRow, FailureKind, PROBE_COMMANDS, ProbeCount, RefusalRule, error_groups,
};
use scry_query::{
    Aggregate, Dimension, EmptyBucket, HARNESS_SQL, MetricDef, MetricUnit, MetricValue, Percentile,
    TENANT_SQL, TenantCondition, dimension_column_sql, host_person_join_sql,
    stored_session_steps_sql, tenant_and_range_sql, ts_in_range_sql,
};
use scry_schema::{DataClass, SESSION_STEP_TABLE, ShellParseStatus, WaitKind};

/// The feature's metric definitions.
pub fn metrics() -> impl Iterator<Item = MetricDef> {
    [
        calls(),
        shell_runs(),
        waits(),
        hook_runs(),
        hook_events(),
        attributed_cost(),
        context(),
        context_cost(),
        shell_context(),
        shell_context_cost(),
    ]
    .into_iter()
}

/// The dimensions of the tools metrics. A query may group across each, so none is required but
/// the cost metrics' `billing_kind`.
mod dimension {
    use std::fmt::Display;

    use scry_query::{BillingKind, Dimension};
    use scry_schema::{DataClass, StepStatus, ToolKind};

    /// The text forms of `variants`, each in backticks, comma-separated.
    pub(super) fn listed(variants: &[impl Display]) -> String {
        variants
            .iter()
            .map(|variant| format!("`{variant}`"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The billing kind of the model calls the money is for; required, so the answer keeps each
    /// kind's money apart.
    pub(super) fn billing_kind() -> Dimension {
        Dimension {
            name: "billing_kind".parse().expect("a plain identifier"),
            description: format!(
                "Billing kind: {}. The answer keeps each kind's money apart; their sum is the \
                 total at API prices, not money spent.",
                listed(&BillingKind::ALL.map(BillingKind::as_str))
            )
            .into(),
            class: DataClass::Meta,
            is_required: true,
        }
    }

    pub(super) fn harness() -> Dimension {
        Dimension::optional("harness", "Record's harness.", DataClass::Meta)
    }

    pub(super) fn tool() -> Dimension {
        Dimension::optional("tool", "Harness-native tool name.", DataClass::Meta)
    }

    pub(super) fn kind() -> Dimension {
        Dimension::optional(
            "kind",
            &format!("Tool kind: {}.", listed(ToolKind::ALL)),
            DataClass::Meta,
        )
    }

    pub(super) fn mcp_server() -> Dimension {
        Dimension::optional("mcp_server", "MCP server, else null.", DataClass::Meta)
    }

    pub(super) fn status() -> Dimension {
        // Only a turn ends superseded.
        let call_statuses: Vec<_> = StepStatus::ALL
            .iter()
            .filter(|status| **status != StepStatus::Superseded)
            .collect();
        Dimension::optional(
            "status",
            &format!(
                "How the call ended, one of {}; `denied` means a permission check refused it, so \
                 it never ran.",
                listed(&call_statuses)
            ),
            DataClass::Meta,
        )
    }

    pub(super) fn exit_code() -> Dimension {
        Dimension::optional(
            "exit_code",
            "Reported exit code, else null.",
            DataClass::Meta,
        )
    }

    pub(super) fn person_id() -> Dimension {
        Dimension::optional(
            "person_id",
            "Host's person ID (`GET /api/v0/people`), else null.",
            DataClass::Meta,
        )
    }
}

/// The lead program of a shell call no stage of which names a program.
const UNPARSED_PROGRAM: &str = "unparsed";

const RECORD_COUNT: &str = "toFloat64(count())";
const FAILURE_COUNT: &str = "toFloat64(countIf(status = 'error'))";
/// Failures over the calls that ran and whose outcome is known: denied calls never ran, and an
/// unknown outcome is neither.
const FAILURE_RATE: &str =
    "countIf(status = 'error') / nullIf(countIf(status IN ('ok', 'error', 'cancelled')), 0)";

/// The percentiles most values read.
const P50_P95: [Percentile; 2] = [Percentile::P50, Percentile::P95];

/// The percentiles the tool table reads of a call's time.
const P50_P95_P99: [Percentile; 3] = [Percentile::P50, Percentile::P95, Percentile::P99];

/// The `percentiles` of the records' `duration_ms`, over the records that have one.
fn duration_quantiles<const N: usize>(
    percentiles: [Percentile; N],
    what: &str,
) -> [MetricValue; N] {
    quantiles(
        percentiles,
        "duration_ms",
        &format!("{what}, over the records with a known end"),
    )
}

/// The sum of the records' `duration_ms`, over the records that have one.
fn duration_total(what: &str) -> MetricValue {
    MetricValue::new(
        "duration_ms_total",
        &format!("The sum of the {what}, over the records with a known end."),
        MetricUnit::Milliseconds,
        "toFloat64(sum(ifNull(duration_ms, 0)))",
        Aggregate::Sum,
    )
}

/// The `percentiles` of the records' `column`, in milliseconds, over the records that have one.
fn quantiles<const N: usize>(
    percentiles: [Percentile; N],
    column: &str,
    what: &str,
) -> [MetricValue; N] {
    percentiles.map(|percentile| {
        MetricValue::percentile_ms(
            &format!("{column}_{percentile}"),
            &format!("{percentile} of {what}."),
            column,
            percentile,
        )
    })
}

/// The sessions with a step of kind `kind` in the query's range, as a subquery of their
/// `session_id`s, from their stored steps of any batch.
fn step_sessions_sql(kind: &str) -> String {
    format!(
        "(SELECT session_id FROM {SESSION_STEP_TABLE} \
          WHERE {tenant_and_range} AND kind = '{kind}')",
        tenant_and_range = tenant_and_range_sql(),
    )
}

/// The stored steps ([`stored_session_steps_sql`]) of kind `kind` of the sessions `sessions`
/// lists that meet `condition`, as a subquery.
fn session_steps_of_kind_sql(sessions: &str, kind: &str, condition: &str) -> String {
    format!(
        "(SELECT * FROM {steps} WHERE kind = '{kind}' AND {condition})",
        steps = stored_session_steps_sql(TenantCondition::Setting, sessions),
    )
}

/// One row per tool call in range, from its stored step, which holds its latest end, its latest
/// decision, its OTel facet, its Codex item facet and its spans: `tenant_id`, `ts`, `sample` (the
/// call), `session_id`, the dimensions of `tools.calls` (its `status` and `exit_code` by
/// `scry_query`'s shared rule, its `lead_program` by the error groups'), `duration_ms` (from its
/// start to its end, its latest end fact's end, else its own; null with neither or an end before
/// the start; a Claude Code call's includes the wait for a permission decision, which the
/// transcript's `tool_use` and `tool_result` lines bound), `result_size_bytes`, from a Claude
/// Code call's spans its `bash_command_class` and `permission_check_ms`, the time its permission
/// check took, and its stored `shell_stages`, `shell_parse_status`, `context_tokens` and
/// `context_costs`.
fn tool_call_records() -> String {
    // scry-query's `slow_thresholds_insert_sql`, which stores core's tool slow thresholds, copies
    // `duration_ms`' rule over the stored steps, so a change to the rule changes it too and bumps
    // its version.
    format!(
        "SELECT call.tenant_id AS tenant_id, call.ts AS ts, call.event_id AS sample, \
            call.session_id AS session_id, \
            {harness}, {tool}, {kind}, {category}, {mcp_server}, {skill}, {subagent_type}, {status}, \
            {error_type}, {exit_code}, {decision}, {decision_source}, {bash_command_class}, \
            {lead_program}, {person_id}, call.permission_check_ms AS permission_check_ms, \
            if(call.end IS NULL OR call.end < call.start, NULL, \
               toUInt64(dateDiff('millisecond', call.start, call.end))) AS duration_ms, \
            call.result_size_bytes AS result_size_bytes, call.shell_stages AS shell_stages, \
            call.shell_parse_status AS shell_parse_status, \
            call.context_tokens AS context_tokens, call.context_costs AS context_costs \
         FROM {calls} AS call \
         {host_person}",
        calls = session_steps_of_kind_sql(
            &step_sessions_sql("tool_call"),
            "tool_call",
            &ts_in_range_sql()
        ),
        harness = dimension_column_sql(HARNESS_SQL, "harness"),
        tool = dimension_column_sql("call.name", "tool"),
        kind = dimension_column_sql("call.tool_kind", "kind"),
        category = dimension_column_sql("call.category", "category"),
        mcp_server = dimension_column_sql("call.server", "mcp_server"),
        skill = dimension_column_sql("call.skill_name", "skill"),
        subagent_type = dimension_column_sql("call.subagent_type", "subagent_type"),
        status = dimension_column_sql("call.status", "status"),
        error_type = dimension_column_sql("call.error_type", "error_type"),
        exit_code = dimension_column_sql("call.exit_code", "exit_code"),
        decision = dimension_column_sql("call.permission_decision", "permission_decision"),
        decision_source = dimension_column_sql("call.decision_source", "decision_source"),
        bash_command_class = dimension_column_sql("call.bash_command_class", "bash_command_class"),
        lead_program = dimension_column_sql(
            &format!(
                "if(call.shell_parse_status IS NULL, NULL, \
                    ifNull(call.shell_stages[{lead_stage}].1, '{UNPARSED_PROGRAM}'))",
                lead_stage = lead_stage_index_sql("call.shell_stages"),
            ),
            "lead_program"
        ),
        person_id = dimension_column_sql("host_person_id", "person_id"),
        host_person = host_person_join_sql(TenantCondition::Setting, "call"),
    )
}

/// [`tool_call_records`] with each call's `execution_ms`: the tool's own run time, from its Codex
/// item's `duration_ms`, else its OTel facet's (Claude Code's `tool_result`, Codex's
/// `codex.tool_result`); null when neither reports one.
fn timed_tool_call_records() -> String {
    let of_sessions = format!(
        "{TENANT_SQL} AND session_id IN {sessions}",
        sessions = step_sessions_sql("tool_call"),
    );
    format!(
        "SELECT call.*, timing.execution_ms AS execution_ms FROM ({records}) AS call \
         LEFT JOIN (SELECT event_id, coalesce(anyIf(duration_ms, is_item), any(duration_ms)) \
                AS execution_ms \
            FROM (SELECT event_id, duration_ms, true AS is_item FROM core_codex_tool_call_item \
                    WHERE {of_sessions} \
                UNION ALL SELECT event_id, duration_ms, false FROM core_tool_call_otel \
                    WHERE {of_sessions}) \
            GROUP BY event_id) AS timing ON timing.event_id = call.sample",
        records = tool_call_records(),
    )
}

/// The dimensions of [`tool_call_records`], which `tools.calls` and `tools.context` group across.
fn call_dimensions() -> Vec<Dimension> {
    vec![
        dimension::harness(),
        dimension::tool(),
        dimension::kind(),
        Dimension::optional(
            "category",
            "Declared tool category; null if undeclared.",
            DataClass::Meta,
        ),
        dimension::mcp_server(),
        Dimension::optional(
            "skill",
            "Activated Claude Code `Skill` input `skill`, trimmed with one leading `/` and \
             `anthropic-skills:` removed (`pdf`, `plugin:skill`); null otherwise.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "subagent_type",
            "Run type: Claude Code result `agentType`, else requested `subagent_type` (Claude Code) \
             or `agent_type` (Codex); null when neither is known (unnamed default or unparsable input).",
            DataClass::Meta,
        ),
        dimension::status(),
        Dimension::optional(
            "error_type",
            "Claude Code failure class from `tool_result` (`ShellError`, `Error:ENOENT`); \
             null otherwise.",
            DataClass::Meta,
        ),
        dimension::exit_code(),
        Dimension::optional(
            "permission_decision",
            "Latest native decision: Claude Code `tool_decision` (`accept`, `reject`); Codex \
             declined inner command or configuration-approved call (`approved`, `denied`, \
             `abort`); null otherwise.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "decision_source",
            "Native decision source (`config`, `user_temporary`); null without a decision.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "bash_command_class",
            "Claude Code `claude_code.tool` command class (`vcs`, `file_search`); null otherwise.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "lead_program",
            &format!(
                "Shell call's lead program: its first stage's that isn't plumbing (`cd`, `tail`, \
                 `jq`), else its last known stage's; `{UNPARSED_PROGRAM}` when no stage names one; \
                 null for other calls. One per call, so a shell tool's programs sum to its calls."
            ),
            DataClass::Meta,
        ),
        dimension::person_id(),
    ]
}

/// `tools.calls`: tool calls, one record each; a Codex model-level call and each command inside
/// it are separate calls.
fn calls() -> MetricDef {
    let duration = "tool-call duration, including any wait for a permission decision";
    let [p50, p95, p99] = duration_quantiles(P50_P95_P99, duration);
    let [execution_p50, execution_p95, execution_p99] = quantiles(
        P50_P95_P99,
        "execution_ms",
        "the tool's own run time, without permission waits or hooks (Claude Code's and Codex's \
         OTel `duration_ms`, a Codex item's `duration`), over the calls that report one",
    );
    let [permission_p50, permission_p95] = quantiles(
        P50_P95,
        "permission_check_ms",
        "the time a Claude Code call's permission check took, by a rule, a hook or the person, \
         over the calls whose `claude_code.tool.blocked_on_user` span arrived",
    );
    MetricDef::new_meta(
        "tools.calls",
        "Tool calls, with their failures, permission denials, durations, run times and result sizes.",
        call_dimensions(),
        timed_tool_call_records(),
        vec![
            MetricValue::new(
                "call_count",
                "The count of calls.",
                MetricUnit::Count,
                RECORD_COUNT,
                Aggregate::Sum,
            ),
            MetricValue::new(
                "failure_count",
                "The count of calls with status `error`.",
                MetricUnit::Count,
                FAILURE_COUNT,
                Aggregate::Sum,
            ),
            MetricValue::new(
                "failure_rate",
                "Calls with status `error` over the calls that ran with a known outcome (`ok`, \
                 `error`, `cancelled`).",
                MetricUnit::Ratio,
                FAILURE_RATE,
                Aggregate::Statistic,
            ),
            MetricValue::new(
                "denied_count",
                "The count of calls a permission check refused (status `denied`).",
                MetricUnit::Count,
                "toFloat64(countIf(status = 'denied'))",
                Aggregate::Sum,
            ),
            p50,
            p95,
            p99,
            execution_p50,
            execution_p95,
            execution_p99,
            MetricValue::new(
                "result_bytes_p95",
                "p95 of the result's size in bytes, over the calls whose size is known: from the \
                 end, else from a Codex inner command's item.",
                MetricUnit::Count,
                "quantileExactInclusiveOrNull(0.95)(toFloat64(result_size_bytes))",
                Aggregate::Statistic,
            ),
            permission_p50,
            permission_p95,
            duration_total(duration),
        ],
    )
}

/// Each parsed stage of `calls`, with its enclosing call's facts; an unparsed call keeps one
/// record with no program. Cost records retain their separate billing kinds.
fn shell_records(calls: &str) -> String {
    format!(
        "SELECT call.*, {program}, {subcommand}, {parse_status} FROM ({calls}) AS call \
         LEFT ARRAY JOIN call.shell_stages AS stage WHERE call.shell_parse_status IS NOT NULL",
        program = dimension_column_sql("stage.program", "program"),
        subcommand = dimension_column_sql("stage.subcommand", "subcommand"),
        parse_status = dimension_column_sql("call.shell_parse_status", "parse_status"),
    )
}

/// The parsed program identity and its enclosing call's scope and outcome.
fn shell_dimensions() -> Vec<Dimension> {
    vec![
        dimension::harness(),
        dimension::tool(),
        Dimension::optional(
            "program",
            "Program file name without wrappers (`sudo`, `env`, `timeout`); null if unparsed \
             or not a plain name.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "subcommand",
            "Word after a program on the declared subcommand list (`git status`, `cargo test`).",
            DataClass::Meta,
        ),
        Dimension::optional(
            "parse_status",
            &format!(
                "How the command parsed, one of {}.",
                dimension::listed(ShellParseStatus::ALL)
            ),
            DataClass::Meta,
        ),
        dimension::status(),
        dimension::exit_code(),
        dimension::person_id(),
    ]
}

/// `tools.shell_runs`: one record per parsed simple command, with its enclosing call's outcome.
fn shell_runs() -> MetricDef {
    let [p50, p95] = duration_quantiles(P50_P95, "the duration of the shell calls");
    MetricDef::new_meta(
        "tools.shell_runs",
        "Program occurrences parsed from shell commands: one run per simple command, with its \
         enclosing call's outcome and duration. Parsed structure does not prove execution.",
        shell_dimensions(),
        shell_records(&tool_call_records()),
        vec![
            MetricValue::new(
                "run_count",
                "The count of parsed program occurrences: a repeated program counts twice.",
                MetricUnit::Count,
                RECORD_COUNT,
                Aggregate::Sum,
            ),
            // A call that runs two programs is one call in each group.
            MetricValue::new(
                "call_count",
                "The count of distinct shell calls.",
                MetricUnit::Count,
                "toFloat64(uniqExact(sample))",
                Aggregate::DistinctCount,
            ),
            MetricValue::new(
                "failure_count",
                "The count of runs whose call has status `error`.",
                MetricUnit::Count,
                FAILURE_COUNT,
                Aggregate::Sum,
            ),
            MetricValue::new(
                "failure_rate",
                "Runs whose call has status `error` over the runs of calls that ran with a \
                 known outcome.",
                MetricUnit::Ratio,
                FAILURE_RATE,
                Aggregate::Statistic,
            ),
            p50,
            p95,
        ],
    )
}

/// The `WITH` clause's scalar holding the sessions with a wait in the query's range.
const WAIT_SESSIONS: &str = "wait_sessions";

/// `tools.waits`: time the harness waited on a person, one record per wait, from its stored step,
/// which holds its parent tool call, its latest end and that end's decision, with the tool call it
/// waited for, read from that call's stored step.
fn waits() -> MetricDef {
    // Both step reads name the waits' sessions, twice each, so the sessions are a scalar, read
    // once. Each `IN` reads it back as a set: an `IN` over the array itself read more rows and took
    // three times the CPU over a week of waits.
    let wait_session_rows = format!("(SELECT arrayJoin({WAIT_SESSIONS}))");
    let records = format!(
        "WITH (SELECT groupUniqArray(session_id) FROM {wait_step_session_ids}) AS {WAIT_SESSIONS} \
         SELECT wait.tenant_id AS tenant_id, wait.ts AS ts, wait.event_id AS sample, \
            {harness}, {wait_kind}, {tool}, {kind}, {mcp_server}, {decision}, {decision_source}, \
            {person_id}, \
            if(wait.end IS NULL OR wait.end < wait.start, NULL, \
               toUInt64(dateDiff('millisecond', wait.start, wait.end))) AS wait_ms \
         FROM {waits} AS wait \
         LEFT JOIN (SELECT event_id, name, tool_kind, server FROM {calls}) AS call \
            ON call.event_id = wait.parent_id \
         {host_person}",
        wait_step_session_ids = step_sessions_sql("wait"),
        waits = session_steps_of_kind_sql(&wait_session_rows, "wait", &ts_in_range_sql()),
        calls = session_steps_of_kind_sql(&wait_session_rows, "tool_call", "true"),
        harness = dimension_column_sql(HARNESS_SQL, "harness"),
        wait_kind = dimension_column_sql("wait.wait_kind", "wait_kind"),
        tool = dimension_column_sql("call.name", "tool"),
        kind = dimension_column_sql("call.tool_kind", "kind"),
        mcp_server = dimension_column_sql("call.server", "mcp_server"),
        decision = dimension_column_sql("wait.permission_decision", "permission_decision"),
        decision_source = dimension_column_sql("wait.decision_source", "decision_source"),
        person_id = dimension_column_sql("host_person_id", "person_id"),
        host_person = host_person_join_sql(TenantCondition::Setting, "wait"),
    );
    MetricDef::new_meta(
        "tools.waits",
        "Waits on a person: permission prompts and questions, with the tool call each waited for.",
        vec![
            dimension::harness(),
            Dimension::optional(
                "wait_kind",
                &format!(
                    "What the person was waited on for, one of {}.",
                    dimension::listed(WaitKind::ALL)
                ),
                DataClass::Meta,
            ),
            dimension::tool(),
            dimension::kind(),
            dimension::mcp_server(),
            Dimension::optional(
                "permission_decision",
                "The decision that ended the wait, as the harness spells it.",
                DataClass::Meta,
            ),
            Dimension::optional(
                "decision_source",
                "Who made the decision, as the harness spells it.",
                DataClass::Meta,
            ),
            dimension::person_id(),
        ],
        records,
        vec![
            MetricValue::new(
                "wait_count",
                "The count of waits.",
                MetricUnit::Count,
                RECORD_COUNT,
                Aggregate::Sum,
            ),
            MetricValue::new(
                "wait_ms",
                "The total time waited, over the waits that ended.",
                MetricUnit::Milliseconds,
                "toFloat64(sum(ifNull(wait_ms, 0)))",
                Aggregate::Sum,
            ),
            MetricValue::percentile_ms(
                "wait_ms_p95",
                "p95 of the time waited, over the waits that ended.",
                "wait_ms",
                Percentile::P95,
            ),
        ],
    )
}

/// `tools.hook_runs`: runs of hook commands, one record each.
fn hook_runs() -> MetricDef {
    let tenant_and_range = tenant_and_range_sql();
    let run_time = "hook's run time";
    let [p50, p95] = duration_quantiles(P50_P95, run_time);
    let records = format!(
        "SELECT run.tenant_id AS tenant_id, run.ts AS ts, run.event_id AS sample, \
            {harness}, {event}, {command}, {status}, {exit_code}, {person_id}, \
            run.duration_ms AS duration_ms \
         FROM (SELECT tenant_id, event_id, ts, host, stream, event, command, status, exit_code, \
                duration_ms FROM core_hook_run WHERE {tenant_and_range}) AS run \
         {host_person}",
        harness = dimension_column_sql(HARNESS_SQL, "harness"),
        event = dimension_column_sql("run.event", "event"),
        command = dimension_column_sql("run.command", "command"),
        status = dimension_column_sql("run.status", "status"),
        exit_code = dimension_column_sql("run.exit_code", "exit_code"),
        person_id = dimension_column_sql("host_person_id", "person_id"),
        host_person = host_person_join_sql(TenantCondition::Setting, "run"),
    );
    MetricDef::new_meta(
        "tools.hook_runs",
        "Runs of hook commands, with their failures and run times.",
        vec![
            dimension::harness(),
            Dimension::optional(
                "event",
                "The hook event, as the harness names it (`PreToolUse`).",
                DataClass::Meta,
            ),
            Dimension::optional(
                "command",
                "The command the hook ran, when the record names it.",
                DataClass::Identity,
            ),
            dimension::status(),
            dimension::exit_code(),
            dimension::person_id(),
        ],
        records,
        vec![
            MetricValue::new(
                "run_count",
                "The count of runs.",
                MetricUnit::Count,
                RECORD_COUNT,
                Aggregate::Sum,
            ),
            MetricValue::new(
                "failure_count",
                "The count of runs with status `error`.",
                MetricUnit::Count,
                FAILURE_COUNT,
                Aggregate::Sum,
            ),
            MetricValue::new(
                "failure_rate",
                "Runs with status `error` over the runs with a known outcome.",
                MetricUnit::Ratio,
                FAILURE_RATE,
                Aggregate::Statistic,
            ),
            p50,
            p95,
            duration_total(run_time),
        ],
    )
}

/// `tools.hook_events`: Claude Code hook events fired, one record each, every hook command the
/// event's matchers selected run together.
fn hook_events() -> MetricDef {
    let [p50, p95] = quantiles(
        P50_P95,
        "duration_ms",
        "the time the event's hooks took together, from the first start to the last finish",
    );
    let tenant_and_range = tenant_and_range_sql();
    let records = format!(
        "SELECT run.tenant_id AS tenant_id, run.ts AS ts, run.event_id AS sample, \
            {harness}, {event}, {match_query}, {person_id}, run.duration_ms AS duration_ms, \
            run.hook_count AS hook_count, run.blocking_count AS blocking_count, \
            run.non_blocking_error_count AS non_blocking_error_count, \
            run.cancelled_count AS cancelled_count \
         FROM (SELECT tenant_id, event_id, ts, host, stream, event, match_query, duration_ms, \
                hook_count, blocking_count, non_blocking_error_count, cancelled_count \
               FROM core_claude_code_hook_event_run WHERE {tenant_and_range}) AS run \
         {host_person}",
        harness = dimension_column_sql(HARNESS_SQL, "harness"),
        event = dimension_column_sql("run.event", "event"),
        match_query = dimension_column_sql("run.match_query", "match_query"),
        person_id = dimension_column_sql("host_person_id", "person_id"),
        host_person = host_person_join_sql(TenantCondition::Setting, "run"),
    );
    // Each sum takes its column's name.
    let sum = |column: &str, description: &str| {
        MetricValue::new(
            column,
            description,
            MetricUnit::Count,
            &format!("toFloat64(sum(ifNull({column}, 0)))"),
            Aggregate::Sum,
        )
    };
    MetricDef::new_meta(
        "tools.hook_events",
        "Hook events fired, with how many hook commands each ran, how they ended and how long \
         they took. Claude Code reports them; Codex doesn't.",
        vec![
            dimension::harness(),
            Dimension::optional(
                "event",
                "The hook event, as the harness names it (`PostToolUse`).",
                DataClass::Meta,
            ),
            Dimension::optional(
                "match_query",
                "What the event's matchers were checked against: the tool of a tool event \
                 (`Bash`), the agent type of `SubagentStart`, the source of `SessionStart`; null \
                 for an event without one.",
                DataClass::Meta,
            ),
            dimension::person_id(),
        ],
        records,
        vec![
            MetricValue::new(
                "event_count",
                "The count of events fired.",
                MetricUnit::Count,
                RECORD_COUNT,
                Aggregate::Sum,
            ),
            sum("hook_count", "The hook commands the events ran."),
            sum(
                "blocking_count",
                "The hook commands that blocked the action.",
            ),
            sum(
                "non_blocking_error_count",
                "The hook commands that failed without blocking.",
            ),
            sum(
                "cancelled_count",
                "The hook commands cancelled, by a timeout or an abort.",
            ),
            p50,
            p95,
        ],
    )
}

/// One record per usage line of a call Claude Code attributes to a named tool or capability.
fn attributed_records() -> String {
    let tenant_and_range = tenant_and_range_sql();
    // The calls the priced lines hold: the transcript's, and Claude Code's that only OTel saw.
    let in_range = format!(
        "(SELECT event_id FROM core_llm_call WHERE {tenant_and_range} \
          UNION ALL SELECT event_id FROM core_llm_call_otel WHERE {tenant_and_range})"
    );
    // The transcript names a call's subagent type on its own, so a call may have no OTel facet.
    format!(
        "SELECT line.tenant_id AS tenant_id, line.ts AS ts, line.llm_call_id AS sample, \
            {billing_kind}, {harness}, {model}, {skill}, {mcp_server}, {mcp_tool}, \
            {subagent_type}, {plugin}, {person_id}, line.cost_estimated_nano_usd AS cost \
         FROM llm_usage_lines AS line \
         LEFT JOIN (SELECT event_id, any(claude_code_skill_name) AS skill, \
                any(claude_code_mcp_server_name) AS mcp_server, \
                any(claude_code_mcp_tool_name) AS mcp_tool, \
                any(claude_code_agent_name) AS agent, any(claude_code_plugin_name) AS plugin \
               FROM core_llm_call_otel WHERE {TENANT_SQL} \
               AND event_id IN {in_range} GROUP BY event_id) AS facet \
            ON facet.event_id = line.llm_call_id \
         LEFT JOIN (SELECT event_id, claude_code_agent_name FROM core_llm_call \
               WHERE {tenant_and_range}) AS call ON call.event_id = line.llm_call_id \
         WHERE coalesce(facet.skill, facet.mcp_server, facet.mcp_tool, facet.agent, \
            facet.plugin, call.claude_code_agent_name) IS NOT NULL",
        billing_kind = dimension_column_sql("line.billing_kind", "billing_kind"),
        harness = dimension_column_sql("line.harness", "harness"),
        model = dimension_column_sql("line.line_model", "model"),
        skill = dimension_column_sql("facet.skill", "skill"),
        mcp_server = dimension_column_sql("facet.mcp_server", "mcp_server"),
        mcp_tool = dimension_column_sql("facet.mcp_tool", "mcp_tool"),
        subagent_type = dimension_column_sql(
            "coalesce(call.claude_code_agent_name, facet.agent)",
            "subagent_type"
        ),
        plugin = dimension_column_sql("facet.plugin", "plugin"),
        person_id = dimension_column_sql("line.person_id", "person_id"),
    )
}

/// `tools.attributed_cost`: the known-priced subtotal and usage-line price coverage of the
/// model calls Claude Code attributes to a skill, MCP tool, subagent or plugin.
fn attributed_cost() -> MetricDef {
    MetricDef::new_meta(
        "tools.attributed_cost",
        "Estimated cost of the model calls the harness attributes to a skill, MCP tool, subagent \
         or plugin, per billing kind. Claude Code attributes them; Codex doesn't.",
        vec![
            dimension::billing_kind(),
            dimension::harness(),
            Dimension::optional(
                "model",
                "The model that served the tokens.",
                DataClass::Meta,
            ),
            Dimension::optional("skill", "The skill the call came from.", DataClass::Meta),
            Dimension::optional(
                "mcp_server",
                "The MCP server whose tool the call came from.",
                DataClass::Meta,
            ),
            Dimension::optional(
                "mcp_tool",
                "The MCP tool the call came from.",
                DataClass::Meta,
            ),
            Dimension::optional(
                "subagent_type",
                "The subagent type the call ran in (Claude Code's `agent.name`).",
                DataClass::Meta,
            ),
            Dimension::optional("plugin", "The plugin the call came from.", DataClass::Meta),
            Dimension::optional(
                "person_id",
                "Whose usage it is, as the person's id, which `GET /api/v0/people` names: the \
                 person of the `scry.person` the record's sender named, else, unless its account \
                 is shared, its account's person, else its email's, else its host's; null when no \
                 identity names one.",
                DataClass::Meta,
            ),
        ],
        attributed_records(),
        vec![
            MetricValue::new(
                "cost_estimated",
                "The sum of the lines' estimated cost; a line with no price in force adds nothing.",
                MetricUnit::NanoUsd,
                "toFloat64(sum(ifNull(cost, 0)))",
                Aggregate::Sum,
            ),
            // A call whose iterations ran on two models is one call under each.
            MetricValue::new(
                "llm_call_count",
                "The count of distinct model calls.",
                MetricUnit::Count,
                "toFloat64(uniqExact(sample))",
                Aggregate::DistinctCount,
            ),
            // line_count repeats the call's total on each line; count the priced records themselves.
            MetricValue::new(
                "priced_line_count",
                "Attributed usage lines with prices, including zero; multi-iteration calls \
                 can add multiple lines.",
                MetricUnit::Count,
                "toFloat64(countIf(cost IS NOT NULL))",
                Aggregate::Sum,
            ),
            MetricValue::new(
                "unpriced_line_count",
                "Attributed usage lines without prices, excluded from cost_estimated; a positive \
                 count marks a partial priced subtotal.",
                MetricUnit::Count,
                "toFloat64(countIf(cost IS NULL))",
                Aggregate::Sum,
            ),
        ],
    )
}

/// `tools.context`: tool calls, one record each, with the context tokens each one's result added
/// to the model call that read it first, which the stored step holds. A call counts at its own
/// time, with the tokens its result added whenever the next model call came.
fn context() -> MetricDef {
    MetricDef::new_meta(
        "tools.context",
        "Result-context tokens from the growth of each reading model call's prompt.",
        call_dimensions(),
        tool_call_records(),
        vec![
            MetricValue::new(
                "context_tokens",
                "Result tokens added to the next model prompt; unmeasured calls add zero.",
                MetricUnit::Tokens,
                "toFloat64(sum(ifNull(context_tokens, 0)))",
                Aggregate::Sum,
            ),
            MetricValue::new(
                "measured_call_count",
                "Calls with result size whose next model matches the prior model and has a \
                 prompt at least as large as the prior prompt plus output.",
                MetricUnit::Count,
                "toFloat64(countIf(context_tokens IS NOT NULL))",
                Aggregate::Sum,
            ),
        ],
    )
}

/// `tools.context_cost`: tool calls whose result has a measure, one record per billing kind of
/// the model calls that read it, with what its tokens cost them, unrounded, as its stored step
/// holds them: null when a call of the record's billing kind that read the result has no price. A
/// measured call with no stored costs is unpriced, with unknown billing kind. A call counts at its
/// own time, with its result's whole cost. Its arguments' output tokens aren't in it: no column a
/// feature reads holds their size.
fn context_cost_records() -> String {
    format!(
        "SELECT call.* EXCEPT (context_costs), {billing_kind}, billed.2 AS cost \
         FROM ({calls}) AS call \
         LEFT ARRAY JOIN call.context_costs AS billed WHERE call.context_tokens IS NOT NULL",
        billing_kind = dimension_column_sql(
            "if(empty(call.context_costs), 'unknown', billed.1)",
            "billing_kind"
        ),
        calls = tool_call_records(),
    )
}

/// `tools.context_cost`: measured enclosing-call result cost, split by its readers' billing kinds.
fn context_cost() -> MetricDef {
    let mut dimensions = vec![dimension::billing_kind()];
    dimensions.extend(call_dimensions());
    MetricDef::new_meta(
        "tools.context_cost",
        "Estimated result-context cost at each reading model's rate: new context on the first \
         read, carried context on later reads, until context shrinks. Excludes argument-output tokens.",
        dimensions,
        context_cost_records(),
        vec![
            MetricValue::new(
                "cost_estimated",
                "Priced result-context subtotal; unpriced calls add zero.",
                MetricUnit::NanoUsd,
                "toFloat64(sum(ifNull(cost, 0)))",
                Aggregate::Sum,
            ),
            MetricValue::new(
                "unpriced_call_count",
                "Calls whose result was read without a price in this billing kind.",
                MetricUnit::Count,
                "toFloat64(countIf(cost IS NULL))",
                Aggregate::Sum,
            ),
            MetricValue::new(
                "measured_call_count",
                "Distinct calls with measured results per billing kind; empty stored costs use \
                 unknown billing.",
                MetricUnit::Count,
                "toFloat64(uniqExact(sample))",
                Aggregate::DistinctCount,
            ),
        ],
    )
}

/// Shared result-context tokens of distinct enclosing calls containing each parsed program.
fn shell_context() -> MetricDef {
    MetricDef::new_meta(
        "tools.shell_context",
        "Shared measured result-context tokens per parsed program, deduplicated by enclosing \
         call at its own time. Program groups overlap; parsed structure proves neither execution \
         nor exclusive output attribution.",
        shell_dimensions(),
        shell_records(&tool_call_records()),
        vec![
            // Deduplicate inside the requested group, including when it drops the subcommand or program.
            MetricValue {
                name: "context_tokens".parse().expect("a plain identifier"),
                description: "Distinct enclosing calls' measured result tokens; unmeasured add \
                    zero. Overlapping program groups must not be summed."
                    .into(),
                unit: MetricUnit::Tokens,
                sql: "toFloat64(arraySum(arrayMap(call -> call.2, \
                    groupUniqArray((sample, ifNull(context_tokens, 0))))))"
                    .into(),
                is_additive: false,
                empty_bucket: EmptyBucket::Zero,
            },
            MetricValue::new(
                "measured_call_count",
                "Distinct enclosing calls with measured results; zero means no measure, \
                 not a measured zero-token result.",
                MetricUnit::Count,
                "toFloat64(uniqExactIf(sample, context_tokens IS NOT NULL))",
                Aggregate::DistinctCount,
            ),
        ],
    )
}

/// Shared result-context cost of distinct enclosing calls containing each parsed program.
fn shell_context_cost() -> MetricDef {
    let mut dimensions = vec![dimension::billing_kind()];
    dimensions.extend(shell_dimensions());
    MetricDef::new_meta(
        "tools.shell_context_cost",
        "Shared result-context cost per parsed program and reader billing kind, deduplicated by \
         enclosing call at its own time, later readers included. Program groups overlap; do not sum \
         groups. Excludes argument-output cost and inherited Codex parent-cell context.",
        dimensions,
        shell_records(&context_cost_records()),
        vec![
            MetricValue {
                name: "cost_estimated".parse().expect("a plain identifier"),
                description: "Distinct enclosing calls' priced result-context subtotal; missing \
                    prices add zero and count as unpriced."
                    .into(),
                unit: MetricUnit::NanoUsd,
                sql: "toFloat64(arraySum(arrayMap(call -> call.2, \
                    groupUniqArray((sample, ifNull(cost, 0))))))"
                    .into(),
                is_additive: false,
                empty_bucket: EmptyBucket::Zero,
            },
            MetricValue::new(
                "unpriced_call_count",
                "Distinct enclosing calls with unpriced results in this billing kind.",
                MetricUnit::Count,
                "toFloat64(uniqExactIf(sample, cost IS NULL))",
                Aggregate::DistinctCount,
            ),
            MetricValue::new(
                "measured_call_count",
                "Distinct measured enclosing calls in this billing kind.",
                MetricUnit::Count,
                "toFloat64(uniqExact(sample))",
                Aggregate::DistinctCount,
            ),
        ],
    )
}

#[cfg(test)]
mod tests {
    use scry_query::test_util::snapshot_queries;

    use super::*;

    #[test]
    fn every_metric_keeps_the_registry_rules() {
        for def in metrics() {
            def.check().expect("a valid definition");
        }
    }

    #[test]
    fn context_declares_its_tokens_in_tokens_and_its_measured_calls_as_a_count() {
        let units: Vec<_> = context()
            .values
            .iter()
            .map(|value| (value.name.as_str().to_owned(), value.unit))
            .collect();
        assert_eq!(
            units,
            [
                ("context_tokens".to_owned(), MetricUnit::Tokens),
                ("measured_call_count".to_owned(), MetricUnit::Count),
            ]
        );
    }

    #[test]
    fn status_lists_only_the_statuses_a_call_can_end_with() {
        assert_eq!(
            &*dimension::status().description,
            "How the call ended, one of `ok`, `error`, `cancelled`, `denied`, `unknown`; \
             `denied` means a permission check refused it, so it never ran."
        );
    }

    #[test]
    fn every_metric_compiles_to_parameterized_sql() {
        for def in metrics() {
            for (name, query) in snapshot_queries(&def) {
                let snapshot = format!("{}_{name}", def.id);
                insta::assert_debug_snapshot!(snapshot, def.compile(&query));
            }
        }
    }
}
