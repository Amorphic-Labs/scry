-- The records counted malformed because their source was at fault, so no normalizer could read them:
-- lines Codex left half written in a rollout, which aren't JSON, and what the Grok Build SDK reader
-- sends when it can't read a store (crates/harnesses/grok-build/src/sdk.rs). An oversized line's
-- empty body isn't JSON either, but it counts as oversized. `metric` is the metric that counts it.
SELECT if(stream = 'grok-build.sdk', 'source read failures', 'M3 torn lines') AS metric, stream,
    if(stream = 'grok-build.sdk', 'run', '') AS record_kind, toStartOfHour(Timestamp) AS hour,
    basename(LogAttributes['scry.file']) AS file
FROM raw_otel_logs
PREWHERE stream IN ('codex.rollout', 'grok-build.sdk') AND Timestamp >= {start} AND Timestamp < {end}
    AND arrayExists(range -> stream = range.1 AND _block_number BETWEEN range.2 AND range.3, (
        SELECT groupArray((toString(stream), block_first, block_last)) FROM core_pipeline_range
        WHERE malformed_count > 0 AND ts >= {start} AND ts < {end}))
WHERE if(stream = 'grok-build.sdk', Body = '{"read_error":"sdk_index"}',
    NOT isValidJSON(Body) AND NOT mapContains(LogAttributes, 'scry.oversized'))
