-- Every model call scry read from a session file of Claude Code or Codex, as its pages add it up, for
-- one slice of the sessions: the harness, then the call's session and request as the harness names
-- them, and its tokens. scry-calls.sh fills in {slice} and {slices}, and
-- deploy/data-health/query.sh {current_call_line}.
WITH cityHash64(session_id) % {slices} = {slice} AS is_in_slice
SELECT splitByChar('.', call.stream)[1], session.native_id, call.request_id, line.input_uncached,
    line.cache_read, line.cache_write_5m, line.cache_write_1h, line.output,
    coalesce(call.output_reasoning, stop.output_reasoning, 0)
FROM (
    SELECT tenant_id, session_id, llm_call_id, sum(ifNull(input_uncached, 0)) AS input_uncached,
        sum(ifNull(cache_read, 0)) AS cache_read, sum(ifNull(cache_write_5m, 0)) AS cache_write_5m,
        sum(ifNull(cache_write_1h, 0)) AS cache_write_1h, sum(ifNull(output, 0)) AS output
    FROM core_llm_call_line
    WHERE {current_call_line} AND is_in_slice
    GROUP BY tenant_id, session_id, llm_call_id
) AS line
INNER JOIN (
    SELECT tenant_id, event_id, stream, request_id, output_reasoning FROM core_llm_call
    -- No file holds the compactions that only OpenTelemetry reported.
    WHERE is_in_slice AND stream IN ('claude-code.transcript', 'codex.rollout')
) AS call ON call.tenant_id = line.tenant_id AND call.event_id = line.llm_call_id
INNER JOIN core_session AS session
    ON session.tenant_id = line.tenant_id AND session.event_id = line.session_id
LEFT JOIN (
    SELECT tenant_id, event_id, output_reasoning FROM core_claude_code_llm_call_end
    -- An end can name another session than its call does.
    WHERE (tenant_id, event_id) IN (SELECT tenant_id, event_id FROM core_llm_call WHERE is_in_slice)
) AS stop ON stop.tenant_id = line.tenant_id AND stop.event_id = line.llm_call_id
-- The lines are stored in the group's order, so it is summed without holding them all.
SETTINGS optimize_aggregation_in_order = 1
