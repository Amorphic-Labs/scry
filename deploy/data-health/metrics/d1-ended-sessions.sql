-- D1, derived rows present: root sessions that ended in the 7 days having made a model call, those
-- with their billing stored, which is each call line's billing kind. Lines are written once a
-- session settles, so an ended session has them; a session's facts derive from its session log, so
-- it grades on its harness's log stream. Each end report is its own row, and a session's end is its
-- latest, as `session_ends_sql` takes it.
SELECT 'derived', 'D1 ended sessions billed', label,
    countIf((tenant_id, session_id) IN (
        SELECT tenant_id, session_id FROM core_llm_call_line
        WHERE ts >= {week_start} - INTERVAL 1 DAY AND {current_call_line})), count(), {week_or_hour}
FROM (
    SELECT {session_log_stream} AS label, tenant_id, session_id, toStartOfHour(max(end_time)) AS hour
    FROM core_session_end
    WHERE ts >= {week_start} AND ts < {end}
        AND (tenant_id, session_id) NOT IN (SELECT tenant_id, event_id FROM core_session WHERE relation = 'subagent')
        AND (tenant_id, session_id) IN (SELECT tenant_id, session_id FROM core_llm_call WHERE ts >= {week_start} - INTERVAL 1 DAY AND ts < {end})
    GROUP BY label, tenant_id, session_id
)
GROUP BY GROUPING SETS ((label), (label, hour))
