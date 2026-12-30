-- The fields no column reads that the 7 days recorded: stream label, stream, raw table, record kind
-- and path. undeclared-fields.awk counts them for K2. A stream with no record in the window is left
-- out, so its cell still reads "no records".
SELECT DISTINCT {stream_label}, stream, raw_ref.table AS raw_table, record_kind, path
FROM core_content_extra_fields
WHERE ts >= {week_start} AND ts < {end}
    AND (stream, raw_table) IN (SELECT stream, raw_table FROM core_pipeline_range WHERE ts >= {start} AND ts < {end})
