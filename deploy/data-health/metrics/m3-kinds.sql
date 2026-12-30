-- M3's record kinds that map nothing: kinds with records counted unmapped, malformed or oversized
-- and none mapped, duplicate or skipped by a named rule, over the records counted, since a count's
-- floor is in records, which a stream's few kinds never reach. A kind a rule skips is one the
-- normalizer handles: Claude Code skips a successful compaction as a transcript copy and counts a
-- failed one unmapped as a declared gap
-- (crates/harnesses/claude-code/src/normalize/conversation/otel.rs), which M3 coverage counts. A
-- record its source spoiled (../source-faults.sql) counts -1, and a stream with no other record has
-- no kinds to grade.
WITH faults AS (
-- {source_faults}
)
SELECT 'normalize', 'M3 kinds never mapped', label, countIf(mapped = 0 AND skipped = 0 AND failed > 0), sum(mapped + skipped + failed),
    {day_or_hour}
FROM (
    SELECT label, record_kind, hour, sum(mapped_count) AS mapped, sum(skipped_count) AS skipped, sum(failed_count) AS failed
    FROM (
        SELECT {stream_label} AS label, record_kind, toStartOfHour(ts) AS hour, mapped_count + duplicate_count AS mapped_count,
            arraySum(mapValues(skipped_count_by_rule)) AS skipped_count, toInt64(unmapped_count + malformed_count + oversized_count) AS failed_count
        FROM core_pipeline_range WHERE ts >= {start} AND ts < {end}
        UNION ALL
        SELECT stream, record_kind, hour, 0, 0, -1 FROM faults
    )
    GROUP BY GROUPING SETS ((label, record_kind), (label, record_kind, hour))
)
GROUP BY label, hour
HAVING sum(mapped + skipped + failed) > 0
