-- Reconcile copied Claude Code usage in the window against calls across all time.
-- Siblings can carry different partial observations. Never add them together.
WITH copies AS (
    SELECT tenant_id, attributes['claude-code.fork_usage'] AS evidence,
        toFixedString(unhex(JSONExtractString(evidence, 'call_id')), 16) AS call_id
    FROM core_message
    PREWHERE stream = 'claude-code.transcript' AND ts >= {start} AND ts < {end}
    WHERE attributes['claude-code.fork_usage'] != ''
),
requests AS (
    SELECT tenant_id, call_id, arraySort(groupUniqArray(evidence)) AS observations,
        max(JSONLength(evidence, 'iterations')) AS expected,
        max(JSONExtract(evidence, 'tokens', 'output', 'Nullable(UInt64)') IS NOT NULL) AS has_copied_output
    FROM copies GROUP BY tenant_id, call_id
),
calls AS (
    SELECT tenant_id, event_id AS call_id, session_id, true AS is_transcript, output FROM core_llm_call
    WHERE (tenant_id, event_id) IN (SELECT tenant_id, call_id FROM requests)
    UNION ALL
    SELECT tenant_id, event_id AS call_id, session_id, false, check_output FROM core_llm_call_otel
    WHERE (tenant_id, event_id) IN (SELECT tenant_id, call_id FROM requests)
),
-- Billing takes the transcript in preference to a facet, even when the transcript
-- stops mid-response. A call end can supply the final output in either case.
owners AS (
    SELECT tenant_id, call_id,
        max((is_transcript, output IS NOT NULL)).2 AS has_output
    FROM calls GROUP BY tenant_id, call_id
),
-- An OTel facet accounts for aggregate usage but cannot supply fallback model lines.
-- One owning session must have all the copied iteration positions, starting at zero.
complete AS (
    SELECT tenant_id, call_id
    FROM requests INNER JOIN (
        SELECT tenant_id, parent_event_id AS call_id, session_id, iteration
        FROM core_claude_code_llm_call_iteration
        WHERE (tenant_id, parent_event_id, session_id) IN (SELECT tenant_id, call_id, session_id FROM calls)
    ) AS iterations USING (tenant_id, call_id)
    GROUP BY tenant_id, call_id, session_id, expected
    HAVING uniqExactIf(iteration, iteration < expected) = expected
),
gaps AS (
    SELECT tenant_id, call_id, observations, has_output IS NULL AS missing_call,
        has_copied_output AND NOT has_output AND (tenant_id, call_id) NOT IN (
            SELECT tenant_id, event_id FROM core_claude_code_llm_call_end
            WHERE output IS NOT NULL AND (tenant_id, event_id) IN (SELECT tenant_id, call_id FROM requests)
        ) AS missing_output,
        expected > 0 AND (tenant_id, call_id) NOT IN complete AS missing_iterations
    FROM requests LEFT JOIN owners USING (tenant_id, call_id)
)
SELECT tenant_id, lower(hex(call_id)), observations,
    multiIf(missing_call, 'missing_call', missing_output AND missing_iterations, 'missing_output_and_iterations',
        missing_output, 'missing_output', 'missing_iterations') AS gap
FROM gaps
WHERE missing_call OR missing_output OR missing_iterations
ORDER BY tenant_id, call_id
