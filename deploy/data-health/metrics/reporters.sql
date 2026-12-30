-- Whether the agent and the collector were alive to report drops: of the window's 10-minute
-- buckets, those holding a point of their own metrics. They send a drop count only once it is
-- non-zero, so an empty drop series means none dropped only while its reporter is alive.
SELECT 'capture', 'reporter alive', reporter, uniqExactIf(bucket, bucket != toDateTime(0)), intDiv(dateDiff('second', {start}, {end}), 600), '24h'
FROM (SELECT arrayJoin(['scry.agent', 'scry.collector']) AS reporter) AS reporters
LEFT JOIN (
    SELECT stream, toStartOfTenMinutes(TimeUnix) AS bucket FROM raw_otel_metrics_gauge
    WHERE stream IN ('scry.agent', 'scry.collector') AND TimeUnix >= {start} AND TimeUnix < {end}
    UNION ALL
    SELECT stream, toStartOfTenMinutes(TimeUnix) FROM raw_otel_metrics_sum
    WHERE stream IN ('scry.agent', 'scry.collector') AND TimeUnix >= {start} AND TimeUnix < {end}
) AS points ON points.stream = reporters.reporter
GROUP BY reporter
