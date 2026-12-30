-- The first hour has only ongoing turns. The second has missing ends, even
-- though each session or turn has a near match. The third has known ends.
INSERT INTO core_turn (event_id, ts, stream, session_id, start_time, end_time)
SELECT turn, started, 'claude-code.transcript', session, started,
    if(turn = 'inline', started + INTERVAL 1 MINUTE, NULL)
FROM values('turn String, session String, started DateTime64(9)',
    ('model', 'a', '2026-11-24 00:01:00'),
    ('tool', 'b', '2026-11-24 00:02:00'),
    ('result', 'c', '2026-11-24 00:03:00'),
    ('streamed', 'm', '2026-11-24 00:04:00'),
    ('early', 'd', '2026-11-24 01:01:00'),
    ('tenant', 'e', '2026-11-24 01:02:00'),
    ('session', 'f', '2026-11-24 01:03:00'),
    ('turn', 'g', '2026-11-24 01:04:00'),
    ('unlinked', 'h', '2026-11-24 01:05:00'),
    ('stream', 'i', '2026-11-24 01:06:00'),
    ('inline', 'j', '2026-11-24 02:01:00'),
    ('late', 'k', '2026-11-24 02:02:00'),
    ('superseded', 'l', '2026-11-24 02:03:00'),
    ('next', 'l', '2026-11-25 00:10:00'));

INSERT INTO core_llm_call (ts, stream, session_id, turn_id) VALUES
    ('2026-11-25 00:00:00', 'claude-code.transcript', 'a', 'model'),
    ('2026-11-25 00:01:00', 'claude-code.transcript', 'a', 'model'),
    ('2026-11-24 23:59:59.999999999', 'claude-code.transcript', 'd', 'early'),
    ('2026-11-25 00:01:00', 'claude-code.transcript', 'other', 'session'),
    ('2026-11-25 00:01:00', 'claude-code.transcript', 'g', 'other'),
    ('2026-11-25 00:01:00', 'claude-code.transcript', 'h', NULL),
    ('2026-11-25 00:01:00', 'codex.rollout', 'i', 'stream'),
    ('2026-11-25 00:01:00', 'claude-code.transcript', 'k', 'late'),
    ('2026-11-25 00:01:00', 'claude-code.transcript', 'l', 'superseded');

-- A streamed call keeps the first line's timestamp. Only the stop reaches the cutoff.
INSERT INTO core_llm_call (event_id, ts, stream, session_id, turn_id) VALUES
    ('call', '2026-11-24 23:59:00', 'claude-code.transcript', 'm', 'streamed');
INSERT INTO core_claude_code_llm_call_end (event_id, ts, stream, session_id, turn_id) VALUES
    ('call', '2026-11-25 00:00:00', 'claude-code.transcript', 'm', 'streamed'),
    ('early', '2026-11-24 23:59:59.999999999', 'claude-code.transcript', 'd', 'early');

INSERT INTO core_tool_call (ts, stream, session_id, turn_id) VALUES
    ('2026-11-25 00:00:00', 'claude-code.transcript', 'b', 'tool');
INSERT INTO core_tool_call (tenant_id, ts, stream, session_id, turn_id) VALUES
    ('00000000-0000-0000-0000-000000000001', '2026-11-25 00:01:00', 'claude-code.transcript', 'e', 'tenant');
INSERT INTO core_tool_call_end (ts, stream, session_id, turn_id, end_time) VALUES
    ('2026-11-25 00:01:00', 'claude-code.transcript', 'c', 'result', '2026-11-25 00:01:00');
INSERT INTO core_turn_end (ts, stream, session_id, turn_id, end_time) VALUES
    ('2026-11-25 00:02:00', 'claude-code.transcript', 'k', 'late', '2026-11-25 00:02:00');
