-- R0, control totals: records the normalizers counted (any outcome) against raw records, per stream
-- and record hour, so a stage that silently stops counting shows, which M3 can't see. Each side
-- adds every hour it has, so records counted in an hour raw holds none of still read as over.
WITH
    raw AS (
        SELECT {stream_label} AS label, hour, sum(records) AS records
        FROM (
            SELECT stream, 'raw_otel_logs' AS raw_table, toStartOfHour(Timestamp) AS hour, count() AS records
            FROM raw_otel_logs WHERE Timestamp >= {start} AND Timestamp < {end} GROUP BY ALL
            UNION ALL
            SELECT stream, 'raw_otel_traces', toStartOfHour(Timestamp), count()
            FROM raw_otel_traces WHERE Timestamp >= {start} AND Timestamp < {end} GROUP BY ALL
            UNION ALL
            SELECT stream, 'raw_otel_metrics_sum', toStartOfHour(TimeUnix), count()
            FROM raw_otel_metrics_sum WHERE TimeUnix >= {start} AND TimeUnix < {end} GROUP BY ALL
            UNION ALL
            SELECT stream, 'raw_otel_metrics_histogram', toStartOfHour(TimeUnix), count()
            FROM raw_otel_metrics_histogram WHERE TimeUnix >= {start} AND TimeUnix < {end} GROUP BY ALL
            UNION ALL
            SELECT stream, 'raw_otel_metrics_exponential_histogram', toStartOfHour(TimeUnix), count()
            FROM raw_otel_metrics_exponential_histogram WHERE TimeUnix >= {start} AND TimeUnix < {end} GROUP BY ALL
            UNION ALL
            SELECT stream, 'raw_otel_metrics_gauge', toStartOfHour(TimeUnix), count()
            FROM raw_otel_metrics_gauge WHERE TimeUnix >= {start} AND TimeUnix < {end} GROUP BY ALL
        )
        GROUP BY ALL
    ),
    counted AS (
        SELECT {stream_label} AS label, toStartOfHour(ts) AS hour,
            sum(mapped_count + duplicate_count + arraySum(mapValues(skipped_count_by_rule)) + unmapped_count + malformed_count + oversized_count) AS records
        FROM core_pipeline_range WHERE ts >= {start} AND ts < {end} GROUP BY ALL
    )
SELECT 'normalize', 'R0 control totals', label, sum(counted_records), sum(raw_records), {day_or_hour}
FROM (
    SELECT label, hour, 0 AS counted_records, records AS raw_records FROM raw
    UNION ALL
    SELECT label, hour, records, 0 FROM counted
)
GROUP BY GROUPING SETS ((label), (label, hour))
