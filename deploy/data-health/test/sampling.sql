-- Only the first two traces qualify as unavailable. Reuse span IDs across
-- traces, and put the try and the response on opposite sides of the cutoff.
INSERT INTO core_llm_call (ts, stream, session_id)
VALUES ('2026-12-07 23:59:59', 'codex.rollout', toFixedString('session', 16));

INSERT INTO raw_otel_traces (Timestamp, ResourceAttributes, TraceId, SpanId, ParentSpanId, SpanName, SpanAttributes)
SELECT multiIf(n >= 15, '2026-12-08 00:01:00', role = 'try', '2026-11-30 23:59:59', role = 'response', '2026-12-08 00:00:00',
        n <= 2, '2026-12-01 00:00:00', '2026-12-07 23:59:59'),
    map('scry.stream', 'codex.otel'), leftPad(toString(n), 32, '0'),
    leftPad(toString(indexOf(['try','sample','stream','response','second','sibling'], role)), 16, '0'),
    multiIf(role = 'try' AND n BETWEEN 15 AND 17, leftPad(toString(n - 14), 16, '0'),
        role = 'try' OR n = 9, '', role = 'response', '0000000000000003', '0000000000000001'),
    multiIf(role = 'try', 'try_run_sampling_request', role = 'response', 'handle_responses',
        role IN ('sample','sibling'), 'codex.sampling', 'receiving_stream'),
    multiIf(role = 'try', map('turn_id','turn'), role = 'sample', map('conversation.id','session','turn.id','turn'),
        role != 'response' OR n = 2, map(), n = 5, map('gen_ai.usage.output_tokens','bad'),
        map('gen_ai.usage.input_tokens','3','gen_ai.usage.cache_read.input_tokens','1','gen_ai.usage.output_tokens','2'))
FROM values('n UInt8, roles Array(String)',
    (1, ['sample']),
    (2, ['try','sample','stream','response']),
    (3, ['try','sample','stream','response']),
    (4, ['try','sample','stream','response']),
    (5, ['try','sample','stream','response']),
    (6, ['try','sample','stream','second']),
    (7, ['try','sample','stream','sibling']),
    (8, ['try','sample','stream']),
    (9, ['sample']),
    (10, ['sample']),
    (11, ['sample']),
    (12, ['try','sample']),
    (13, ['try','sample','stream']),
    (14, ['try','sample','stream']),
    (15, ['try','sample','stream']),
    (16, ['try','sample','stream']),
    (17, ['try','sample','stream']),
    (18, ['try','sample','stream']))
ARRAY JOIN roles AS role;

-- Trace 8 lost its try and stream during normalization. Trace 7's second
-- sampling child names no session. Trace 14 has conflicting turn IDs.
-- In the next week a try points to itself (15), its sample (16), or its
-- receiver (17). Only raw shows 16's cycle. Only core shows 18's cycle.
INSERT INTO core_codex_llm_call_span
    (event_id, ts, stream, raw_ref, session_id, turn_id, kind, trace_id, span_id, parent_span_id, start_time, end_time)
SELECT toFixedString(concat('span-', toString(toUInt32(TraceId)), '-', right(SpanId, 1)), 16), Timestamp,
    stream, ('raw_otel_traces', 0, 0), if(right(SpanId, 1) = '2', toFixedString('session', 16), NULL),
    multiIf(toUInt32(TraceId) = 14 AND SpanName = 'try_run_sampling_request', toFixedString('other', 16),
        SpanName IN ('try_run_sampling_request','codex.sampling'), toFixedString('turn', 16), NULL),
    if(SpanName = 'handle_responses', 'handle_responses_usage', SpanName),
    TraceId, SpanId, multiIf(SpanName = 'try_run_sampling_request' AND toUInt32(TraceId) = 16, NULL,
        SpanName = 'try_run_sampling_request' AND toUInt32(TraceId) = 18, '0000000000000002',
        nullIf(ParentSpanId, '')), Timestamp, Timestamp + INTERVAL 1 SECOND
FROM raw_otel_traces
WHERE stream = 'codex.otel' AND Timestamp >= '2026-11-30 23:59:59'
    AND (SpanName != 'handle_responses' OR toUInt32(TraceId) = 3)
    AND (toUInt32(TraceId) != 8 OR SpanName = 'codex.sampling');

-- Trace 13 has a stored usage child even though raw lacks the response.
INSERT INTO core_codex_llm_call_span
SELECT * REPLACE (leftPad('13', 32, '0') AS trace_id, toFixedString('span-13-4', 16) AS event_id)
FROM core_codex_llm_call_span AS source WHERE source.event_id = toFixedString('span-3-4', 16);

-- Same trace and span IDs in another tenant must not supply usage.
INSERT INTO raw_otel_traces (Timestamp, ResourceAttributes, TraceId, SpanId, ParentSpanId, SpanName, SpanAttributes)
SELECT Timestamp, map('scry.stream','codex.otel','scry.tenant_id','00000000-0000-0000-0000-000000000001'),
    leftPad('2', 32, '0'), SpanId, ParentSpanId, SpanName, SpanAttributes
FROM raw_otel_traces WHERE TraceId = leftPad('3', 32, '0') AND SpanName = 'handle_responses';

INSERT INTO core_link (linker, linker_version, unit, generation, kind, child_event_id) VALUES
    ('codex.span', 1, 'sampling', 1, 'batch', 'sampling'),
    ('codex.span', 1, 'sampling', 1, 'span_of', 'span-1-2');
INSERT INTO core_link (linker, linker_version, unit, generation, kind, child_event_id) VALUES
    ('codex.span', 1, 'sampling', 2, 'batch', 'sampling'),
    ('codex.span', 1, 'sampling', 2, 'flagged_span', 'span-10-2'),
    ('codex.span', 1, 'sampling', 2, 'span_of', 'span-11-2');

-- Reach the grading floor with linked children in the same hour.
INSERT INTO core_codex_llm_call_span (event_id, ts, stream, raw_ref, session_id, kind)
SELECT MD5(toString(number)), '2026-12-07 23:59:59', 'codex.otel', ('raw_otel_traces', 0, 0),
    toFixedString('session', 16), 'codex.sampling' FROM numbers(88);
INSERT INTO core_link (linker, linker_version, unit, generation, kind, child_event_id)
SELECT 'codex.span', 1, toFixedString('linked', 16), 1, if(number = 88, 'batch', 'span_of'), MD5(toString(number))
FROM numbers(89);
