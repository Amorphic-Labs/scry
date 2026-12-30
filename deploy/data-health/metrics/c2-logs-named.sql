-- C2, session logs where the harness writes them: of the logs a hook implies were written, those
-- with raw lines, graded on the log's stream; an hour reads the logs its hooks named. SessionStart
-- and SessionEnd can name unwritten logs, as can Claude Code's internal requests: a prompt
-- suggestion or a compaction fires SubagentStop and writes no log.
-- A Codex hook names a rollout only when the session keeps one.
WITH
    -- The raw reader keeps the last value of a repeated key.
    (attrs, name) -> arrayLast((value, key) -> key = name, mapValues(attrs), mapKeys(attrs)) AS attribute,
    -- Read evidence from the day before the window through the latest available rows.
    -- A continued agent or a late file read can confirm an earlier stop. Historical reruns
    -- therefore read more rows than the hourly check. Only in_window hooks name scored files.
    {start} - INTERVAL 1 DAY AS agent_evidence_start,
    hooks AS (
        -- Extract the fields before checking their values. Capturing Body in arrayAll
        -- makes ClickHouse copy a wide hook once per required key.
        WITH ['session_id', 'cursor_version', 'conversation_id', 'generation_id'] AS required_cursor_string_keys,
            arrayFilter(field -> has(required_cursor_string_keys, field.1), JSONExtractKeysAndValuesRaw(Body)) AS cursor_strings,
            arrayFilter(key -> has(required_cursor_string_keys, key) OR key IN ('hook_event_name', 'workspace_roots', 'prompt_id'),
                JSONExtractKeys(Body)) AS cursor_keys
        SELECT tenant_id, stream, Timestamp AS time, JSONExtractString(Body, 'hook_event_name') AS event,
            attribute(ResourceAttributes, 'scry.host') AS host, attribute(LogAttributes, 'scry.hook_id') AS hook_id, SHA256(Body) AS payload_hash,
            JSONExtractString(Body, 'session_id') AS session,
            JSONExtractString(Body, 'prompt_id') AS prompt, JSONExtractString(Body, 'agent_id') AS agent,
            JSONExtractRaw(Body, 'agent_type') = '""' AND arrayUniq(JSONExtractKeys(Body)) = JSONLength(Body)
                AND endsWith(JSONExtractString(Body, 'agent_transcript_path'), concat('/', session, '/subagents/agent-', agent, '.jsonl')) AS is_fork_candidate,
            JSONHas(Body, 'last_assistant_message') AS has_reply,
            SHA256(JSONExtractString(Body, 'last_assistant_message')) AS reply,
            basename(JSONExtractString(Body, 'transcript_path')) AS log,
            basename(JSONExtractString(Body, 'agent_transcript_path')) AS agent_log
        FROM raw_otel_logs
        PREWHERE stream IN ('claude-code.hook', 'codex.hook') AND Timestamp >= agent_evidence_start
        -- Match the Claude Code inventory's cursor_hook rule. A lowercase event alone is still
        -- an unknown hook, and its named log must reach raw.
        WHERE NOT (
            stream = 'claude-code.hook' AND hook_id != ''
            AND event IN ('sessionStart', 'beforeSubmitPrompt', 'preToolUse', 'postToolUse', 'stop', 'sessionEnd')
            AND length(cursor_strings) = length(required_cursor_string_keys)
            AND arrayAll(field -> JSONType(field.2) = 'String' AND JSONExtractString(field.2) != ''
                AND position(JSONExtractString(field.2), char(31)) = 0, cursor_strings)
            AND arrayUniq(cursor_keys) = length(cursor_keys)
            AND JSONExtractRaw(Body, 'prompt_id') IN ('', 'null')
            AND JSONLength(Body, 'workspace_roots') > 0 AND JSONType(Body, 'workspace_roots') = 'Array'
            AND arrayAll(root -> JSONType(root) = 'String' AND JSONExtractString(root) != '', JSONExtractArrayRaw(Body, 'workspace_roots'))
        )
    ),
    -- Transcript timestamps record reads. A parent result can arrive after the stop's window.
    -- Only a single tool result owns the line's toolUseResult (Claude Code tool_ends).
    transcript_agents AS (
        SELECT tenant_id, JSONExtractString(Body, 'sessionId') AS session,
            if(JSONExtractRaw(Body, 'isSidechain') = 'false', '', JSONExtractString(Body, 'agentId')) AS writer,
            if(JSONExtractString(Body, 'type') = 'user'
                AND arrayCount(block -> JSONExtractString(block, 'type') = 'tool_result',
                    JSONExtractArrayRaw(Body, 'message', 'content')) = 1,
                ifNull(nullIf(JSONExtractString(Body, 'toolUseResult', 'agentId'), ''),
                    JSONExtractString(Body, 'toolUseResult', 'resumedAgentId')), '') AS child
        FROM raw_otel_logs
        PREWHERE stream = 'claude-code.transcript' AND Timestamp >= agent_evidence_start
        WHERE position(Body, '"agentId"') > 0 OR position(Body, '"resumedAgentId"') > 0
    ),
    -- A stop cannot corroborate itself, even if another copy arrived earlier.
    known_agents AS (
        SELECT tenant_id, session, agent FROM hooks
        WHERE stream = 'claude-code.hook' AND agent != '' AND event NOT IN ('', 'SubagentStop')
        UNION ALL
        SELECT tenant_id, attribute(LogAttributes, 'session.id'), attribute(LogAttributes, 'agent_id')
        FROM raw_otel_logs
        PREWHERE stream = 'claude-code.otel' AND Timestamp >= agent_evidence_start
        WHERE attribute(LogAttributes, 'agent_id') != ''
        UNION ALL
        SELECT tenant_id, attribute(SpanAttributes, 'session.id') AS parent, attribute(SpanAttributes, 'gen_ai.conversation.id') AS child
        FROM raw_otel_traces
        PREWHERE stream = 'claude-code.otel' AND Timestamp >= agent_evidence_start
        WHERE child != '' AND child != parent
        UNION ALL
        SELECT tenant_id, session, agent FROM transcript_agents
        ARRAY JOIN [writer, child] AS agent
        WHERE agent != ''
    ),
    -- Errors compete even without an agent ID. Only an api_request can explain a stop.
    requests AS (
        WITH if(mapContains(LogAttributes, 'event.name'), attribute(LogAttributes, 'event.name'),
            replaceRegexpOne(EventName, '^claude_code[.]', '')) AS event_name
        SELECT tenant_id, attribute(ResourceAttributes, 'scry.host') AS host, attribute(LogAttributes, 'session.id') AS session,
            attribute(LogAttributes, 'prompt.id') AS request_prompt, attribute(LogAttributes, 'request_id') AS request,
            attribute(LogAttributes, 'query_source') AS source, attribute(LogAttributes, 'agent_id') AS caller,
            groupArrayIf(Timestamp, event_name != 'assistant_response') AS request_times,
            countIf(event_name = 'api_request') > 0 AS has_api_request,
            countIf(event_name = 'assistant_response') AS response_count,
            anyIf(SHA256(attribute(LogAttributes, 'response')), event_name = 'assistant_response') AS answer,
            sum(count()) OVER (PARTITION BY tenant_id, request) AS record_count
        FROM raw_otel_logs
        PREWHERE stream = 'claude-code.otel'
            AND Timestamp >= {start} - INTERVAL 2 SECOND AND Timestamp < {end} + INTERVAL 1 SECOND
        WHERE event_name IN ('api_request', 'api_error', 'api_retries_exhausted', 'assistant_response')
        GROUP BY tenant_id, host, session, request_prompt, request, source, caller
    ),
    -- The hook receiver and spool can both deliver one stop. Collapse exact retries
    -- before counting matches, but check for conflicting copies before joining on prompt.
    stops AS (
        SELECT *, count() OVER (PARTITION BY tenant_id, hook_id) AS observation_count
        FROM (
            SELECT DISTINCT tenant_id, host, hook_id, time, payload_hash, session, prompt, agent, is_fork_candidate, has_reply, reply
            FROM hooks WHERE stream = 'claude-code.hook' AND event = 'SubagentStop'
                AND time >= {start} - INTERVAL 1 SECOND AND time < {end} + INTERVAL 1 SECOND
        )
    ),
    pairs AS (
        SELECT tenant_id, host, session, prompt, agent, hook_id, time, is_fork_candidate, has_reply, reply,
            observation_count, request_prompt, request, source, caller, has_api_request, response_count, answer, record_count,
            count() OVER (PARTITION BY tenant_id, hook_id) AS request_count,
            count() OVER (PARTITION BY tenant_id, request) AS stop_count
        -- The preceding second can straddle two clock seconds. Limit the join before
        -- checking the precise times, especially for a long session with many prompts.
        FROM (
            SELECT *, arrayJoin([toUnixTimestamp(time), toUnixTimestamp(time) - 1]) AS second FROM stops
        ) AS stop_seconds INNER JOIN (
            SELECT *, arrayJoin(request_times) AS requested, toUnixTimestamp(requested) AS second FROM requests
        ) AS request_seconds USING (tenant_id, host, session, second)
        -- A missing prompt can make a pairing ambiguous but cannot establish one.
        WHERE (request_prompt = prompt OR request_prompt = '' OR prompt = '')
            AND requested < time AND requested > time - INTERVAL 1 SECOND
    ),
    internal_stops AS (
        SELECT tenant_id, host, session, prompt, agent, hook_id, time FROM pairs
        WHERE is_fork_candidate AND host != '' AND session != '' AND prompt != '' AND agent != '' AND hook_id != ''
            AND request_prompt = prompt AND request != ''
            -- A compaction inside a subagent names the agent it compacts, never the stopped one.
            AND (source = 'compact' OR (source IN ('prompt_suggestion', 'side_question') AND caller = ''))
            AND observation_count = 1 AND request_count = 1 AND stop_count = 1
            AND has_api_request AND record_count = 1 + response_count
            AND ((response_count = 0 AND NOT has_reply) OR (response_count = 1 AND reply != SHA256('') AND answer = reply))
            AND (tenant_id, session, agent) NOT IN known_agents
    ),
    in_window AS (SELECT * FROM hooks WHERE time >= {start} AND time < {end}),
    codex_compactions AS (
        SELECT tenant_id, session, groupArray(time) AS times FROM in_window
        WHERE stream = 'codex.hook' AND event = 'PreCompact' GROUP BY tenant_id, session
    ),
    named AS (
        SELECT tenant_id, 'C2 logs reach raw' AS metric, {session_log_stream} AS label, log AS file,
            toStartOfHour(time) AS hour, false AS is_internal
        FROM in_window WHERE log != '' AND event NOT IN ('SessionStart', 'SessionEnd')
        UNION ALL
        SELECT tenant_id, 'C2 subagent logs reach raw', {session_log_stream}, agent_log, toStartOfHour(time),
            stream = 'claude-code.hook' AND event = 'SubagentStop'
                AND (tenant_id, host, session, prompt, agent, hook_id, time) IN internal_stops
        FROM in_window LEFT JOIN codex_compactions USING (tenant_id, session)
        WHERE agent_log != '' AND NOT (stream = 'codex.hook'
            AND arrayExists(compacted -> dateDiff('second', compacted, time) BETWEEN 0 AND 600, times))
    ),
    coverage AS (
        SELECT *, (tenant_id, label, file) IN (
            SELECT tenant_id, stream, replaceRegexpOne(basename(attribute(LogAttributes, 'scry.file')), '[.]zst$', '') FROM raw_otel_logs
            WHERE stream IN ('claude-code.transcript', 'codex.rollout') AND Timestamp >= agent_evidence_start
        ) AS captured
        FROM named
    )
SELECT 'capture', metric, label,
    uniqExactIf((tenant_id, file), captured), uniqExact((tenant_id, file)), {day_or_hour}
FROM coverage WHERE captured OR NOT is_internal
GROUP BY GROUPING SETS ((metric, label), (metric, label, hour))
