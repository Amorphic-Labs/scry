-- K1, untested versions: unmapped records of a harness version no normalizer test covers, of the
-- records counted. Untested records read green while K2 (undeclared fields) is green, yellow with
-- undeclared paths (which K2 already reads yellow in the same cell) and red with unmapped records,
-- so this counts only the last. Counts are per harness version, so the unmapped records are the
-- untested version's own.
SELECT 'normalize', 'K1 untested records unmapped', {stream_label} AS label,
    sumIf(unmapped_count, untested_version_count > 0),
    sum(mapped_count + duplicate_count + arraySum(mapValues(skipped_count_by_rule)) + unmapped_count + malformed_count + oversized_count),
    {day_or_hour}
FROM (SELECT *, toStartOfHour(ts) AS hour FROM core_pipeline_range WHERE ts >= {start} AND ts < {end})
GROUP BY GROUPING SETS ((label), (label, hour))
