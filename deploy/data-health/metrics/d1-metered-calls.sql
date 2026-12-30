-- An API key or a provider other than OpenAI proves a Codex call is metered, even for
-- background sessions without rollout quota snapshots (billing_kind_sql).
SELECT 'derived', 'D1 metered calls correctly billed', label, countIf(billing_kind = 'metered'),
    count(), {week_or_hour}
FROM (
    SELECT {session_log_stream} AS label, toStartOfHour(ts) AS hour, billing_kind
    FROM core_llm_call_line
    WHERE ts >= {week_start} AND ts < {end} AND {current_call_line}
        AND (tenant_id, session_id) IN (
            SELECT tenant_id, event_id FROM core_session_billing
            WHERE stream = 'codex.otel' AND (auth_mode = 'ApiKey' OR lower(provider) != 'openai'))
)
GROUP BY GROUPING SETS ((label), (label, hour))
