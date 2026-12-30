-- The API omits the tenant, so only a single current owner can qualify.
WITH {session_key} AS session_key
SELECT lower(hex(session_id)) AS id
FROM (
    SELECT tenant_id, event_id AS session_id, ts AS sdk_start
    FROM core_session WHERE stream = 'grok-build.sdk'
    UNION ALL
    SELECT tenant_id, session_id, NULL FROM core_session_fact FINAL WHERE harness = 'grok-build'
)
-- The store keeps the first session row even when a CLI transcript follows.
WHERE session_id NOT IN (SELECT event_id FROM core_session WHERE stream = 'grok-build.updates')
    AND session_id NOT IN (SELECT session_id FROM core_turn WHERE stream = 'grok-build.updates')
    AND session_id NOT IN (SELECT session_id FROM core_turn_end WHERE stream = 'grok-build.updates')
    AND session_id NOT IN (SELECT session_id FROM core_message WHERE stream = 'grok-build.updates')
    AND session_id NOT IN (SELECT session_id FROM core_pipeline_range WHERE stream = 'grok-build.updates')
    -- A malformed update can leave the envelope as the only record of the CLI session.
    AND session_id NOT IN (
        SELECT session_key('grok-build', JSONExtractString(Body, 'params', 'sessionId'))
        FROM raw_otel_logs
        PREWHERE stream = 'grok-build.updates'
        WHERE JSONExtractString(Body, 'method') IN ('session/update', '_x.ai/session/update')
            AND JSONExtractString(Body, 'params', 'sessionId') != '')
GROUP BY session_id
HAVING uniqExact(tenant_id) = 1 AND min(sdk_start) >= {week_start} AND min(sdk_start) < {end}
ORDER BY id
