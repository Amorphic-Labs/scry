//! Claude Code's spans on the steps they time: each tool call's whole time and permission check,
//! and each turn's interaction.

use scry_schema::ClaudeCodeSpanKind;

use crate::metric::TenantCondition;

/// The timing of the Claude Code tool calls of the tenant `tenant_condition` keeps whose
/// `claude_code.tool` span meets `span_condition`, as a subquery for a reader's `FROM`.
///
/// `tenant_condition` limits every read, and `span_condition`, a SQL condition on
/// `core_claude_code_span`'s `ts`, `session_id` and `step_event_id` (the tool call) such as a key
/// list, narrows every read. A permission check is the child span of its tool call's span in the
/// same session and trace, read by the sessions of the tool spans that meet it.
///
/// Columns, one row per tool call with a span: `tenant_id`, `tool_call_id` (its `event_id`),
/// `session_id`, `ts`, `duration_ms` (from the permission check to the result, after the
/// `PreToolUse` hooks), `bash_command_class`, and the check's `permission_check_ms`,
/// `permission_decision` and `decision_source`, null when no check span arrived. The execution
/// alone is `core_tool_call_otel.duration_ms`.
pub fn claude_code_tool_call_spans_sql(
    tenant_condition: TenantCondition,
    span_condition: &str,
) -> String {
    let tools = format!(
        "SELECT * FROM core_claude_code_span \
         WHERE {tenant_condition} AND kind = '{tool_kind}' \
         AND step_event_id IS NOT NULL AND ({span_condition})",
        tool_kind = ClaudeCodeSpanKind::Tool.as_str(),
    );
    format!(
        "SELECT tool.tenant_id AS tenant_id, assumeNotNull(tool.step_event_id) AS tool_call_id, \
                tool.session_id AS session_id, tool.ts AS ts, \
                toUInt64(dateDiff('millisecond', tool.start_time, tool.end_time)) AS duration_ms, \
                tool.bash_command_class AS bash_command_class, \
                check.permission_check_ms AS permission_check_ms, \
                check.permission_decision AS permission_decision, \
                check.decision_source AS decision_source \
         FROM ({tools}) AS tool \
         LEFT JOIN (SELECT tenant_id, session_id, trace_id, \
                           assumeNotNull(parent_span_id) AS parent_span_id, \
                           toNullable(toUInt64(dateDiff('millisecond', start_time, end_time))) \
                               AS permission_check_ms, \
                           permission_decision, decision_source \
                    FROM core_claude_code_span \
                    WHERE {tenant_condition} \
                    AND session_id IN (SELECT session_id FROM ({tools})) \
                    AND kind = '{check_kind}' \
                    AND parent_span_id IS NOT NULL) AS check \
             ON check.tenant_id = tool.tenant_id AND check.session_id = tool.session_id \
             AND check.trace_id = tool.trace_id AND check.parent_span_id = tool.span_id",
        check_kind = ClaudeCodeSpanKind::PermissionCheck.as_str(),
    )
}

/// The interaction of each Claude Code turn of the tenant `tenant_condition` keeps whose
/// `claude_code.interaction` span meets `span_condition`, as a subquery for a reader's `FROM`.
///
/// `tenant_condition` limits every read, and `span_condition`, a SQL condition on
/// `core_claude_code_span`'s `ts` and `session_id`, narrows every read. An interaction names no
/// turn: it is the parent span of its turn's main-chain `llm_request` spans, whose calls name the
/// turn. An interaction with no stored call span names no turn and is left out.
///
/// Columns, one row per turn: `tenant_id`, `turn_id`, `session_id`, `ts`, `start_time`,
/// `end_time`, `duration_ms` (from the prompt to the end of the turn's `Stop` hooks),
/// `interaction_sequence`, `queued_send_count` and `trace_parent_source`.
pub fn claude_code_turn_spans_sql(
    tenant_condition: TenantCondition,
    span_condition: &str,
) -> String {
    let interactions = format!(
        "SELECT * FROM core_claude_code_span \
         WHERE {tenant_condition} AND kind = '{interaction_kind}' \
         AND ({span_condition})",
        interaction_kind = ClaudeCodeSpanKind::Interaction.as_str(),
    );
    format!(
        "SELECT interaction.tenant_id AS tenant_id, child.turn_id AS turn_id, \
                interaction.session_id AS session_id, interaction.ts AS ts, \
                interaction.start_time AS start_time, interaction.end_time AS end_time, \
                toUInt64(dateDiff('millisecond', interaction.start_time, interaction.end_time)) \
                    AS duration_ms, \
                interaction.interaction_sequence AS interaction_sequence, \
                interaction.queued_send_count AS queued_send_count, \
                interaction.trace_parent_source AS trace_parent_source \
         FROM ({interactions}) AS interaction \
         INNER JOIN (SELECT DISTINCT span.tenant_id AS tenant_id, span.session_id AS session_id, \
                            span.trace_id AS trace_id, \
                            assumeNotNull(span.parent_span_id) AS parent_span_id, \
                            assumeNotNull(call.turn_id) AS turn_id \
                     FROM (SELECT tenant_id, session_id, trace_id, parent_span_id, step_event_id \
                           FROM core_claude_code_span \
                           WHERE {tenant_condition} \
                           AND session_id IN (SELECT session_id FROM ({interactions})) \
                           AND kind = '{call_kind}' \
                           AND parent_span_id IS NOT NULL) AS span \
                     INNER JOIN (SELECT tenant_id, event_id, turn_id FROM core_llm_call \
                                 WHERE {tenant_condition} \
                                 AND session_id IN (SELECT session_id FROM ({interactions})) \
                                 AND turn_id IS NOT NULL) AS call \
                         ON call.tenant_id = span.tenant_id AND call.event_id = span.step_event_id) \
                     AS child \
             ON child.tenant_id = interaction.tenant_id \
             AND child.session_id = interaction.session_id \
             AND child.trace_id = interaction.trace_id AND child.parent_span_id = interaction.span_id",
        call_kind = ClaudeCodeSpanKind::LlmRequest.as_str(),
    )
}
