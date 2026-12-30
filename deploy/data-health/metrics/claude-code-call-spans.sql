-- Claude Code's unlinked `span_of`: the model request spans whose call no record holds. The span
-- names its call itself, so no linker writes the edge that unlinked-rows.sql reads. A request that
-- failed can have no call, so its span is left out while it reaches none.
WITH
    spans AS (
        SELECT 'claude-code.otel spans' AS label, toStartOfHour(ts) AS hour, tenant_id, trace_id, span_id,
            ifNull(step_event_id NOT IN (SELECT event_id FROM core_llm_call)
                AND step_event_id NOT IN (SELECT event_id FROM core_llm_call_otel), true) AS is_unlinked
        FROM core_claude_code_span
        WHERE kind = 'claude_code.llm_request' AND ts >= {week_start} AND ts < {end}
    ),
    failed AS (
        SELECT tenant_id, TraceId, SpanId FROM raw_otel_traces
        PREWHERE stream = 'claude-code.otel' AND TraceId IN (SELECT trace_id FROM spans WHERE is_unlinked)
        WHERE SpanAttributes['success'] = 'false'
    )
SELECT 'link', 'unlinked span_of', label, countIf(is_unlinked), count(), {week_or_hour}
FROM spans
WHERE NOT (is_unlinked AND (tenant_id, trace_id, span_id) IN failed)
GROUP BY GROUPING SETS ((label), (label, hour))
