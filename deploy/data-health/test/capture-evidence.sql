-- Cursor can send hooks to the Claude Code endpoint. Only the six complete envelopes leave
-- log coverage. Their range counts have no Claude Code calls to check for continuity.
INSERT INTO raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes)
SELECT '2026-11-07 07:00:00', concat('{"hook_event_name":"', event, '","session_id":"', name,
    '","transcript_path":"', name, '.jsonl","agent_transcript_path":"agent-', name, '.jsonl",',
    '"conversation_id":"c","generation_id":"g","cursor_version":"1.0.0","workspace_roots":', roots, extra, '}'),
    map('scry.hook_id', if(name = 'no-id', '', name)), map('scry.stream', 'claude-code.hook')
FROM values('name String, event String, roots String, extra String',
    ('begin', 'sessionStart', '["/work"]', ''), ('prompt', 'beforeSubmitPrompt', '["/work"]', ''),
    ('pre', 'preToolUse', '["/work"]', ''), ('post', 'postToolUse', '["/work"]', ''),
    ('stop', 'stop', '["/work"]', ',"extra":1,"extra":2'), ('end', 'sessionEnd', '["/work"]', ',"prompt_id":null'),
    ('unknown', 'newEvent', '["/work"]', ''), ('mixed', 'stop', '["/work"]', ',"prompt_id":"p"'),
    ('no-id', 'stop', '["/work"]', ''), ('no-roots', 'sessionEnd', '[]', ''),
    ('bad-root', 'postToolUse', '["/work",1]', ''), ('duplicate', 'stop', '["/work"]', ',"generation_id":""'));

INSERT INTO core_pipeline_range (session_id, ts, stream, raw_table, record_kind, skipped_count_by_rule)
SELECT substring(SHA256(concat('session', char(31), 'claude-code', char(31), JSONExtractString(Body, 'session_id'))), 1, 16),
    Timestamp, stream, 'raw_otel_logs', concat('cursor/', JSONExtractString(Body, 'hook_event_name')), map('cursor_hook', 1)
FROM raw_otel_logs WHERE stream = 'claude-code.hook' AND Timestamp = '2026-11-07 07:00:00'
    AND JSONExtractString(Body, 'session_id') IN ('begin', 'prompt', 'pre', 'post', 'stop', 'end');

-- One hundred captured sessions reach the grading floor. A temporary session must not lower
-- their grade, even with repeated calls and repeated starts on the same trace.
INSERT INTO core_llm_call_otel (event_id, ts, stream, session_id)
SELECT toFixedString(native, 16), '2026-11-16 01:00:00', 'codex.otel',
    substring(SHA256(concat('session', char(31), 'codex', char(31), native)), 1, 16)
FROM (SELECT concat('saved-', toString(number)) AS native FROM numbers(100));

INSERT INTO raw_otel_logs (Timestamp, LogAttributes, ResourceAttributes)
SELECT '2026-11-16 01:00:00', map('scry.file', concat('rollout-2026-11-16T01-00-00-saved-', toString(number),
    if(number = 0, '_rollout-2.jsonl.zst', '.jsonl'))),
    map('scry.stream', 'codex.rollout') FROM numbers(100);

INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id)
SELECT toUUID('00000000-0000-0000-0000-000000000000'), toFixedString(concat(native, toString(hour)), 16),
    toDateTime('2026-11-16 00:00:00') + toIntervalHour(hour), 'codex.otel',
    substring(SHA256(concat('session', char(31), 'codex', char(31), native)), 1, 16)
FROM values('hour UInt8, native String',
    (1, 'temporary'), (2, 'temporary'), (2, 'hook'), (2, 'child'),
    (3, 'missing'), (3, 'empty'), (3, 'shared'), (3, 'bad-flag'), (3, 'wrong-event'), (3, 'late'),
    (4, 'both'), (4, 'resumed'), (4, 'named'), (4, 'persistent'), (4, 'mixed-hooks'),
    (5, 'no-path'), (5, 'bad-path'), (5, 'other-span'), (5, 'root'), (5, 'no-child'), (5, 'partial'),
    (5, 'duplicated'), (5, '123'), (5, 'thread'), (5, 'named-child'),
    (2, 'matching'), (7, 'parent'), (7, 'mixed-spans'), (7, 'span-only'), (7, 'event-only'), (7, 'nested'))
UNION ALL
-- The other tenant has neither the first tenant's rollout nor its temporary evidence.
SELECT toUUID('00000000-0000-0000-0000-000000000001'), toFixedString(native, 16),
    toDateTime('2026-11-16 06:00:00'), 'codex.otel',
    substring(SHA256(concat('session', char(31), 'codex', char(31), native)), 1, 16)
FROM (SELECT arrayJoin(['saved-0', 'temporary', 'hook']) AS native);

-- The session named empty restarts without a trace id after its hook reported no rollout.
INSERT INTO raw_otel_logs (Timestamp, TraceId, SpanId, LogAttributes, ResourceAttributes)
SELECT if(trace = '', '2026-11-16 02:00:00', '2026-11-09 00:00:00'), trace,
    if(trace IN ('match', 'helper', 'mixed'), '', 'init'),
    map('event.name', if(native = 'wrong-event', 'codex.user_prompt', 'codex.conversation_starts'), 'conversation.id', native),
    map('scry.stream', 'codex.otel')
FROM values('trace String, native String',
    ('temp', 'temporary'), ('temp', 'temporary'), ('missing', 'missing'), ('', 'empty'),
    ('shared', 'shared'), ('shared', 'another'), ('bad', 'bad-flag'), ('prompt', 'wrong-event'),
    ('late', 'late'), ('both', 'both'), ('first', 'resumed'), ('second', 'resumed'),
    ('named', 'named'), ('persistent', 'persistent'), ('other', 'other-span'), ('saved', 'saved-0'),
    ('open', 'partial'), ('resume', 'partial'), ('match', 'matching'), ('match', 'matching'), ('helper', 'parent'),
    ('mixed', 'mixed-spans'), ('sibling', 'span-only'), ('event', 'event-only'), ('nested', 'nested'));

-- A helper can share a trace even if its conversation start never arrived.
INSERT INTO raw_otel_logs (Timestamp, TraceId, LogAttributes, ResourceAttributes)
VALUES ('2026-11-09 00:00:00', 'event', {'event.name': 'codex.user_prompt', 'conversation.id': 'helper'},
    {'scry.stream': 'codex.otel'});

INSERT INTO raw_otel_traces (Timestamp, TraceId, SpanName, ResourceAttributes,
    `Events.Timestamp`, `Events.Name`, `Events.Attributes`)
VALUES ('2026-11-09 00:00:00', 'nested', 'code_mode.grpc.callback', {'scry.stream': 'codex.otel'},
    ['2026-11-09 00:00:00'], ['codex.code_mode.nested_tool_dispatched'],
    [{'conversation.id': 'helper', 'turn_id': 't', 'call_id': 'c', 'cell.id': '1'}]);

INSERT INTO raw_otel_traces (Timestamp, TraceId, SpanName, SpanAttributes, ResourceAttributes)
SELECT '2026-11-09 00:00:00', trace, name,
    map('conversation.id', native, 'session_init.ephemeral', 'true'), map('scry.stream', 'codex.otel')
FROM values('trace String, native String, name String',
    ('match', 'matching', 'session_init.thread_persistence'),
    ('helper', 'helper', 'session_init.thread_persistence'),
    ('mixed', 'mixed-spans', 'session_init.thread_persistence'),
    ('mixed', 'helper', 'session_init.thread_persistence'),
    ('sibling', 'helper', 'try_run_sampling_request'));

INSERT INTO raw_otel_traces (Timestamp, TraceId, ParentSpanId, SpanName, SpanAttributes, ResourceAttributes)
SELECT if(trace = 'late', '2026-11-17 00:00:00', '2026-11-09 00:00:00'), trace, 'init', 'session_init.thread_persistence',
    map('session_init.ephemeral', flag), map('scry.stream', 'codex.otel',
        'scry.tenant_id', if(trace = 'other', '00000000-0000-0000-0000-000000000001', ''))
FROM values('trace String, flag String',
    ('temp', 'true'), ('', 'true'), ('shared', 'true'), ('bad', '1'), ('prompt', 'true'), ('late', 'true'),
    ('both', 'true'), ('both', 'false'), ('first', 'true'), ('second', 'false'), ('named', 'true'),
    ('persistent', 'false'), ('other', 'true'), ('saved', 'true'), ('open', 'true'),
    ('sibling', 'true'), ('event', 'true'), ('nested', 'true'));

INSERT INTO raw_otel_logs (Timestamp, Body, ResourceAttributes)
SELECT '2026-11-16 01:00:00', body, map('scry.stream', 'codex.hook')
FROM values('body String',
    ('{"session_id":"hook","transcript_path":null}'),
    ('{"session_id":"empty","transcript_path":null}'),
    ('{"session_id":"root","agent_id":"child","hook_event_name":"SubagentStop","transcript_path":"root.jsonl","agent_transcript_path":null}'),
    ('{"session_id":"root","transcript_path":null}'),
    ('{"session_id":"no-child","hook_event_name":"SubagentStop","agent_transcript_path":null}'),
    ('{"session_id":"named-child","transcript_path":null}'),
    ('{"session_id":"root","hook_event_name":"SubagentStop","agent_transcript_path":"rollout-2026-11-16T01-00-00-named-child.jsonl"}'),
    ('{"session_id":"thread","transcript_path":null}'),
    ('{"session_id":"tree","hook_event_name":"PreToolUse","transcript_path":"rollout-2026-11-16T01-00-00-thread.jsonl"}'),
    ('{"session_id":"named","transcript_path":"named.jsonl"}'),
    ('{"session_id":"persistent","transcript_path":""}'),
    ('{"session_id":"mixed-hooks","transcript_path":null}'),
    ('{"session_id":"mixed-hooks","transcript_path":"kept.jsonl"}'),
    ('{"session_id":"duplicated","transcript_path":null,"transcript_path":"kept.jsonl"}'),
    ('{"session_id":123,"transcript_path":null}'),
    ('{"session_id":"no-path"}'), ('{"session_id":"bad-path","transcript_path":false}'));

-- Only unstamped transcript routes without a version key leave the denominator.
INSERT INTO raw_otel_logs (Timestamp, Body, ResourceAttributes) VALUES
    ('2026-11-16 01:00:00', '{"type":"api-request-route"}', {'scry.stream':'claude-code.transcript'}),
    ('2026-11-16 02:00:00', '{"type":"api-request-route"}', {'scry.stream':'claude-code.transcript','scry.harness_version':'2.1.346'}),
    ('2026-11-16 02:00:00', '{"type":"api-request-route","version":"2.1.346"}', {'scry.stream':'claude-code.transcript'}),
    ('2026-11-16 02:00:00', '{"type":"api-request-route","version":false}', {'scry.stream':'claude-code.transcript'}),
    ('2026-11-16 03:00:00', '{"type":"api-request-route","version":""}', {'scry.stream':'claude-code.transcript'}),
    ('2026-11-16 02:00:00', '{"type":"user"}', {'scry.stream':'claude-code.transcript'}),
    ('2026-11-16 02:00:00', '{"type":"api-request-route"}', {'scry.stream':'claude-code.otel'});
