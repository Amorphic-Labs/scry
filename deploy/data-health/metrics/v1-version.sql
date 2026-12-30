-- V1, version stamped: records carrying their harness's version, per stream that states one. Hook
-- and quota records carry none (grey). Claude Code writes every transcript line but a conversation's
-- own without a version, so one before a session's first versioned line has none to inherit; they
-- leave the denominator. An explicit empty or malformed version still counts, so a broken stamp
-- stays visible.
SELECT 'raw store', 'V1 version stamped', label, countIf(is_stamped), countIf(is_stamped OR NOT is_unversioned_kind),
    {day_or_hour}
FROM (
    SELECT {stream_label} AS label, toStartOfHour(time) AS hour,
        ResourceAttributes['scry.harness_version'] != '' OR ResourceAttributes['service.version'] != '' AS is_stamped, is_unversioned_kind
    FROM (
        SELECT stream, 'raw_otel_logs' AS raw_table, Timestamp AS time, ResourceAttributes,
            stream = 'claude-code.transcript'
                AND JSONExtractString(Body, 'type') NOT IN ('', 'user', 'assistant', 'system', 'attachment')
                AND NOT JSONHas(Body, 'version') AS is_unversioned_kind
        FROM raw_otel_logs
        WHERE stream IN ('claude-code.transcript', 'claude-code.otel', 'codex.rollout', 'codex.otel', 'grok-build.otel')
            AND Timestamp >= {start} AND Timestamp < {end}
        UNION ALL
        SELECT stream, 'raw_otel_traces', Timestamp, ResourceAttributes, false
        FROM raw_otel_traces WHERE stream IN ('claude-code.otel', 'codex.otel') AND Timestamp >= {start} AND Timestamp < {end}
        UNION ALL
        SELECT stream, 'raw_otel_metrics_sum', TimeUnix, ResourceAttributes, false
        FROM raw_otel_metrics_sum WHERE stream IN ('claude-code.otel', 'codex.otel') AND TimeUnix >= {start} AND TimeUnix < {end}
        UNION ALL
        SELECT stream, 'raw_otel_metrics_histogram', TimeUnix, ResourceAttributes, false
        FROM raw_otel_metrics_histogram WHERE stream IN ('claude-code.otel', 'codex.otel') AND TimeUnix >= {start} AND TimeUnix < {end}
        UNION ALL
        SELECT stream, 'raw_otel_metrics_exponential_histogram', TimeUnix, ResourceAttributes, false
        FROM raw_otel_metrics_exponential_histogram WHERE stream IN ('claude-code.otel', 'codex.otel') AND TimeUnix >= {start} AND TimeUnix < {end}
        UNION ALL
        SELECT stream, 'raw_otel_metrics_gauge', TimeUnix, ResourceAttributes, false
        FROM raw_otel_metrics_gauge WHERE stream IN ('claude-code.otel', 'codex.otel') AND TimeUnix >= {start} AND TimeUnix < {end}
    )
)
GROUP BY GROUPING SETS ((label), (label, hour))
