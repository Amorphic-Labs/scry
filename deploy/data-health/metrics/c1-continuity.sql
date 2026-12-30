-- C1, OTel and hook continuity: of the session-hours in the 7 days where a session made a model
-- call (a session-log call or an OTel call facet) and the session has records of the stream in
-- them, those with a record of the stream. The records are read from the range counts, which count
-- each session's records per hour under the id the normalizers give the session, as the calls name
-- it (a subagent's own id, a Codex span's conversation); raw hook bodies over 7 days exceed the
-- 300 MB cap. A record captured but not yet counted reads missing, which R0 shows apart, since it
-- grades raw records against those counted. Codex metric points name no session (grey).
WITH
    calls AS (
        SELECT DISTINCT splitByChar('.', stream)[1] AS harness, session_id, toStartOfHour(ts) AS hour
        FROM (
            SELECT stream, session_id, ts FROM core_llm_call
            WHERE ts >= {week_start} AND ts < {end}
            UNION ALL
            SELECT stream, session_id, ts FROM core_llm_call_otel
            WHERE ts >= {week_start} AND ts < {end}
        )
    ),
    session_records AS (
        SELECT {stream_label} AS label, splitByChar('.', stream)[1] AS harness, session_id,
            -- A metric point holds the export interval before it, 60 s by default, so a point early
            -- in an hour also records the hour before, and one after the window's end its last hour.
            if(startsWith(raw_table, 'raw_otel_metrics'), [ts, ifNull(first_ts, ts) - INTERVAL 60 SECOND], [ts]) AS times
        FROM core_pipeline_range
        WHERE stream IN ('claude-code.hook', 'codex.hook', 'claude-code.otel', 'codex.otel')
            AND raw_table IN ('raw_otel_logs', 'raw_otel_traces', 'raw_otel_metrics_sum', 'raw_otel_metrics_histogram', 'raw_otel_metrics_exponential_histogram',
                'raw_otel_metrics_gauge')
            AND session_id IS NOT NULL AND ts >= {week_start}
            AND ts < if(startsWith(raw_table, 'raw_otel_metrics'), {delayed_end}, {end})
    ),
    configured AS (
        SELECT DISTINCT label, harness, assumeNotNull(session_id) AS session_id
        FROM session_records
        WHERE (harness, session_id) IN (SELECT harness, session_id FROM calls)
    ),
    records AS (
        SELECT DISTINCT label, assumeNotNull(session_id) AS session_id, toStartOfHour(arrayJoin(times)) AS hour
        FROM session_records
    ),
    expected AS (
        SELECT configured.label AS label, calls.session_id AS session_id, calls.hour AS hour
        FROM calls
        INNER JOIN configured ON configured.harness = calls.harness AND configured.session_id = calls.session_id
    )
SELECT 'capture', 'C1 continuity', label, countIf(is_recorded), count(), {week_or_hour}
FROM (
    SELECT expected.label AS label, expected.hour AS hour, records.label IS NOT NULL AS is_recorded
    FROM expected
    LEFT JOIN records ON records.label = expected.label AND records.session_id = expected.session_id AND records.hour = expected.hour
)
GROUP BY GROUPING SETS ((label), (label, hour))
