-- Shared by session-log coverage and the background session fact checks.
    {week_start} - INTERVAL 1 DAY AS evidence_start,
    {session_key} AS session_key,
    -- A reverted thread appends an underscore and a rollout id (codex capture/ids.rs).
    path -> splitByChar('_', replaceRegexpAll(basename(path),
        '^rollout-[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}-[0-9]{2}-[0-9]{2}-|[.]jsonl([.]zst)?$', ''))[1] AS rollout_thread,
    logged AS (
        SELECT DISTINCT tenant_id, session_key(harness, native) AS session_id
        FROM (
            SELECT DISTINCT tenant_id, splitByChar('.', stream)[1] AS harness,
                if(stream = 'codex.rollout', rollout_thread(LogAttributes['scry.file']),
                    replaceRegexpAll(basename(LogAttributes['scry.file']), '^agent-|[.]jsonl([.]zst)?$', '')) AS native
            FROM raw_otel_logs
            PREWHERE stream IN ('claude-code.transcript', 'codex.rollout')
                AND Timestamp >= evidence_start AND Timestamp < evidence_end
            UNION ALL
            -- The ACP envelope names the session; every file is named updates.jsonl.
            SELECT DISTINCT tenant_id, 'grok-build', JSONExtractString(Body, 'params', 'sessionId')
            FROM raw_otel_logs
            PREWHERE stream = 'grok-build.updates' AND Timestamp >= evidence_start AND Timestamp < evidence_end
            WHERE JSONExtractString(Body, 'method') = 'session/update'
        )
        WHERE native != ''
    ),
    events AS (
        -- As in Codex capture/ids.rs, a present event.name takes precedence even when empty.
        SELECT tenant_id, TraceId, SpanId, Timestamp, LogAttributes['conversation.id'] AS conversation,
            if(mapContains(LogAttributes, 'event.name'), LogAttributes['event.name'], EventName)
                = 'codex.conversation_starts' AS is_start
        FROM raw_otel_logs
        PREWHERE stream = 'codex.otel' AND Timestamp >= evidence_start AND Timestamp < evidence_end
    ),
    -- A start without a trace id can contradict earlier temporary evidence but cannot match a span.
    start_traces AS (SELECT tenant_id, TraceId FROM events WHERE is_start),
    trace_evidence AS (
        SELECT tenant_id, TraceId, SpanId AS init_span, Timestamp, conversation, is_start,
            false AS is_persistence_span, false AS is_ephemeral, false AS has_span_conversation_id
        FROM events
        WHERE (tenant_id, TraceId) IN start_traces
        UNION ALL
        -- A nested tool dispatch names its conversation on the event alone.
        -- Keep the span itself even when its event list is empty.
        SELECT tenant_id, TraceId, ParentSpanId, Timestamp,
            arrayJoin(arrayPushFront(arrayMap(event -> event['conversation.id'], `Events.Attributes`),
                SpanAttributes['conversation.id'])), false,
            -- Later evidence can contradict a temporary start, never establish it.
            SpanName = 'session_init.thread_persistence', Timestamp < {end} AND SpanAttributes['session_init.ephemeral'] = 'true',
            SpanAttributes['conversation.id'] != ''
        FROM raw_otel_traces
        PREWHERE stream = 'codex.otel' AND Timestamp >= evidence_start AND Timestamp < evidence_end
        WHERE TraceId != '' AND (tenant_id, TraceId) IN start_traces
    ),
    starts AS (
        -- Each distinct start needs a persistence span. An empty span id requires a named conversation.
        SELECT tenant_id, TraceId, groupUniqArrayIf(conversation, is_start) AS conversations,
            groupUniqArrayIf(init_span, is_start) AS init_spans,
            maxIf(Timestamp, is_start) < {end}
                AND uniqExactIf(conversation, is_start OR conversation != '') = 1
                AND minIf(is_ephemeral, is_persistence_span)
                AND uniqExactIf((init_span, Timestamp), is_start) = length(init_spans)
                AND hasAll(groupUniqArrayIf(init_span,
                    is_persistence_span AND (init_span != '' OR has_span_conversation_id)), init_spans) AS is_logless
        FROM trace_evidence
        GROUP BY tenant_id, TraceId
    ),
    hooks AS (
        SELECT tenant_id, JSONExtractString(Body, 'session_id') AS root, JSONExtractString(Body, 'agent_id') AS agent,
            JSONExtractString(Body, 'hook_event_name') = 'SubagentStop' AS is_agent_stop,
            JSONExtractString(Body, 'transcript_path') AS path,
            JSONExtractString(Body, 'agent_transcript_path') AS agent_path,
            JSONType(Body, 'session_id') = 'String' AND root != ''
                AND JSONType(Body, 'agent_id') IN ('Null', 'String')
                AND arrayUniq(JSONExtractKeys(Body)) = JSONLength(Body) AS can_prove_logless,
            can_prove_logless AND JSONExtractRaw(Body, 'transcript_path') IN ('null', '""') AS is_logless,
            can_prove_logless AND JSONExtractRaw(Body, 'agent_transcript_path') IN ('null', '""') AS is_agent_logless
        FROM raw_otel_logs
        PREWHERE stream = 'codex.hook' AND Timestamp >= evidence_start AND Timestamp < evidence_end
    ),
    logless AS (
        SELECT tenant_id, session_key('codex', native) AS session_id
        FROM (
            -- An unmatched start may be a persistent resume of a previously temporary session.
            SELECT tenant_id, arrayJoin(conversations) AS native, is_logless FROM starts
            UNION ALL
            -- A persistent resume overrides an earlier temporary start.
            SELECT tenant_id, SpanAttributes['conversation.id'], false
            FROM raw_otel_traces
            PREWHERE stream = 'codex.otel' AND Timestamp >= evidence_start AND Timestamp < evidence_end
                AND SpanName = 'session_init.thread_persistence'
            WHERE SpanAttributes['session_init.ephemeral'] != 'true'
            UNION ALL
            -- The rollout filename can name a different thread from the session tree's root.
            -- SubagentStop names the parent's rollout and the child's path separately.
            SELECT tenant_id, evidence.1, evidence.2 FROM hooks
            ARRAY JOIN [(rollout_thread(path), false), (rollout_thread(agent_path), false),
                (if(is_agent_stop OR agent != '', agent, root), if(is_agent_stop, is_agent_logless, is_logless))] AS evidence
        )
        WHERE native != ''
        GROUP BY tenant_id, native
        HAVING min(is_logless)
    )
