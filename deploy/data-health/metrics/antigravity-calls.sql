-- agy 1.5.30 records the model and three exclusive buckets on completed planner
-- responses. A missing count is a coverage gap even when the response text mapped.
SELECT 'normalize', 'M3 incomplete planner calls', stream,
    countIf(requested_model IS NULL OR input_uncached IS NULL OR cache_read IS NULL
        OR output IS NULL OR turn_id IS NULL), count(), {day_or_hour}
FROM (
    SELECT stream, toStartOfHour(ts) AS hour, requested_model, input_uncached, cache_read, output, turn_id
    FROM core_llm_call
    WHERE stream = 'antigravity.transcript' AND status = 'ok'
        AND ts >= {start} AND ts < {end}
)
GROUP BY GROUPING SETS ((stream), (stream, hour))
