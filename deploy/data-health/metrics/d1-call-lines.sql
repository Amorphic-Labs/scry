-- D1, derived rows present: model calls with a line in the session's current batch.
SELECT 'derived', 'D1 calls with a call line', label,
    countIf((tenant_id, session_id, event_id) IN (
        SELECT tenant_id, session_id, llm_call_id FROM core_llm_call_line
        WHERE ts >= {week_start} - INTERVAL 1 DAY AND {current_call_line})), count(), {week_or_hour}
FROM (
    SELECT {stream_label} AS label, toStartOfHour(ts) AS hour, tenant_id, session_id, event_id
    FROM (SELECT stream, raw_ref.table AS raw_table, ts, tenant_id, session_id, event_id
          FROM core_llm_call WHERE ts >= {week_start} AND ts < {end})
)
GROUP BY GROUPING SETS ((label), (label, hour))
