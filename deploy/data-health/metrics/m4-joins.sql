-- M4, join health: tool calls with an end, subagents reached from their spawning call, and root
-- turns with an end. NULL keeps an all-ongoing hour visible as 0 of 0.
WITH active_turns AS (
    SELECT tenant_id, session_id, turn_id
    FROM (
        SELECT tenant_id, session_id, turn_id, stream, ts FROM core_llm_call
        UNION ALL
        -- A streamed call keeps its first line's timestamp. The stop can arrive later.
        SELECT tenant_id, session_id, turn_id, stream, ts FROM core_claude_code_llm_call_end
        UNION ALL
        SELECT tenant_id, session_id, turn_id, stream, ts FROM core_tool_call
        UNION ALL
        SELECT tenant_id, session_id, turn_id, stream, ts FROM core_tool_call_end
    )
    WHERE stream = 'claude-code.transcript' AND ts >= {end} AND turn_id IS NOT NULL
)
SELECT 'link', metric, label, countIf(is_joined), count(is_joined), {week_or_hour}
FROM (
    SELECT metric, {stream_label} AS label, toStartOfHour(ts) AS hour, is_joined
    FROM (
        SELECT 'M4 tool calls ended' AS metric, stream, raw_ref.table AS raw_table, ts,
            end_time IS NOT NULL OR event_id IN (SELECT event_id FROM core_tool_call_end WHERE ts >= {week_start}) AS is_joined
        FROM core_tool_call
        WHERE ts >= {week_start} AND ts < {end}
        UNION ALL
        SELECT 'M4 subagents reached', stream, raw_ref.table, ts,
            event_id IN (SELECT spawned_session_id FROM core_tool_call_end WHERE spawned_session_id IS NOT NULL)
                OR event_id IN (SELECT spawned_session_id FROM core_codex_tool_call_item WHERE spawned_session_id IS NOT NULL)
                -- A Workflow call starts many agents, so it names their run instead, as each agent does.
                OR (tenant_id, parent_session_id, attributes['claude-code.workflow_run_id']) IN (
                    SELECT tenant_id, session_id, attributes['claude-code.workflow_run_id'] FROM core_tool_call_end
                    WHERE attributes['claude-code.workflow_run_id'] != '')
        FROM core_session
        WHERE relation = 'subagent' AND ts >= {week_start} AND ts < {end}
        UNION ALL
        -- Only infer supersession for streams that report turn ends, as in session_steps_insert_sql.
        SELECT 'M4 root turns ended', stream, raw_table, ts,
            CASE
                WHEN end_time IS NOT NULL OR (stream != 'antigravity.transcript' AND has_next_turn)
                    OR (tenant_id, session_id, event_id) IN (
                        SELECT tenant_id, session_id, ifNull(turn_id, event_id) FROM core_turn_end WHERE ts >= {week_start})
                    THEN 1
                WHEN stream = 'claude-code.transcript' AND (tenant_id, session_id, event_id) IN active_turns THEN NULL
                ELSE 0
            END
        FROM (
            SELECT stream, raw_ref.table AS raw_table, ts, end_time, tenant_id, session_id, event_id,
                (start_time, event_id) < max((start_time, event_id)) OVER (PARTITION BY tenant_id, session_id) AS has_next_turn
            FROM core_turn
            WHERE ts >= {week_start}
                AND (tenant_id, session_id) NOT IN (SELECT tenant_id, event_id FROM core_session WHERE relation = 'subagent')
        )
        WHERE ts < {end}
    )
)
GROUP BY GROUPING SETS ((metric, label), (metric, label, hour))
