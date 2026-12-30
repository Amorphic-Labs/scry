-- Each hour isolates one reason to keep a named file. The first hour has four internal
-- requests, one of them the compaction of a subagent, and one matching request whose captured transcript overrides the inference.
INSERT INTO raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes)
SELECT toDateTime('2026-11-20 00:00:00') + toIntervalHour(hour)
        + toIntervalMillisecond(if(agent = 'last-caller-empty', 100, 0)),
    concat('{"session_id":"s","hook_event_name":"SubagentStop","agent_id":"', agent,
        '","agent_transcript_path":"/h/s/subagents/agent-', if(agent = 'bad-path', 'other', agent), '.jsonl"',
        ',"prompt_id":"', if(agent = 'second', 'shared', agent), '"',
        multiIf(agent = 'typed', ',"agent_type":"Explore"', agent = 'unknown', '', ',"agent_type":""'),
        if(agent IN ('answered', 'compacted', 'mismatch', 'no-answer'), ',"last_assistant_message":"ok"', ''), '}'),
    map('scry.hook_id', agent), map('scry.stream', 'claude-code.hook', 'scry.host', 'h')
FROM values('hour UInt8, agent String',
    (0, 'suggestion'), (0, 'answered'), (0, 'compacted'), (0, 'side-question'), (0, 'captured'),
    (1, 'typed'), (1, 'started'), (1, 'unknown'), (1, 'no-call'),
    (2, 'tenant'), (2, 'host'), (2, 'session'), (2, 'prompt'), (2, 'late'), (2, 'early'),
    (3, 'caller'), (3, 'source'), (3, 'no-id'), (3, 'bad-path'),
    (4, 'shared'), (4, 'second'), (4, 'competing'), (4, 'duplicate'), (4, 'retry'),
    (5, 'mismatch'), (5, 'no-answer'), (5, 'no-message'),
    (6, 'failed-agent'), (6, 'exhausted-agent'), (6, 'other-prompt'),
    (7, 'changed-body'), (7, 'changed-prompt'),
    (8, 'named-request'), (8, 'plain-request'), (9, 'named-response'), (9, 'plain-response'),
    (10, 'empty-name'), (11, 'repeated-name'),
    (12, 'repeated-caller'), (12, 'repeated-source'), (12, 'repeated-host'),
    (13, 'missing-prompt'), (14, 'no-prompt-proof'), (15, 'last-caller-empty'),
    (16, 'event-agent'), (17, 'span-agent'), (18, 'launched'), (19, 'resumed'), (20, 'sidechain'),
    (21, 'later-hook'), (22, 'later-event'), (23, 'later-span'));

INSERT INTO raw_otel_logs (Timestamp, Body, ResourceAttributes) VALUES
    ('2026-11-19 22:00:00', '{"session_id":"s","hook_event_name":"SubagentStart","agent_id":"started"}', {'scry.stream':'claude-code.hook','scry.host':'h'}),
    ('2026-11-20 00:55:00', '{"session_id":"s","hook_event_name":"PreCompact"}', {'scry.stream':'claude-code.hook'}),
    ('2026-11-20 01:00:00', '{"session_id":"s","hook_event_name":"SubagentStop","agent_transcript_path":"/h/agent-b.jsonl"}', {'scry.stream':'claude-code.hook'});

-- A request just before the window can explain a stop in it. A second request or stop
-- breaks the one-to-one match, even when the second request has a different source.
INSERT INTO raw_otel_logs (Timestamp, LogAttributes, ResourceAttributes)
WITH LogAttributes['scry.hook_id'] AS agent
SELECT Timestamp - toIntervalMillisecond(multiIf(agent = 'late', -1, agent = 'early' OR (agent = 'retry' AND copy = 1), 1000, 50)),
    map('event.name', 'api_request', 'session.id', if(agent = 'session', 'other', 's'),
        'prompt.id', if(agent = 'prompt', 'other', agent), 'agent_id', if(agent IN ('caller', 'compacted'), 'a', ''),
        'query_source', multiIf(agent = 'source' OR (agent = 'competing' AND copy = 2), 'main',
            agent IN ('answered', 'compacted'), 'compact', agent = 'side-question', 'side_question',
            'prompt_suggestion'),
        'request_id', multiIf(agent = 'no-id', '', agent = 'competing' AND copy = 2, 'other', agent = 'retry' AND copy = 3, 'third', agent)),
    map('scry.stream', 'claude-code.otel', 'scry.host', if(agent = 'host', 'other', 'h'),
        'scry.tenant_id', if(agent = 'tenant', '00000000-0000-0000-0000-000000000001', ''))
FROM raw_otel_logs
ARRAY JOIN multiIf(agent IN ('competing', 'duplicate'), [1, 2], agent = 'retry', [1, 2, 3], [1]) AS copy
WHERE stream = 'claude-code.hook' AND Timestamp >= toDateTime('2026-11-20 00:00:00')
    AND agent NOT IN ('', 'second', 'no-call', 'named-request', 'plain-request', 'empty-name', 'repeated-name')
    AND (Timestamp < toDateTime('2026-11-20 12:00:00') OR agent = 'missing-prompt');

-- The last attribute wins. A request without a prompt can compete with a known request,
-- but cannot prove a fileless stop on its own.
INSERT INTO raw_otel_logs (Timestamp, LogAttributes, ResourceAttributes)
WITH LogAttributes['scry.hook_id'] AS agent
SELECT Timestamp - INTERVAL 50 MILLISECOND,
    mapConcat(map('session.id', 's', 'event.name', 'api_request', 'request_id', concat(agent, '-request'),
            'query_source', 'prompt_suggestion'),
        if(agent IN ('missing-prompt', 'no-prompt-proof'), map(), map('prompt.id', agent)),
        multiIf(agent = 'repeated-caller', map('agent_id', '', 'agent_id', agent),
            agent = 'last-caller-empty', map('agent_id', agent, 'agent_id', ''),
            agent = 'repeated-source', map('query_source', 'main'),
            agent = 'missing-prompt', map('agent_id', agent), map())),
    mapConcat(map('scry.stream', 'claude-code.otel', 'scry.host', 'h'),
        if(agent = 'repeated-host', map('scry.host', 'other'), map()))
FROM raw_otel_logs WHERE stream = 'claude-code.hook' AND Timestamp >= toDateTime('2026-11-20 12:00:00')
    AND Timestamp < toDateTime('2026-11-21 00:00:00');

-- A record name can prove a request or reveal a reply missing from the stop.
-- A present event.name wins, including an empty value or the last of two copies.
INSERT INTO raw_otel_logs (Timestamp, EventName, LogAttributes, ResourceAttributes)
WITH LogAttributes['scry.hook_id'] AS agent
SELECT Timestamp - INTERVAL 50 MILLISECOND,
    multiIf(agent = 'plain-request', 'api_request', agent = 'plain-response', 'assistant_response',
        agent = 'named-response', 'claude_code.assistant_response', 'claude_code.api_request'),
    mapConcat(map('session.id', 's', 'prompt.id', agent, 'request_id', agent, 'query_source', 'prompt_suggestion'),
        multiIf(agent = 'empty-name', map('event.name', ''),
            agent = 'repeated-name', map('event.name', 'api_request', 'event.name', 'other'),
            agent IN ('named-response', 'plain-response'), map('response', 'ok'), map())),
    map('scry.stream', 'claude-code.otel', 'scry.host', 'h')
FROM raw_otel_logs WHERE stream = 'claude-code.hook' AND Timestamp >= toDateTime('2026-11-20 08:00:00')
    AND Timestamp < toDateTime('2026-11-20 12:00:00');

INSERT INTO raw_otel_logs (Timestamp, LogAttributes, ResourceAttributes)
SELECT Timestamp, mapUpdate(LogAttributes, map('event.name', 'assistant_response',
    'response', if(LogAttributes['request_id'] = 'mismatch', 'different', 'ok'))), ResourceAttributes
FROM raw_otel_logs WHERE stream = 'claude-code.otel' AND LogAttributes['request_id'] IN ('answered', 'compacted', 'mismatch', 'no-message');

-- A retry after a lost acknowledgement repeats the original stop exactly.
-- Two payloads for one hook ID are conflicting evidence, even if only one joins.
INSERT INTO raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes)
WITH LogAttributes['scry.hook_id'] AS agent
SELECT Timestamp, multiIf(
        agent = 'changed-body', replaceOne(Body, '}', ',"stop_hook_active":true}'),
        agent = 'changed-prompt', replaceOne(Body, '"prompt_id":"changed-prompt"', '"prompt_id":"other"'),
        Body), LogAttributes, ResourceAttributes
FROM raw_otel_logs WHERE stream = 'claude-code.hook' AND agent IN ('suggestion', 'answered', 'changed-body', 'changed-prompt');

INSERT INTO raw_otel_logs (Timestamp, LogAttributes, ResourceAttributes) VALUES
    ('2026-11-20 00:00:00', {'scry.file':'agent-captured.jsonl.zst'}, {'scry.stream':'claude-code.transcript'}),
    ('2026-11-20 02:00:00', {'scry.file':'agent-tenant.jsonl'}, {'scry.stream':'claude-code.transcript','scry.tenant_id':'00000000-0000-0000-0000-000000000001'});

-- API activity with the same agent ID in another session or tenant proves nothing here.
INSERT INTO raw_otel_logs (Timestamp, LogAttributes, ResourceAttributes) VALUES
    ('2026-11-19 22:00:00', {'event.name':'api_request','session.id':'other','agent_id':'suggestion'},
        {'scry.stream':'claude-code.otel'}),
    ('2026-11-19 22:00:00', {'event.name':'api_error','session.id':'s','agent_id':'answered'},
        {'scry.stream':'claude-code.otel','scry.tenant_id':'00000000-0000-0000-0000-000000000001'});

-- Neither an unrelated hook nor a span in another session identifies these agents.
INSERT INTO raw_otel_logs (Timestamp, Body, ResourceAttributes) VALUES
    ('2026-11-19 19:00:00', '{"session_id":"other","hook_event_name":"PreToolUse","agent_id":"named-request"}',
        {'scry.stream':'claude-code.hook'}),
    ('2026-11-19 19:00:00', '{"session_id":"s","hook_event_name":"PermissionRequest","agent_id":"plain-request"}',
        {'scry.stream':'claude-code.hook','scry.tenant_id':'00000000-0000-0000-0000-000000000001'});
INSERT INTO raw_otel_traces (Timestamp, SpanAttributes, ResourceAttributes) VALUES
    ('2026-11-19 19:00:00', {'session.id':'other','gen_ai.conversation.id':'span-agent'}, {'scry.stream':'claude-code.otel'});

-- Neither another parent or tenant nor an ambiguous result identifies the stopped agent.
INSERT INTO raw_otel_logs (Timestamp, Body, ResourceAttributes) VALUES
    ('2026-11-20 12:00:00', '{"sessionId":"other","type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a"}]},"toolUseResult":{"agentId":"launched"}}',
        {'scry.stream':'claude-code.transcript'}),
    ('2026-11-20 12:00:00', '{"sessionId":"s","type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b"}]},"toolUseResult":{"resumedAgentId":"resumed"}}',
        {'scry.stream':'claude-code.transcript','scry.tenant_id':'00000000-0000-0000-0000-000000000001'}),
    ('2026-11-20 12:00:00', '{"sessionId":"s","type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c"},{"type":"tool_result","tool_use_id":"d"}]},"toolUseResult":{"agentId":"launched"}}',
        {'scry.stream':'claude-code.transcript'}),
    ('2026-11-20 12:00:00', '{"sessionId":"s","type":"user","agentId":"sidechain","isSidechain":false}',
        {'scry.stream':'claude-code.transcript'});

-- Codex keeps its own compaction window.
INSERT INTO raw_otel_logs (Timestamp, Body, ResourceAttributes) VALUES
    ('2026-11-20 06:00:00', '{"session_id":"x","hook_event_name":"PreCompact"}', {'scry.stream':'codex.hook'}),
    ('2026-11-20 06:05:00', '{"session_id":"x","hook_event_name":"SubagentStop","agent_transcript_path":"fork.jsonl"}', {'scry.stream':'codex.hook'}),
    ('2026-11-20 06:11:00', '{"session_id":"x","hook_event_name":"SubagentStop","agent_transcript_path":"child.jsonl"}', {'scry.stream':'codex.hook'});
