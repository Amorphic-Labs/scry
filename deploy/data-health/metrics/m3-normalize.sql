-- M3, normalize coverage: records mapped, duplicate or skipped by a named rule, of the records the
-- normalizers counted, less those their source spoiled (../source-faults.sql), which count -1. Every
-- normalizer version counts, since a replay replaces its scope's counts.
WITH faults AS (
-- {source_faults}
)
SELECT 'normalize', 'M3 normalize coverage', label, sum(covered), sum(covered + uncovered), {day_or_hour}
FROM (
    SELECT {stream_label} AS label,
        toStartOfHour(ts) AS hour, mapped_count + duplicate_count + arraySum(mapValues(skipped_count_by_rule)) AS covered,
        toInt64(unmapped_count + malformed_count + oversized_count) AS uncovered
    FROM core_pipeline_range WHERE ts >= {start} AND ts < {end}
    UNION ALL
    SELECT stream, hour, 0, -1 FROM faults
)
GROUP BY GROUPING SETS ((label), (label, hour))
