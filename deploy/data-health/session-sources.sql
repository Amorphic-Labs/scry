-- The API omits the tenant. Each exemption requires a single owner.
SELECT 'sdk', id FROM (
-- {sdk_sessions}
)
UNION ALL
-- Include late calls and persistent resumes through the scorecard delay.
WITH {delayed_end} AS evidence_end,
-- {session_log_evidence}
SELECT 'temporary_without_hooks', lower(hex(session_id))
FROM (
    SELECT tenant_id, session_id, true AS is_call FROM core_llm_call_otel
    WHERE stream = 'codex.otel' AND ts >= {week_start} AND ts < evidence_end
    UNION ALL
    SELECT tenant_id, session_id, false FROM core_session_fact FINAL WHERE harness = 'codex'
)
WHERE session_id NOT IN (SELECT session_id FROM logged)
    AND session_id NOT IN (SELECT event_id FROM core_session WHERE ts < evidence_end)
    AND session_id NOT IN (SELECT event_id FROM core_session_hook WHERE ts < evidence_end)
    AND session_id NOT IN (SELECT session_id FROM core_session_end WHERE ts < evidence_end)
    AND session_id NOT IN (
        SELECT session_key('codex', arrayJoin([root, agent])) FROM hooks)
GROUP BY session_id
HAVING max(is_call) AND uniqExact(tenant_id) = 1 AND min((tenant_id, session_id) IN logless)
