-- Count expected children without a current link, as in pipeline.unlinked_rows.
-- Grade only actionable misses: a Codex try whose spans carry no usage has nothing to link by,
-- so it is reported apart.
-- A Codex session without a rollout has no calls to link to. Even with a rollout, a side
-- model's facet can itself be a published call.
WITH
    rollout_sessions AS (SELECT DISTINCT tenant_id, session_id FROM core_llm_call WHERE stream = 'codex.rollout' AND ts >= {week_start} - INTERVAL 1 DAY),
    attempt_sessions AS (SELECT DISTINCT tenant_id, session_id FROM core_claude_code_api_request WHERE ts >= {week_start}),
    expected AS (
        SELECT tenant_id, stream, raw_table, ts, event_id, edge_kind FROM (
            -- A failed try's request was answered when its transcript holds a call after it and
            -- before the next user line. A request given up on, as at a usage limit, has no call
            -- to link to.
            SELECT attempt.tenant_id AS tenant_id, attempt.stream AS stream, attempt.raw_ref.table AS raw_table,
                attempt.ts AS ts, attempt.event_id AS event_id, 'attempt_of' AS edge_kind
            FROM core_claude_code_api_request AS attempt
            LEFT ANTI JOIN (
                SELECT tenant_id AS attempt_tenant, assumeNotNull(claude_code_api_request_id) AS attempt_id FROM core_llm_call
                WHERE claude_code_api_request_id IS NOT NULL AND (tenant_id, session_id) IN attempt_sessions
            ) AS call ON call.attempt_tenant = attempt.tenant_id AND call.attempt_id = attempt.event_id
            ASOF INNER JOIN (
                SELECT tenant_id, session_id, assumeNotNull(source_offset) AS call_offset FROM core_llm_call
                WHERE stream = 'claude-code.transcript' AND source_offset IS NOT NULL AND (tenant_id, session_id) IN attempt_sessions
            ) AS answer ON answer.tenant_id = attempt.tenant_id AND answer.session_id = attempt.session_id AND answer.call_offset > attempt.source_offset
            ASOF LEFT JOIN (
                SELECT tenant_id, session_id, assumeNotNull(source_offset) AS user_offset FROM core_message
                WHERE stream = 'claude-code.transcript' AND role = 'user' AND source_offset IS NOT NULL AND (tenant_id, session_id) IN attempt_sessions
            ) AS user_line ON user_line.tenant_id = attempt.tenant_id AND user_line.session_id = attempt.session_id AND user_line.user_offset > attempt.source_offset
            WHERE ifNull(answer.call_offset < user_line.user_offset, true)
            UNION ALL
            SELECT tenant_id, stream, raw_ref.table, ts, event_id, 'span_of' FROM core_codex_llm_call_span WHERE (tenant_id, session_id) IN rollout_sessions
            UNION ALL
            SELECT tenant_id, stream, raw_ref.table, ts, event_id, 'tier_of' FROM core_llm_call_otel
            WHERE startsWith(stream, 'codex.') AND (tenant_id, session_id) IN rollout_sessions
                AND (tenant_id, session_id, event_id) NOT IN (
                    SELECT tenant_id, session_id, llm_call_id FROM core_llm_call_line
                    WHERE stream = 'codex.otel' AND ts >= {week_start} AND ts < {end}
                        AND {current_call_line})
            UNION ALL
            SELECT tenant_id, stream, raw_ref.table, ts, event_id, 'parent_tool_call' FROM core_tool_call WHERE parent_event_id IS NULL AND startsWith(native_id, 'exec-')
            UNION ALL
            SELECT tenant_id, stream, raw_ref.table, ts, event_id, 'parent_tool_call' FROM core_wait WHERE parent_event_id IS NULL
            UNION ALL
            SELECT tenant_id, stream, raw_ref.table, ts, event_id, 'end_of' FROM core_wait_end AS wait_end
            LEFT ANTI JOIN (SELECT tenant_id AS wait_tenant, event_id AS wait_id FROM core_wait) AS wait ON wait.wait_tenant = wait_end.tenant_id AND wait.wait_id = wait_end.event_id
            UNION ALL
            SELECT tenant_id, stream, raw_ref.table, ts, event_id, 'summary_of' FROM core_llm_call WHERE stream = 'claude-code.otel' AND status NOT IN ('error', 'cancelled')
        )
        WHERE ts >= {week_start} AND ts < {end}
    ),
    -- Each expected child's links in their units' newest batches (`current_links_sql`).
    links AS (
        SELECT tenant_id, if(kind = 'flagged_span', 'span_of', kind) AS edge, child_event_id,
            max(kind != 'flagged_span') AS is_linked
        FROM core_link
        PREWHERE child_event_id IN (SELECT event_id FROM expected)
        WHERE (tenant_id, linker, unit, linker_version, generation, _block_number) IN (
            SELECT tenant_id, linker, unit, newest.1, newest.2, newest.3 FROM (
                SELECT tenant_id, linker, unit, max((linker_version, generation, _block_number)) AS newest
                FROM core_link WHERE kind = 'batch' GROUP BY tenant_id, linker, unit))
        GROUP BY tenant_id, edge, child_event_id
    ),
    -- Keep hourly counts and only the IDs that need evidence. A flag counts
    -- as a miss but rules out unavailable usage. A link wins over a flag.
    (
        SELECT groupArray((edge_kind, label, hour, misses, total, candidates))
        FROM (
            SELECT edge_kind, {stream_label} AS label, toStartOfHour(ts) AS hour,
                countIf(NOT ifNull(is_linked, 0)) AS misses, count() AS total,
                groupArrayIf((expected.tenant_id, event_id), edge_kind = 'span_of' AND is_linked IS NULL) AS candidates
            FROM expected LEFT JOIN links ON links.tenant_id = expected.tenant_id
                AND links.edge = expected.edge_kind AND links.child_event_id = expected.event_id
            GROUP BY edge_kind, label, hour
        )
    ) AS hourly_counts,
    hourly AS (
        SELECT h.1 AS edge_kind, h.2 AS label, h.3 AS hour, h.4 AS misses, h.5 AS total, h.6 AS candidates
        FROM (SELECT arrayJoin(hourly_counts) AS h)
    ),
    -- Materialize the samples once for the normalized and raw evidence checks.
    (
        SELECT groupArray((tenant_id, event_id, trace_id, span_id, assumeNotNull(parent_span_id), turn_id))
        FROM core_codex_llm_call_span
        WHERE stream = 'codex.otel' AND raw_ref.table = 'raw_otel_traces' AND kind = 'codex.sampling'
            AND ts >= {week_start} AND ts < {end} AND (tenant_id, session_id) IN rollout_sessions
            AND turn_id IS NOT NULL AND match(trace_id, '^[0-9a-f]{32}$')
            AND match(span_id, '^[0-9a-f]{16}$') AND match(parent_span_id, '^[0-9a-f]{16}$')
            AND span_id != parent_span_id AND ts = start_time AND end_time >= start_time
            AND (tenant_id, event_id) IN (SELECT arrayJoin(candidates) FROM hourly)
    ) AS missing_samples,
    missing AS (
        SELECT s.1 AS tenant_id, s.2 AS event_id, s.3 AS trace_id, s.4 AS sample, s.5 AS request, s.6 AS turn_id
        FROM (SELECT arrayJoin(missing_samples) AS s)
    ),
    -- SpanOf groups by the try's id even when the try itself is absent.
    -- Sampling and receiving_stream are siblings. Only the latter has usage children.
    tries AS (
        SELECT tenant_id, trace_id, event_id, sample, request,
            countIf(span_id = request) AS parents,
            maxIf(ifNull(parent_span_id, ''), span_id = request) AS request_parent,
            countIf(kind = 'receiving_stream' AND parent_span_id = request) AS streams,
            maxIf(span_id, kind = 'receiving_stream') AS receiver
        FROM (
            SELECT tenant_id, trace_id, span_id, parent_span_id, kind, turn_id AS try_turn,
                stream = 'codex.otel' AND raw_ref.table = 'raw_otel_traces' AND end_time >= start_time
                    AND (kind = 'codex.sampling' OR session_id IS NULL)
                    AND (kind != 'receiving_stream' OR turn_id IS NULL) AS is_valid
            FROM core_codex_llm_call_span
            WHERE (tenant_id, trace_id) IN (SELECT tenant_id, trace_id FROM missing)
        ) AS spans INNER JOIN missing USING (tenant_id, trace_id)
        WHERE span_id = request OR parent_span_id = request OR parent_span_id = sample
        GROUP BY tenant_id, trace_id, event_id, sample, request
        HAVING min(is_valid) AND countIf(kind = 'codex.sampling') = 1
            AND parents = countIf(kind = 'try_run_sampling_request' AND span_id = request AND try_turn = turn_id)
            AND count() = 1 + parents + streams
            AND ((parents = 0 AND streams = 0) OR (parents = 1 AND streams = 1
                -- A try cannot descend from itself or either of its children.
                AND NOT has([request, sample, receiver], request_parent)
                AND match(receiver, '^[0-9a-f]{16}$') AND receiver != sample AND receiver != request))
    ),
    -- Evidence can straddle either window boundary. Check raw exports too:
    -- an unnormalized stream or even partial usage is still a defect to grade.
    unavailable AS (
        SELECT tenant_id, event_id
        FROM (
            SELECT tenant_id, TraceId AS trace_id, SpanId, ParentSpanId, SpanName, SpanAttributes
            FROM raw_otel_traces
            -- Reject unrelated traces before hashing the tenant and trace together.
            PREWHERE stream = 'codex.otel' AND TraceId IN (SELECT trace_id FROM tries)
                AND (tenant_id, TraceId) IN (SELECT tenant_id, trace_id FROM tries)
        ) AS raw INNER JOIN tries USING (tenant_id, trace_id)
        WHERE SpanId = sample OR SpanId = request OR ParentSpanId = request OR ParentSpanId = sample
            OR (streams = 1 AND (SpanId = receiver OR ParentSpanId = receiver))
        GROUP BY tenant_id, trace_id, event_id, sample, request, request_parent, parents, streams, receiver
        HAVING countIf(SpanId = sample) = 1
            AND countIf(SpanId = sample AND SpanName = 'codex.sampling' AND ParentSpanId = request
                AND SpanAttributes['conversation.id'] != '' AND SpanAttributes['turn.id'] != '') = 1
            AND countIf(SpanId = request) = parents
            AND countIf(SpanName = 'try_run_sampling_request' AND SpanId = request
                AND ParentSpanId = request_parent AND SpanAttributes['turn_id'] != '') = parents
            AND countIf(SpanName = 'codex.sampling') = 1
            AND countIf(SpanName = 'receiving_stream') = streams AND countIf(SpanId = receiver) = streams
            AND countIf(SpanName = 'receiving_stream' AND SpanId = receiver AND ParentSpanId = request) = streams
            AND countIf(arrayExists(k -> startsWith(k, 'gen_ai.usage.') OR startsWith(k, 'codex.usage.'), mapKeys(SpanAttributes))) = 0
            AND (tenant_id, trace_id, receiver) NOT IN (
                SELECT tenant_id, trace_id, parent_span_id FROM core_codex_llm_call_span
                WHERE (tenant_id, trace_id) IN (SELECT tenant_id, trace_id FROM tries))
    ),
    counts AS (
        SELECT edge_kind, label, hour, sum(hourly.misses) AS misses, sum(hourly.total) AS total,
            sum(arrayCount(id -> id IN unavailable, candidates)) AS absent
        FROM hourly
        GROUP BY GROUPING SETS ((edge_kind, label), (edge_kind, label, hour))
    )
-- The weekly note reports the original population. An all-unavailable hour
-- still returns a reading of zero over zero.
SELECT stage, concat('unlinked ', edge_kind), label, if(stage = 'link', misses - absent, absent),
    if(stage = 'link', total - absent, total), {week_or_hour}
FROM counts
ARRAY JOIN if(absent > 0 AND hour = toDateTime(0), ['link', 'unavailable'], ['link']) AS stage
