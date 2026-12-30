-- Grok Build 1.0.45 reports individual requests only through OTLP. A successful
-- call needs all three exclusive buckets, including a measured zero. Turn totals
-- are optional and describe the whole turn, never another call or a missing bucket.
SELECT 'normalize', metric, label, countIf(is_incomplete), count(), {day_or_hour}
FROM (
    SELECT 'M3 incomplete model calls' AS metric, 'grok-build.otel events' AS label,
        toStartOfHour(ts) AS hour,
        empty(trimBoth(ifNull(requested_model, ''))) OR turn_id IS NULL
            OR input_uncached IS NULL OR cache_read IS NULL OR output IS NULL AS is_incomplete
    FROM core_llm_call
    WHERE stream = 'grok-build.otel' AND status = 'ok' AND ts >= {start} AND ts < {end}
    UNION ALL
    SELECT 'M3 incomplete turn usage', stream, toStartOfHour(ts),
        attributes['grok-build.usage_is_incomplete'] = 'true'
            OR NOT match(attributes['grok-build.input_tokens'], '^[0-9]+$')
            OR NOT match(attributes['grok-build.output_tokens'], '^[0-9]+$')
    FROM core_turn_end
    WHERE stream IN ('grok-build.updates', 'grok-build.sdk') AND ts >= {start} AND ts < {end}
        AND (attributes['grok-build.usage_is_incomplete'] = 'true'
            OR mapContains(attributes, 'grok-build.input_tokens')
            OR mapContains(attributes, 'grok-build.output_tokens'))
)
GROUP BY GROUPING SETS ((metric, label), (metric, label, hour))
