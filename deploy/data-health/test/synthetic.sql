-- Synthetic rows for the metric queries over the test window, 2026-11-06 23:00Z to 2026-11-07
-- 23:00Z. Claude Code session s-1 has a compaction request just before 05:05 and an assistant
-- transcript entry at 05:30. Its subagent a-1 makes a call at 05:20. The Codex rollout for
-- x-1 records calls in this window and on November 4, within the seven days that Codex link
-- and session metrics read. Session y-1 keeps no rollout. See metrics.tsv for the expected readings.

-- Raw: a turn hook naming the main log, bookend and compaction hooks naming logs never written,
-- and a subagent stop naming a log that was.
INSERT INTO raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes, InsertTime) VALUES
    ('2026-11-07 05:30:00', '{"session_id":"s-1","hook_event_name":"Stop","transcript_path":"/h/s-1.jsonl"}', {}, {'scry.stream': 'claude-code.hook'}, '2026-11-07 05:30:01'),
    ('2026-11-07 05:31:00', '{"session_id":"s-2","hook_event_name":"SessionEnd","transcript_path":"/h/s-2.jsonl"}', {}, {'scry.stream': 'claude-code.hook'}, '2026-11-07 05:31:01'),
    ('2026-11-07 05:00:00', '{"session_id":"s-1","hook_event_name":"PreCompact","transcript_path":"/h/s-1.jsonl"}', {}, {'scry.stream': 'claude-code.hook'}, '2026-11-07 05:00:01'),
    ('2026-11-07 05:05:00', '{"session_id":"s-1","hook_event_name":"SubagentStop","agent_transcript_path":"/h/s-1/subagents/agent-b.jsonl","agent_id":"b","agent_type":"","prompt_id":"p"}',
        {'scry.hook_id': 'stop-b'}, {'scry.stream': 'claude-code.hook', 'scry.host': 'h'}, '2026-11-07 05:05:01'),
    ('2026-11-07 05:20:00', '{"session_id":"s-1","agent_id":"a-1","hook_event_name":"PreToolUse"}', {}, {'scry.stream': 'claude-code.hook'}, '2026-11-07 05:20:01'),
    ('2026-11-07 05:40:00', '{"session_id":"s-1","hook_event_name":"SubagentStop","agent_transcript_path":"/h/agent-a.jsonl"}', {}, {'scry.stream': 'claude-code.hook'}, '2026-11-07 05:40:01'),
    ('2026-11-07 05:04:59.950', '', {'session.id': 's-1', 'prompt.id': 'p', 'event.name': 'api_request', 'query_source': 'compact', 'request_id': 'r'},
        {'scry.stream': 'claude-code.otel', 'scry.host': 'h', 'service.version': '2.1.312'}, '2026-11-07 05:05:01.950'),
    ('2026-11-07 05:30:00', '{"type":"assistant"}', {'scry.file': '/config/projects/p/s-1.jsonl', 'scry.offset': '0'}, {'scry.stream': 'claude-code.transcript', 'scry.harness_version': '2.1.312'}, '2026-11-07 05:30:03'),
    ('2026-11-07 05:29:00', '{"type":"custom-title"}', {'scry.file': '/config/projects/p/s-1.jsonl', 'scry.offset': '21'}, {'scry.stream': 'claude-code.transcript'}, '2026-11-07 05:30:03'),
    ('2026-11-07 05:35:00', '{"type":"user"}', {'scry.file': '/config/projects/p/s-1/subagents/agent-a.jsonl.zst', 'scry.offset': '0'}, {'scry.stream': 'claude-code.transcript'}, '2026-11-07 05:35:04');

INSERT INTO raw_otel_traces (Timestamp, SpanAttributes, ResourceAttributes, Duration, InsertTime) VALUES
    ('2026-11-07 05:30:00', {'session.id': 's-1'}, {'scry.stream': 'claude-code.otel', 'service.version': '2.1.312'}, 2000000000, '2026-11-07 05:30:05');

INSERT INTO raw_otel_metrics_sum (TimeUnix, Attributes, ResourceAttributes, InsertTime) VALUES
    ('2026-11-07 05:30:00', {'session.id': 's-1'}, {'scry.stream': 'claude-code.otel', 'service.version': '2.1.312'}, '2026-11-07 05:30:00');

INSERT INTO raw_otel_metrics_gauge (TimeUnix, ResourceAttributes, InsertTime) VALUES
    ('2026-11-07 05:20:00', {'scry.stream': 'claude-code.otel'}, '2026-11-07 05:21:40'),
    ('2026-11-07 05:30:00', {'scry.stream': 'scry.agent'}, '2026-11-07 05:30:00'),
    ('2026-11-07 05:30:10', {'scry.stream': 'scry.agent'}, '2026-11-07 05:30:10'),
    ('2026-11-07 05:41:00', {'scry.stream': 'scry.collector'}, '2026-11-07 05:41:00');

-- Normalize: the transcript's records counted, one kind mapping nothing and an untested version
-- mapping all of its; s-1's hook records of an untested version, one unmapped, and a-1's hook
-- under a-1; s-1's OTel compactions, skipped by a named rule but one, which failed, and its span
-- and metric point; x-1's and y-1's hooks, the stop of x-1's subagent x-2 under x-2, and x-1's
-- OTel event and span, and a Codex hook record counted at 07:00, an hour raw holds none of; two
-- undeclared fields three days ago, one of them in an array whose other fields are declared, beside
-- a dropped field, one under a declared gap, and undeclared ones from before the 7 days and of a
-- stream with no record in the window.
INSERT INTO core_pipeline_range (session_id, ts, stream, raw_table, record_kind, mapped_count, skipped_count_by_rule, unmapped_count, untested_version_count) VALUES
    (NULL, '2026-11-07 05:30:00', 'claude-code.transcript', 'raw_otel_logs', 'assistant', 2, {}, 0, 1),
    (NULL, '2026-11-07 05:30:00', 'claude-code.transcript', 'raw_otel_logs', 'custom-title', 0, {}, 1, 0),
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-07 05:30:00', 'claude-code.hook', 'raw_otel_logs', 'Stop', 4, {}, 1, 5),
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 'a-1')), 1, 16), '2026-11-07 05:20:00', 'claude-code.hook', 'raw_otel_logs', 'PreToolUse', 1, {}, 0, 0),
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-07 05:30:00', 'claude-code.otel', 'raw_otel_logs', 'compaction', 0, {'transcript_copy': 3}, 1, 0),
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-07 05:30:00', 'claude-code.otel', 'raw_otel_traces', 'span', 1, {}, 0, 0),
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-07 05:30:00', 'claude-code.otel', 'raw_otel_metrics_sum', 'metric', 1, {}, 0, 0),
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 'a-1')), 1, 16), '2026-11-07 05:20:00', 'claude-code.otel', 'raw_otel_metrics_gauge', 'gauge', 1, {}, 0, 0),
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-1')), 1, 16), '2026-11-07 05:30:00', 'codex.hook', 'raw_otel_logs', 'Stop', 1, {}, 0, 0),
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'y-1')), 1, 16), '2026-11-07 05:30:00', 'codex.hook', 'raw_otel_logs', 'Stop', 1, {}, 0, 0),
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-2')), 1, 16), '2026-11-07 05:45:00', 'codex.hook', 'raw_otel_logs', 'SubagentStop', 1, {}, 0, 0),
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-1')), 1, 16), '2026-11-07 05:30:00', 'codex.otel', 'raw_otel_logs', 'event', 1, {}, 0, 0),
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-1')), 1, 16), '2026-11-07 05:30:00', 'codex.otel', 'raw_otel_traces', 'span', 1, {}, 0, 0),
    (NULL, '2026-11-07 07:00:00', 'codex.hook', 'raw_otel_logs', 'Stop', 1, {}, 0, 0);

INSERT INTO core_content_extra_fields (ts, stream, raw_ref, record_kind, path) VALUES
    ('2026-11-04 05:30:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), 'assistant', 'undeclared.path'),
    ('2026-11-04 05:30:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), 'assistant', 'message.usage.iterations[].brand_new'),
    ('2026-11-07 05:30:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), 'user', 'mergedSendUuids'),
    ('2026-11-07 05:30:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), 'assistant', 'quotaLimits[].kind'),
    ('2026-10-30 05:30:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), 'assistant', 'undeclared.before'),
    ('2026-11-04 05:30:00', 'claude-code.quota', ('raw_otel_logs', 0, 0), 'usage', 'undeclared.path');

-- Core rows: a call with its facet and line, a-1's call with its line, a summary call no link
-- names, a tool call that ended, a subagent its call reached, and a root turn that ended.
INSERT INTO core_llm_call (event_id, ts, stream, session_id, start_time, status, request_id) VALUES
    (toFixedString('call-1', 16), '2026-11-07 05:30:00', 'claude-code.transcript', substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-07 05:30:00', 'ok', 'r-1'),
    (toFixedString('summary-1', 16), '2026-11-07 05:30:00', 'claude-code.otel', substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-07 05:30:00', 'ok', 'r-2'),
    (toFixedString('a-call-1', 16), '2026-11-07 05:20:00', 'claude-code.transcript', substring(SHA256(concat('session', char(31), 'claude-code', char(31), 'a-1')), 1, 16), '2026-11-07 05:20:00', 'ok', 'r-6');

INSERT INTO core_llm_call_otel (event_id, ts, stream, session_id) VALUES
    (toFixedString('call-1', 16), '2026-11-07 05:30:00', 'claude-code.otel', substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16)),
    (toFixedString('a-facet-1', 16), '2026-11-07 05:35:00', 'claude-code.otel', substring(SHA256(concat('session', char(31), 'claude-code', char(31), 'a')), 1, 16));

INSERT INTO core_llm_call_line (session_id, llm_call_id, ts, linker_version, generation) VALUES
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), toFixedString('call-1', 16), '2026-11-07 05:30:00', 1, 1),
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 'a-1')), 1, 16), toFixedString('a-call-1', 16), '2026-11-07 05:20:00', 1, 1);

INSERT INTO core_tool_call (event_id, ts, stream, session_id, start_time, end_time, status, native_id, name, kind) VALUES
    (toFixedString('tool-1', 16), '2026-11-07 05:30:00', 'claude-code.transcript', toFixedString('s-1', 16), '2026-11-07 05:30:00', '2026-11-07 05:30:01', 'ok', 'toolu_1', 'Agent', 'builtin');

INSERT INTO core_tool_call_end (event_id, ts, stream, session_id, end_time, status, spawned_session_id) VALUES
    (toFixedString('tool-1', 16), '2026-11-07 05:30:01', 'claude-code.transcript', toFixedString('s-1', 16), '2026-11-07 05:30:01', 'ok', toFixedString('agent-a', 16));

INSERT INTO core_session (event_id, ts, stream, native_id, harness, relation) VALUES
    (toFixedString('agent-a', 16), '2026-11-07 05:35:00', 'claude-code.transcript', 'agent-a', 'claude-code', 'subagent');

-- One Workflow call ran agents 1 and 2 of run wf_1; no call of s-1 names agent 3's run, which only
-- another session's call names.
INSERT INTO core_tool_call_end (event_id, ts, stream, session_id, end_time, status, attributes) VALUES
    (toFixedString('workflow-1', 16), '2026-11-07 05:35:30', 'claude-code.transcript', toFixedString('s-1', 16), '2026-11-07 05:35:30', 'ok', {'claude-code.workflow_run_id': 'wf_1'}),
    (toFixedString('workflow-2', 16), '2026-11-07 05:35:30', 'claude-code.transcript', toFixedString('s-2', 16), '2026-11-07 05:35:30', 'ok', {'claude-code.workflow_run_id': 'wf_2'});
INSERT INTO core_session (event_id, ts, stream, native_id, harness, relation, parent_session_id, attributes) VALUES
    (toFixedString('wf-agent-1', 16), '2026-11-07 05:36:00', 'claude-code.transcript', 'wf-agent-1', 'claude-code', 'subagent', toFixedString('s-1', 16), {'claude-code.workflow_run_id': 'wf_1'}),
    (toFixedString('wf-agent-2', 16), '2026-11-07 05:36:00', 'claude-code.transcript', 'wf-agent-2', 'claude-code', 'subagent', toFixedString('s-1', 16), {'claude-code.workflow_run_id': 'wf_1'}),
    (toFixedString('wf-agent-3', 16), '2026-11-07 05:36:00', 'claude-code.transcript', 'wf-agent-3', 'claude-code', 'subagent', toFixedString('s-1', 16), {'claude-code.workflow_run_id': 'wf_2'});

-- A superseding prompt just beyond the window ends its own session's turn only.
INSERT INTO core_turn (event_id, ts, stream, session_id, start_time, end_time, status, native_id) VALUES
    (toFixedString('turn-1', 16), '2026-11-07 05:30:00', 'claude-code.transcript', toFixedString('s-1', 16), '2026-11-07 05:30:00', NULL, 'ok', 'turn-1'),
    (toFixedString('inline', 16), '2026-11-07 05:31:00', 'claude-code.transcript', toFixedString('s-2', 16), '2026-11-07 05:31:00', '2026-11-07 05:32:00', 'ok', 'inline'),
    (toFixedString('open', 16), '2026-11-07 05:32:00', 'claude-code.transcript', toFixedString('s-3', 16), '2026-11-07 05:32:00', NULL, 'unknown', 'open'),
    (toFixedString('steered', 16), '2026-11-07 05:33:00', 'claude-code.transcript', toFixedString('s-4', 16), '2026-11-07 05:33:00', NULL, 'unknown', 'steered'),
    (toFixedString('later', 16), '2026-11-07 23:01:00', 'claude-code.transcript', toFixedString('s-4', 16), '2026-11-07 23:01:00', NULL, 'unknown', 'later');

INSERT INTO core_turn_end (event_id, ts, stream, session_id, turn_id, end_time, status) VALUES
    (toFixedString('turn-end-1', 16), '2026-11-07 05:31:00', 'claude-code.transcript', toFixedString('s-1', 16), toFixedString('turn-1', 16), '2026-11-07 05:31:00', 'ok');

-- Codex: x-1's OTel event, span (whose thread is a worker's, not the session's), hook and rollout
-- line; the stop of x-1's subagent x-2, naming x-1's rollout and x-2's own, which raw lacks; and
-- y-1's span, which names no rollout.
INSERT INTO raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes, InsertTime) VALUES
    ('2026-11-07 05:30:00', '', {'conversation.id': 'x-1'}, {'scry.stream': 'codex.otel', 'service.version': '0.165.0'}, '2026-11-07 05:30:02'),
    ('2026-11-07 05:30:00', '{"session_id":"x-1","hook_event_name":"Stop","transcript_path":"/c/rollout-2026-11-07T05-00-00-x-1.jsonl"}', {}, {'scry.stream': 'codex.hook'}, '2026-11-07 05:30:01'),
    ('2026-11-07 05:45:00', '{"session_id":"x-1","agent_id":"x-2","turn_id":"x-2-turn","transcript_path":"/c/rollout-2026-11-07T05-00-00-x-1.jsonl","agent_transcript_path":"/c/rollout-2026-11-07T05-40-00-x-2.jsonl","hook_event_name":"SubagentStop"}', {}, {'scry.stream': 'codex.hook'}, '2026-11-07 05:45:01'),
    ('2026-11-07 05:30:00', '{"type":"response_item"}', {'scry.file': '/c/rollout-2026-11-07T05-00-00-x-1.jsonl.zst', 'scry.offset': '0'}, {'scry.stream': 'codex.rollout', 'scry.harness_version': '0.165.0'}, '2026-11-07 05:29:57');

INSERT INTO raw_otel_traces (Timestamp, SpanAttributes, ResourceAttributes, Duration, InsertTime) VALUES
    ('2026-11-07 05:30:00', {'conversation.id': 'x-1', 'thread.id': '7'}, {'scry.stream': 'codex.otel', 'service.version': '0.165.0'}, 1000000000, '2026-11-07 05:30:04');

-- x-1's rollout calls, now and three days ago, with a facet of their model; y-1's facet and span,
-- which can't link by design; and x-1's span, which no link names.
INSERT INTO core_llm_call (event_id, ts, stream, raw_ref, session_id, start_time, status, request_id, requested_model) VALUES
    (toFixedString('x-call-1', 16), '2026-11-07 05:30:00', 'codex.rollout', ('raw_otel_logs', 0, 0), substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-1')), 1, 16), '2026-11-07 05:30:00', 'ok', 'r-3', 'gpt'),
    (toFixedString('x-call-0', 16), '2026-11-04 05:30:00', 'codex.rollout', ('raw_otel_logs', 0, 0), substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-1')), 1, 16), '2026-11-04 05:30:00', 'ok', 'r-4', 'gpt');

INSERT INTO core_llm_call_otel (event_id, ts, stream, raw_ref, session_id, requested_model) VALUES
    (toFixedString('x-facet-1', 16), '2026-11-07 05:30:00', 'codex.otel', ('raw_otel_logs', 0, 0), substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-1')), 1, 16), 'gpt'),
    (toFixedString('y-facet-1', 16), '2026-11-07 05:30:00', 'codex.otel', ('raw_otel_logs', 0, 0), substring(SHA256(concat('session', char(31), 'codex', char(31), 'y-1')), 1, 16), 'gpt');

INSERT INTO core_codex_llm_call_span (event_id, ts, stream, raw_ref, session_id, kind, trace_id, span_id, start_time, end_time) VALUES
    (toFixedString('x-span-1', 16), '2026-11-07 05:30:00', 'codex.otel', ('raw_otel_traces', 0, 0), substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-1')), 1, 16), 'call', 't', 's-1', '2026-11-07 05:30:00', '2026-11-07 05:30:01'),
    (toFixedString('y-span-1', 16), '2026-11-07 05:30:00', 'codex.otel', ('raw_otel_traces', 0, 0), substring(SHA256(concat('session', char(31), 'codex', char(31), 'y-1')), 1, 16), 'call', 't', 's-2', '2026-11-07 05:30:00', '2026-11-07 05:30:01');

-- The current batch of x-1's unit links its facet; an older batch also named its span.
INSERT INTO core_link (linker, linker_version, unit, generation, kind, child_event_id) VALUES
    ('codex', 1, toFixedString('x-unit', 16), 1, 'batch', toFixedString('x-unit', 16)),
    ('codex', 1, toFixedString('x-unit', 16), 1, 'span_of', toFixedString('x-span-1', 16));
INSERT INTO core_link (linker, linker_version, unit, generation, kind, child_event_id) VALUES
    ('codex', 1, toFixedString('x-unit', 16), 2, 'batch', toFixedString('x-unit', 16)),
    ('codex', 1, toFixedString('x-unit', 16), 2, 'tier_of', toFixedString('x-facet-1', 16));

-- x-1's tool calls: an exec cell that ended, its outcome on its cell alone, a wait with no harness
-- outcome, a call three days ago, and an exec whose parent cell no link names; a wait no tool call
-- holds and a wait end with no wait; a subagent its spawn call reached; a root turn that ended;
-- an MCP tool sharing a no-outcome tool's name, and a spawn with an outcome and one without.
INSERT INTO core_tool_call (event_id, ts, stream, raw_ref, session_id, start_time, end_time, status, native_id, name, kind) VALUES
    (toFixedString('x-tool-1', 16), '2026-11-07 05:30:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), '2026-11-07 05:30:00', '2026-11-07 05:30:01', 'unknown', 'call_1', 'exec_command', 'builtin'),
    (toFixedString('x-tool-2', 16), '2026-11-07 05:31:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), '2026-11-07 05:31:00', '2026-11-07 05:31:01', 'unknown', 'call_2', 'wait', 'builtin'),
    (toFixedString('x-tool-0', 16), '2026-11-04 05:30:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), '2026-11-04 05:30:00', '2026-11-04 05:30:01', 'ok', 'call_0', 'exec_command', 'builtin'),
    (toFixedString('x-tool-3', 16), '2026-11-07 05:32:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), '2026-11-07 05:32:00', '2026-11-07 05:32:01', 'ok', 'exec-1', 'exec_command', 'builtin'),
    (toFixedString('x-tool-4', 16), '2026-11-07 05:34:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), '2026-11-07 05:34:00', '2026-11-07 05:34:01', 'unknown', 'call_4', 'send_message', 'mcp'),
    (toFixedString('x-tool-5', 16), '2026-11-07 05:35:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), '2026-11-07 05:35:00', '2026-11-07 05:35:01', 'ok', 'call_5', 'spawn_agent', 'subagent'),
    (toFixedString('x-tool-6', 16), '2026-11-07 05:36:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), '2026-11-07 05:36:00', '2026-11-07 05:36:01', 'unknown', 'call_6', 'spawn_agent', 'subagent');

INSERT INTO core_wait (event_id, ts, stream, raw_ref, session_id, start_time, status, kind) VALUES
    (toFixedString('x-wait-1', 16), '2026-11-07 05:33:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), '2026-11-07 05:33:00', 'ok', 'wait');

INSERT INTO core_wait_end (event_id, ts, stream, raw_ref, session_id, end_time, status) VALUES
    (toFixedString('x-wait-9', 16), '2026-11-07 05:34:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), '2026-11-07 05:34:00', 'ok');

INSERT INTO core_session (event_id, ts, stream, raw_ref, native_id, harness, relation) VALUES
    (toFixedString('x-agent-1', 16), '2026-11-04 05:35:00', 'codex.rollout', ('raw_otel_logs', 0, 0), 'x-agent-1', 'codex', 'subagent');

INSERT INTO core_codex_tool_call_cell (event_id, ts, stream, raw_ref, session_id, turn_id, cell_id, role, status) VALUES
    (toFixedString('x-tool-1', 16), '2026-11-07 05:30:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), toFixedString('x-turn-1', 16), 'cell-1', 'exec', 'ok');

INSERT INTO core_codex_tool_call_item (event_id, ts, stream, raw_ref, session_id, end_time, status, spawned_session_id) VALUES
    (toFixedString('x-spawn-1', 16), '2026-11-04 05:35:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), '2026-11-04 05:35:00', 'completed', toFixedString('x-agent-1', 16));

INSERT INTO core_turn (event_id, ts, stream, raw_ref, session_id, start_time, status, native_id) VALUES
    (toFixedString('x-turn-1', 16), '2026-11-07 05:30:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), '2026-11-07 05:30:00', 'ok', 'x-turn-1');

INSERT INTO core_turn_end (event_id, ts, stream, raw_ref, session_id, turn_id, end_time, status) VALUES
    (toFixedString('x-turn-end-1', 16), '2026-11-07 05:31:00', 'codex.rollout', ('raw_otel_logs', 0, 0), toFixedString('x-1', 16), toFixedString('x-turn-1', 16), '2026-11-07 05:31:00', 'ok');

-- Claude Code, in the transcript's order: a failed try whose request a later try answered, no link
-- naming it; a request given up on, since the user wrote next; a try that a fallback model's request
-- answered, linked; a try whose own answer doesn't name it; and a request with nothing after it, as
-- in s-2, whose offsets are its own file's. The reply of the first answer shares its line's offset.
INSERT INTO core_claude_code_api_request (event_id, ts, stream, raw_ref, session_id, source_offset, request_digest) VALUES
    (toFixedString('failed-try', 16), '2026-11-07 05:30:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), toFixedString('s-1', 16), 0, 'answered'),
    (toFixedString('answering-try', 16), '2026-11-07 05:31:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), toFixedString('s-1', 16), 10, 'answered'),
    (toFixedString('given-up-try', 16), '2026-11-07 05:32:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), toFixedString('s-1', 16), 20, 'given-up'),
    (toFixedString('refused-try', 16), '2026-11-07 05:33:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), toFixedString('s-1', 16), 30, 'refused'),
    (toFixedString('fallback-try', 16), '2026-11-07 05:33:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), toFixedString('s-1', 16), 35, 'fallback'),
    (toFixedString('unnamed-try', 16), '2026-11-07 05:34:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), toFixedString('s-1', 16), 40, 'unnamed'),
    (toFixedString('last-try', 16), '2026-11-07 05:35:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), toFixedString('s-1', 16), 50, 'last'),
    (toFixedString('s-2-try', 16), '2026-11-07 05:35:00', 'claude-code.transcript', ('raw_otel_logs', 0, 0), toFixedString('s-2', 16), 5, 'other');
INSERT INTO core_message (event_id, ts, stream, session_id, source_offset, role) VALUES
    (toFixedString('answer-reply', 16), '2026-11-07 05:31:00', 'claude-code.transcript', toFixedString('s-1', 16), 11, 'assistant'),
    (toFixedString('next-prompt', 16), '2026-11-07 05:33:00', 'claude-code.transcript', toFixedString('s-1', 16), 25, 'user');
INSERT INTO core_llm_call (event_id, ts, stream, session_id, start_time, status, source_offset, claude_code_api_request_id) VALUES
    (toFixedString('answered', 16), '2026-11-07 05:31:00', 'claude-code.transcript', toFixedString('s-1', 16), '2026-11-07 05:31:00', 'ok', 11, toFixedString('answering-try', 16)),
    (toFixedString('fell-back', 16), '2026-11-07 05:33:00', 'claude-code.transcript', toFixedString('s-1', 16), '2026-11-07 05:33:00', 'ok', 36, toFixedString('fallback-try', 16)),
    (toFixedString('unnaming', 16), '2026-11-07 05:34:00', 'claude-code.transcript', toFixedString('s-1', 16), '2026-11-07 05:34:00', 'ok', 41, NULL);
INSERT INTO core_link (linker, linker_version, unit, generation, kind, child_event_id) VALUES
    ('claude-code.retries', 1, toFixedString('s-1', 16), 1, 'batch', toFixedString('s-1', 16)),
    ('claude-code.retries', 1, toFixedString('s-1', 16), 1, 'attempt_of', toFixedString('refused-try', 16));

-- Three request spans three days ago: one names a call, one names a call nobody holds, and one is
-- of a request that failed, which can have no call.
INSERT INTO core_claude_code_span (event_id, ts, stream, session_id, kind, trace_id, span_id, start_time, end_time, step_event_id) VALUES
    (toFixedString('span-1', 16), '2026-11-04 05:30:00', 'claude-code.otel', toFixedString('s-1', 16), 'claude_code.llm_request', 't', 'linked', '2026-11-04 05:30:00', '2026-11-04 05:30:01', toFixedString('call-1', 16)),
    (toFixedString('span-2', 16), '2026-11-04 05:30:00', 'claude-code.otel', toFixedString('s-1', 16), 'claude_code.llm_request', 't', 'unlinked', '2026-11-04 05:30:00', '2026-11-04 05:30:01', toFixedString('no-call', 16)),
    (toFixedString('span-3', 16), '2026-11-04 05:30:00', 'claude-code.otel', toFixedString('s-1', 16), 'claude_code.llm_request', 't', 'failed', '2026-11-04 05:30:00', '2026-11-04 05:30:01', NULL);
INSERT INTO raw_otel_traces (Timestamp, TraceId, SpanId, SpanAttributes, ResourceAttributes) VALUES
    ('2026-11-04 05:30:00', 't', 'unlinked', {'success': 'true'}, {'scry.stream': 'claude-code.otel'}),
    ('2026-11-04 05:30:00', 't', 'failed', {'success': 'false'}, {'scry.stream': 'claude-code.otel'});

-- Three days ago. Session e-1, whose log raw holds, makes a call at 10:59:50, whose metrics arrive in
-- the export of 11:00:50, one at 13:30 with no facet, whose hour has no metric point, and one that
-- only OTel records at 14:05, in the next hour, with its point. Grok Build session gb-3 makes a call and has a log. s-5's turn never ends.
INSERT INTO raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes, InsertTime) VALUES
    ('2026-11-04 10:59:50', '{"type":"assistant"}', {'scry.file': '/config/projects/p/e-1.jsonl', 'scry.offset': '0'}, {'scry.stream': 'claude-code.transcript'}, '2026-11-04 10:59:51'),
    ('2026-11-04 10:30:00', '{"method":"session/update","params":{"sessionId":"gb-3"}}', {'scry.file': '/sample/sessions/group/gb-3/updates.jsonl', 'scry.offset': '0'}, {'scry.stream': 'grok-build.updates'}, '2026-11-04 10:30:01');
INSERT INTO core_llm_call (event_id, ts, stream, session_id, start_time, status) VALUES
    (toFixedString('e-facet-1', 16), '2026-11-04 10:59:50', 'claude-code.transcript', substring(SHA256(concat('session', char(31), 'claude-code', char(31), 'e-1')), 1, 16), '2026-11-04 10:59:50', 'ok'),
    (toFixedString('e-call-2', 16), '2026-11-04 13:30:00', 'claude-code.transcript', substring(SHA256(concat('session', char(31), 'claude-code', char(31), 'e-1')), 1, 16), '2026-11-04 13:30:00', 'ok'),
    (toFixedString('gb-call-3', 16), '2026-11-04 10:30:00', 'grok-build.otel', substring(SHA256(concat('session', char(31), 'grok-build', char(31), 'gb-3')), 1, 16), '2026-11-04 10:30:00', 'ok');
INSERT INTO core_llm_call_otel (event_id, ts, stream, session_id) VALUES
    (toFixedString('e-facet-1', 16), '2026-11-04 10:59:50', 'claude-code.otel', substring(SHA256(concat('session', char(31), 'claude-code', char(31), 'e-1')), 1, 16)),
    (toFixedString('e-facet-3', 16), '2026-11-04 14:05:00', 'claude-code.otel', substring(SHA256(concat('session', char(31), 'claude-code', char(31), 'e-1')), 1, 16));
INSERT INTO core_pipeline_range (session_id, ts, stream, raw_table, record_kind, mapped_count)
    SELECT substring(SHA256(concat('session', char(31), 'claude-code', char(31), 'e-1')), 1, 16), ts, 'claude-code.otel', 'raw_otel_metrics_sum', 'metric', 1
    FROM (SELECT arrayJoin([toDateTime('2026-11-04 11:00:50'), toDateTime('2026-11-04 14:05:00')]) AS ts);
INSERT INTO core_turn (event_id, ts, stream, session_id, start_time, status, native_id) VALUES
    (toFixedString('open-old', 16), '2026-11-04 10:30:00', 'claude-code.transcript', toFixedString('s-5', 16), '2026-11-04 10:30:00', 'unknown', 'open-old');

-- In one block range, a whole rollout line, one cut off mid-write, one that is JSON but malformed,
-- and one too large to send, which the agent replaces with an empty body.
INSERT INTO raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes, InsertTime) VALUES
    ('2026-11-07 08:00:00', '{"type":"response_item"}', {'scry.file': '/c/rollout-2026-11-07T08-00-00-x-3.jsonl', 'scry.offset': '0'}, {'scry.stream': 'codex.rollout', 'scry.harness_version': '0.165.0'}, '2026-11-07 08:00:01'),
    ('2026-11-07 08:00:00', '{"type":"respon', {'scry.file': '/c/rollout-2026-11-07T08-00-00-x-3.jsonl', 'scry.offset': '26'}, {'scry.stream': 'codex.rollout', 'scry.harness_version': '0.165.0'}, '2026-11-07 08:00:01'),
    ('2026-11-07 08:00:00', '{"payload":7}', {'scry.file': '/c/rollout-2026-11-07T08-00-00-x-3.jsonl', 'scry.offset': '42'}, {'scry.stream': 'codex.rollout', 'scry.harness_version': '0.165.0'}, '2026-11-07 08:00:01'),
    ('2026-11-07 08:00:00', '', {'scry.file': '/c/rollout-2026-11-07T08-00-00-x-3.jsonl', 'scry.offset': '56', 'scry.oversized': '9000000'}, {'scry.stream': 'codex.rollout', 'scry.harness_version': '0.165.0'}, '2026-11-07 08:00:01');
INSERT INTO core_pipeline_range (ts, stream, raw_table, record_kind, mapped_count, malformed_count, oversized_count, block_first, block_last)
    SELECT Timestamp, stream, 'raw_otel_logs', JSONExtractString(Body, 'type') AS kind, countIf(kind != ''),
        countIf(kind = '' AND Body != ''), countIf(Body = ''), min(_block_number), max(_block_number)
    FROM raw_otel_logs WHERE stream = 'codex.rollout' AND Timestamp = '2026-11-07 08:00:00' GROUP BY Timestamp, stream, kind;

-- The range counts of each calling session's streams in the 7 days, which C1 reads to find the
-- streams a session sends: z-1's spans two days before, the others' the day before the window, and
-- y-1's spans eight days before, outside the 7 days, so C1 expects none of y-1.
INSERT INTO core_pipeline_range (session_id, ts, stream, raw_table, record_kind, mapped_count) VALUES
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-06 12:00:00', 'claude-code.hook', 'raw_otel_logs', 'kind', 1),
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-06 12:00:00', 'claude-code.otel', 'raw_otel_logs', 'kind', 1),
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-06 12:00:00', 'claude-code.otel', 'raw_otel_traces', 'kind', 1),
    (substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-06 12:00:00', 'claude-code.otel', 'raw_otel_metrics_sum', 'kind', 1),
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-1')), 1, 16), '2026-11-06 12:00:00', 'codex.hook', 'raw_otel_logs', 'kind', 1),
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'y-1')), 1, 16), '2026-11-06 12:00:00', 'codex.hook', 'raw_otel_logs', 'kind', 1),
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-1')), 1, 16), '2026-11-06 12:00:00', 'codex.otel', 'raw_otel_logs', 'kind', 1),
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-1')), 1, 16), '2026-11-06 12:00:00', 'codex.otel', 'raw_otel_traces', 'kind', 1),
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'z-1')), 1, 16), '2026-11-05 10:00:00', 'codex.otel', 'raw_otel_traces', 'kind', 1),
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'y-1')), 1, 16), '2026-10-30 12:00:00', 'codex.otel', 'raw_otel_traces', 'kind', 1);

-- Codex session z-1 makes a call at 06:30 with spans counted two days before but none in the
-- window, so its span stream stopped.
INSERT INTO core_llm_call_otel (event_id, ts, stream, raw_ref, session_id, requested_model) VALUES
    (toFixedString('z-facet-1', 16), '2026-11-07 06:30:00', 'codex.otel', ('raw_otel_logs', 0, 0), substring(SHA256(concat('session', char(31), 'codex', char(31), 'z-1')), 1, 16), 'gpt');

-- y-1's hook names no rollout, so it keeps none by design. s-1 and x-1 ended in the window; only
-- s-1's call lines are current. s-1 was resumed and ended twice, at 05:10 and 06:00, so it ends in
-- its latest end's hour. Codex session w-1 made a call and ended, with its line, on 2026-11-04,
-- inside the 7 days Codex session metrics read. Each end report keys on its own id.
INSERT INTO raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes, InsertTime) VALUES
    ('2026-11-07 05:30:00', '{"session_id":"y-1","hook_event_name":"Stop","transcript_path":""}', {}, {'scry.stream': 'codex.hook'}, '2026-11-07 05:30:01');

INSERT INTO core_session_end (event_id, ts, stream, raw_ref, session_id, end_time, status) VALUES
    (toFixedString('s-end-1', 16), '2026-11-07 05:10:00', 'claude-code.hook', ('raw_otel_logs', 0, 0), substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-07 05:10:00', 'ended'),
    (toFixedString('s-end-2', 16), '2026-11-07 06:00:00', 'claude-code.hook', ('raw_otel_logs', 0, 0), substring(SHA256(concat('session', char(31), 'claude-code', char(31), 's-1')), 1, 16), '2026-11-07 06:00:00', 'ended'),
    (toFixedString('x-end-1', 16), '2026-11-07 06:00:00', 'codex.rollout', ('raw_otel_logs', 0, 0), substring(SHA256(concat('session', char(31), 'codex', char(31), 'x-1')), 1, 16), '2026-11-07 06:00:00', 'ended'),
    (toFixedString('w-end-1', 16), '2026-11-04 07:00:00', 'codex.rollout', ('raw_otel_logs', 0, 0), substring(SHA256(concat('session', char(31), 'codex', char(31), 'w-1')), 1, 16), '2026-11-04 07:00:00', 'ended');

INSERT INTO core_llm_call (event_id, ts, stream, raw_ref, session_id, start_time, status, request_id, requested_model) VALUES
    (toFixedString('w-call-1', 16), '2026-11-04 06:30:00', 'codex.rollout', ('raw_otel_logs', 0, 0), substring(SHA256(concat('session', char(31), 'codex', char(31), 'w-1')), 1, 16), '2026-11-04 06:30:00', 'ok', 'r-5', 'gpt');

INSERT INTO core_llm_call_line (session_id, llm_call_id, ts, linker_version, generation) VALUES
    (substring(SHA256(concat('session', char(31), 'codex', char(31), 'w-1')), 1, 16), toFixedString('w-call-1', 16), '2026-11-04 06:30:00', 1, 1);

-- The API key and Azure calls must be metered. The ChatGPT login alone proves no mode.
INSERT INTO core_session_billing (event_id, ts, stream, auth_mode, provider) VALUES
    (toFixedString('api', 16), '2026-11-04 06:30:00', 'codex.otel', 'ApiKey', NULL),
    (toFixedString('azure', 16), '2026-11-04 06:30:00', 'codex.otel', NULL, 'Azure'),
    (toFixedString('chat', 16), '2026-11-04 06:30:00', 'codex.otel', 'Chatgpt', 'OpenAI');
INSERT INTO core_llm_call_line (session_id, llm_call_id, ts, stream, linker_version, generation, billing_kind) VALUES
    (toFixedString('api', 16), toFixedString('key-call', 16), '2026-11-04 06:31:00', 'codex.otel', 1, 1, 'metered'),
    (toFixedString('azure', 16), toFixedString('azure-call', 16), '2026-11-04 06:31:00', 'codex.otel', 1, 1, 'unknown'),
    (toFixedString('chat', 16), toFixedString('chat-call', 16), '2026-11-04 06:31:00', 'codex.otel', 1, 1, 'unknown');

-- Both accounts cross a reset. Only the first keeps the same extra-usage counter.
INSERT INTO core_llm_call_line (session_id, llm_call_id, line, ts, linker_version, generation,
    harness, speed, account_kind, account, billing_kind)
    SELECT toFixedString('reset', 16), unhex(repeat(login, 32)), 1, '2026-11-07 06:10:00', 1, 1,
        'claude-code', 'standard', 'login', login, 'unknown'
    FROM (SELECT arrayJoin(['1', '2']) AS login);

INSERT INTO core_quota_sample (ts, fetched_at, harness, account, window, resets_at, used_basis_points,
    claude_code_extra_usage_is_enabled, claude_code_extra_usage_used_cents)
    WITH toDateTime('2026-11-07 06:05:00') + toIntervalMinute(10 * later) AS fetched
    SELECT fetched, fetched, 'claude-code', login, period,
        multiIf(period = 'five_hour', toDateTime('2026-11-07 06:11:00') + toIntervalHour(5 * later),
                period = 'seven_day', toDateTime('2026-11-10 00:00:00'), NULL),
        if(period = 'extra_usage', NULL, 5000), period = 'extra_usage',
        if(period = 'extra_usage', 100 + (login = '2' AND later), NULL)
    FROM (SELECT arrayJoin(['1', '2']) AS login, arrayJoin([0, 1]) AS later,
        arrayJoin(['five_hour', 'seven_day', 'extra_usage']) AS period);

-- Grok Build: an update log, a separate SDK run, and two failed reads of the SDK's store, one in an
-- hour with nothing else. Only the OTLP event owns an individual request; the two turn reports must
-- not add any call lines.
INSERT INTO raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes, InsertTime) VALUES
    ('2026-11-07 05:30:00', '{"method":"session/update","timestamp":1794029400,"params":{"sessionId":"gb-1","update":{"sessionUpdate":"user_message_chunk","_meta":{"promptIndex":0}}}}',
        {'scry.file':'/sample/sessions/group/gb-1/updates.jsonl.zst','scry.offset':'0'}, {'scry.stream':'grok-build.updates'}, '2026-11-07 05:30:01'),
    ('2026-11-07 05:31:00', '', {}, {'scry.stream':'grok-build.otel','service.name':'grok-cli','service.version':'1.0.45'}, '2026-11-07 05:31:02'),
    ('2026-11-07 05:32:00', '', {}, {'scry.stream':'grok-build.sdk'}, '2026-11-07 05:32:03'),
    ('2026-11-07 05:33:00', '{"read_error":"sdk_index"}', {}, {'scry.stream':'grok-build.sdk'}, '2026-11-07 05:33:01'),
    ('2026-11-07 06:33:00', '{"read_error":"sdk_index"}', {}, {'scry.stream':'grok-build.sdk'}, '2026-11-07 06:33:01');
INSERT INTO core_pipeline_range (ts, stream, raw_table, record_kind, mapped_count, malformed_count, block_first, block_last)
    WITH startsWith(Body, '{"read_error"') AS is_read_error
    SELECT Timestamp, stream, 'raw_otel_logs', if(stream = 'grok-build.sdk', 'run', ''), NOT is_read_error, is_read_error, _block_number, _block_number
    FROM raw_otel_logs WHERE startsWith(stream, 'grok-build.') AND Timestamp >= '2026-11-06 23:00:00';
INSERT INTO core_turn (event_id, ts, stream, session_id, start_time) VALUES
    (toFixedString('gb-turn', 16), '2026-11-07 05:30:00', 'grok-build.updates', substring(SHA256(concat('session', char(31), 'grok-build', char(31), 'gb-1')), 1, 16), '2026-11-07 05:30:00'),
    (toFixedString('sdk-turn', 16), '2026-11-07 05:31:00', 'grok-build.sdk', toFixedString('gb-2', 16), '2026-11-07 05:31:00');
INSERT INTO core_turn_end (event_id, ts, stream, session_id, turn_id, end_time, status, attributes)
    SELECT event_id, ts + INTERVAL 1 MINUTE, stream, session_id, event_id, ts + INTERVAL 1 MINUTE, 'ok',
        if(stream = 'grok-build.sdk', map('grok-build.output_tokens', '0'),
            map('grok-build.input_tokens', '5', 'grok-build.output_tokens', '0'))
    FROM core_turn WHERE startsWith(stream, 'grok-build.');
INSERT INTO core_llm_call (event_id, ts, stream, session_id, turn_id, status, requested_model, input_uncached, cache_read, output)
    SELECT toFixedString('gb-call', 16), '2026-11-07 05:31:00', 'grok-build.otel', session_id,
        event_id, 'ok', 'test-model', 5, 0, 0 FROM core_turn WHERE stream = 'grok-build.updates';
INSERT INTO core_llm_call_line (session_id, llm_call_id, ts, stream, linker_version, generation)
    SELECT session_id, event_id, ts, stream, 1, 1 FROM core_llm_call WHERE stream = 'grok-build.otel';

INSERT INTO core_link (linker, linker_version, unit, generation, kind)
    SELECT 'core.call_lines', linker_version, session_id, generation, 'batch' FROM core_llm_call_line;

-- x-1's current batch (version 2, generation 2) is empty. Older lines awaiting deletion
-- and a new line awaiting its header must not count toward either D1 metric.
INSERT INTO core_link (linker, linker_version, unit, generation, kind)
    SELECT 'core.call_lines', batch.1, session_id, batch.2, 'batch' FROM core_llm_call
    ARRAY JOIN [(1, 4), (2, 1), (2, 2)] AS batch WHERE event_id = toFixedString('x-call-1', 16);
INSERT INTO core_llm_call_line (session_id, llm_call_id, ts, linker_version, generation)
    SELECT session_id, event_id, ts, batch.1, batch.2 FROM core_llm_call
    ARRAY JOIN [(1, 4), (2, 1), (2, 3)] AS batch WHERE event_id = toFixedString('x-call-1', 16);
