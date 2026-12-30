-- Ingest lag: the p95, in whole seconds, of the time from a record's own time to its raw insert,
-- over the rows inserted in the window whose own time is in it too. A span's own time is its end.
-- An older row is backfill.
-- A record whose own time is after its insert, from a harness clock ahead of the store's, has no lag.
-- Refine ten-minute buckets to seconds and then milliseconds only at the two ranks
-- around p95. Each pass counts at most 1,000 distinct values per selected bucket.
WITH samples AS (
    SELECT {stream_label} AS label, arrayJoin([toDateTime(0), toStartOfHour(InsertTime)]) AS hour,
        greatest(lag_ms, 0) AS clamped_lag_ms, intDiv(clamped_lag_ms, 1000) AS second, intDiv(second, 600) AS bucket
    FROM (
        SELECT stream, 'raw_otel_logs' AS raw_table, InsertTime, dateDiff('millisecond', Timestamp, InsertTime) AS lag_ms
        FROM raw_otel_logs WHERE InsertTime >= {start} AND InsertTime < {end} AND Timestamp >= {start}
        UNION ALL
        SELECT stream, 'raw_otel_traces', InsertTime, dateDiff('millisecond', Timestamp + toIntervalNanosecond(Duration), InsertTime)
        FROM raw_otel_traces WHERE InsertTime >= {start} AND InsertTime < {end} AND Timestamp >= {start}
        UNION ALL
        SELECT stream, 'raw_otel_metrics_sum', InsertTime, dateDiff('millisecond', TimeUnix, InsertTime)
        FROM raw_otel_metrics_sum WHERE InsertTime >= {start} AND InsertTime < {end} AND TimeUnix >= {start}
        UNION ALL
        SELECT stream, 'raw_otel_metrics_histogram', InsertTime, dateDiff('millisecond', TimeUnix, InsertTime)
        FROM raw_otel_metrics_histogram WHERE InsertTime >= {start} AND InsertTime < {end} AND TimeUnix >= {start}
        UNION ALL
        SELECT stream, 'raw_otel_metrics_exponential_histogram', InsertTime, dateDiff('millisecond', TimeUnix, InsertTime)
        FROM raw_otel_metrics_exponential_histogram WHERE InsertTime >= {start} AND InsertTime < {end} AND TimeUnix >= {start}
        UNION ALL
        SELECT stream, 'raw_otel_metrics_gauge', InsertTime, dateDiff('millisecond', TimeUnix, InsertTime)
        FROM raw_otel_metrics_gauge WHERE InsertTime >= {start} AND InsertTime < {end} AND TimeUnix >= {start}
    )
    WHERE NOT startsWith(stream, 'scry.')
), buckets AS (
    -- Inclusive p95 lies at zero-based position 19/20 of the way to the last sample.
    SELECT label, hour, bucket, sum(count()) OVER (PARTITION BY label, hour) AS n,
        sum(count()) OVER (PARTITION BY label, hour ORDER BY bucket) AS through,
        through - count() AS skipped, (n - 1) * 19 AS target
    FROM samples GROUP BY label, hour, bucket
    QUALIFY skipped <= intDiv(target + 19, 20) AND through > intDiv(target, 20)
), seconds AS (
    SELECT label, hour, n, target, second,
        skipped + sum(count()) OVER (PARTITION BY label, hour, bucket ORDER BY second) AS through,
        through - count() AS before_second
    FROM samples INNER JOIN buckets USING (label, hour, bucket)
    GROUP BY label, hour, bucket, n, target, skipped, second
    QUALIFY before_second <= intDiv(target + 19, 20) AND through > intDiv(target, 20)
), ranks AS (
    SELECT label, hour, n, target, clamped_lag_ms,
        before_second + sum(count()) OVER (PARTITION BY label, hour, second ORDER BY clamped_lag_ms) AS through
    FROM samples INNER JOIN seconds USING (label, hour, second)
    GROUP BY label, hour, second, n, target, before_second, clamped_lag_ms
    QUALIFY through - count() <= intDiv(target + 19, 20) AND through > intDiv(target, 20)
)
SELECT 'raw store', 'ingest lag p95 s', label,
    toUInt64(round((min(clamped_lag_ms) + (max(clamped_lag_ms) - min(clamped_lag_ms)) * (target % 20) / 20) / 1000)), n, {day_or_hour}
FROM ranks
GROUP BY label, hour, n, target
