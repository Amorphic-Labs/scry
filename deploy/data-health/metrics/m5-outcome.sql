-- M5, known outcome: ended tool calls with a known status, as the timeline reads it
-- (`tool_call_status_sql` over `codex_tool_call_facets_sql`: the Codex item's, else its cell's).
-- Codex's rollout can record no outcome for a few of its own tools and OTel's `success` says only
-- that one ran, so such a call (codex-no-outcome-tools.txt) leaves the denominator while its
-- outcome is unknown.
SELECT 'derived', 'M5 known outcome', label, countIf(status != 'unknown'), count(), {week_or_hour}
FROM (
    SELECT {stream_label} AS label, toStartOfHour(ts) AS hour, status
    FROM (
        SELECT call.stream AS stream, call.raw_ref.table AS raw_table, call.ts AS ts, coalesce(item.item_status, ending.end_status, call.status) AS status
        FROM core_tool_call AS call
        LEFT JOIN (
            SELECT event_id, argMax(status, end_time) AS end_status FROM core_tool_call_end WHERE ts >= {week_start} GROUP BY event_id
        ) AS ending ON ending.event_id = call.event_id
        LEFT JOIN (
            SELECT event_id, coalesce(anyIf(status, is_item), anyIf(status, NOT is_item)) AS item_status
            FROM (
                SELECT event_id, status, true AS is_item FROM core_codex_tool_call_item WHERE ts >= {week_start}
                UNION ALL SELECT event_id, status, false FROM core_codex_tool_call_cell WHERE ts >= {week_start}
            )
            GROUP BY event_id
        ) AS item ON item.event_id = call.event_id
        WHERE ts >= {week_start} AND ts < {end}
            AND (ending.event_id IS NOT NULL OR call.end_time IS NOT NULL)
            AND NOT (startsWith(call.stream, 'codex.') AND call.kind != 'mcp'
                AND call.name IN ({codex_no_outcome_tools})
                AND coalesce(item.item_status, ending.end_status, call.status) = 'unknown')
    )
)
GROUP BY GROUPING SETS ((label), (label, hour))
