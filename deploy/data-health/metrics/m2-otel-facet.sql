-- M2, OTel facet: session-log model calls with their OTel facet, among sessions that have OTel. A
-- Claude Code call's facet shares its id; a Codex call's is its session's facet of its requested
-- model, since no Codex OTel event names its rollout call (`calls_without_otel_facet_sql`). Calls
-- only OTel records (summary and side requests, sessions keeping no rollout) aren't session-log
-- calls.
SELECT 'link', 'M2 OTel facet', label, countIf(has_facet), count(), {week_or_hour}
FROM (
    SELECT 'claude-code.otel events' AS label, toStartOfHour(ts) AS hour,
        event_id IN (SELECT event_id FROM core_llm_call_otel WHERE ts >= {week_start} - INTERVAL 1 DAY) AS has_facet
    FROM core_llm_call
    WHERE stream = 'claude-code.transcript' AND ts >= {week_start} AND ts < {end}
        AND session_id IN (SELECT session_id FROM core_llm_call_otel WHERE ts >= {week_start} - INTERVAL 1 DAY)
    UNION ALL
    SELECT 'codex.otel events', toStartOfHour(ts),
        (session_id, ifNull(requested_model, '')) IN (
            SELECT session_id, ifNull(requested_model, '') FROM core_llm_call_otel WHERE startsWith(stream, 'codex.') AND ts >= {week_start} - INTERVAL 1 DAY)
    FROM core_llm_call
    WHERE stream = 'codex.rollout' AND ts >= {week_start} AND ts < {end}
        AND session_id IN (SELECT session_id FROM core_llm_call_otel WHERE startsWith(stream, 'codex.') AND ts >= {week_start} - INTERVAL 1 DAY)
)
GROUP BY GROUPING SETS ((label), (label, hour))
