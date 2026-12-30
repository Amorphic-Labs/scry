-- latency's records view. It runs as its reader (SQL SECURITY INVOKER), so every table it reads
-- applies that table's row policy, and each read in it filters by the tenant and the range from the
-- settings a query sends, or by a key of the range's rows. It reads core's tables, so the set
-- applies after core's. The model calls' latencies are core's llm_calls.

CREATE VIEW IF NOT EXISTS turn_latencies
(
    tenant_id      UUID COMMENT 'The tenant whose turn it is.',
    turn_id        FixedString(16) COMMENT 'The turn''s `event_id`.',
    ts             DateTime64(9, 'UTC') COMMENT 'When the turn started.',
    session_id     FixedString(16) COMMENT 'The turn''s session.',
    harness        String COMMENT 'The harness that wrote the turn, from its stream''s owner, such as `codex`.',
    started_by     LowCardinality(String) COMMENT 'Who started the turn, `person` or `harness`, or empty when the harness doesn''t record it.',
    person_id      String COMMENT 'Whose turn it is, as the person''s id: the person its host maps to, or empty when no mapping names one.',
    duration_ms    Nullable(UInt64) COMMENT 'Milliseconds from the turn''s start to its latest end report, or null while it has none or when that end precedes the start.',
    ttft_ms        Nullable(UInt64) COMMENT 'Milliseconds from the turn''s start to the model''s first token, as Codex reports it at the turn''s end; null for Claude Code, which reports none per turn.',
    interaction_ms Nullable(UInt64) COMMENT 'Claude Code''s interaction span of the turn, from the prompt to the end of its `Stop` hooks, in milliseconds; null for Codex and when no span arrived.'
)
SQL SECURITY INVOKER
AS WITH
    turns AS (
        SELECT tenant_id, event_id, ts, session_id, host, stream, started_by, start_time FROM core_turn
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
          AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')),
    -- A turn's end report names the turn in turn_id under an id of its own, as Claude Code's do,
    -- or reuses the turn's id. Its end is the latest report, whose Codex TTFT rides in a tuple
    -- since argMax skips a null.
    ending AS (
        SELECT ifNull(turn_id, event_id) AS ended_id, max(end_time) AS ended_at,
            tupleElement(argMax(tuple(codex_ttft_ms), end_time), 1) AS ttft_ms
        FROM core_turn_end
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
          AND session_id IN (SELECT session_id FROM turns)
          AND ifNull(turn_id, event_id) IN (SELECT event_id FROM turns)
        GROUP BY ended_id),
    -- scry-query's claude_code_turn_spans_sql, read by the turns' sessions: an interaction names
    -- no turn, so it reaches its turn as the parent span of its turn's llm_request spans.
    interaction AS (
        SELECT child.turn_id AS turn_id,
            -- A span's end is its start plus an unsigned duration, so it can't precede the start.
            toNullable(any(toUInt64(dateDiff('millisecond', span.start_time, span.end_time))))
                AS interaction_ms
        FROM (SELECT session_id, trace_id, span_id, start_time, end_time FROM core_claude_code_span
              WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                AND session_id IN (SELECT session_id FROM turns)
                AND kind = 'claude_code.interaction') AS span
        INNER JOIN (
            SELECT DISTINCT request.session_id AS session_id, request.trace_id AS trace_id,
                assumeNotNull(request.parent_span_id) AS parent_span_id,
                assumeNotNull(call.turn_id) AS turn_id
            FROM (SELECT session_id, trace_id, parent_span_id, step_event_id FROM core_claude_code_span
                  WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                    AND session_id IN (SELECT session_id FROM turns)
                    AND kind = 'claude_code.llm_request' AND parent_span_id IS NOT NULL) AS request
            INNER JOIN (SELECT event_id, turn_id FROM core_llm_call
                        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                          AND session_id IN (SELECT session_id FROM turns)
                          AND turn_id IS NOT NULL) AS call
                ON call.event_id = request.step_event_id) AS child
            ON child.session_id = span.session_id AND child.trace_id = span.trace_id
            AND child.parent_span_id = span.span_id
        GROUP BY turn_id)
SELECT turn.tenant_id AS tenant_id, turn.event_id AS turn_id, turn.ts AS ts,
    turn.session_id AS session_id, toString(splitByChar('.', turn.stream)[1]) AS harness,
    toString(ifNull(turn.started_by, '')) AS started_by,
    ifNull(toString(host_person_id), '') AS person_id,
    -- An unmatched join's end reads as the epoch, which precedes every start.
    if(ending.ended_at < turn.start_time, NULL,
        toNullable(toUInt64(dateDiff('millisecond', turn.start_time, ending.ended_at)))) AS duration_ms,
    ending.ttft_ms AS ttft_ms,
    interaction.interaction_ms AS interaction_ms
FROM turns AS turn
LEFT JOIN ending ON ending.ended_id = turn.event_id
LEFT JOIN interaction ON interaction.turn_id = turn.event_id
-- Joins on core_people, never a dictionary: the readers' row policy binds a table, while a
-- dictionary lookup takes any tenant's key. A turn has no OTel record, so its host's person is
-- its person.
LEFT JOIN (
    SELECT identity AS host_identity, person_id AS host_person_id FROM core_people
    WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND identity_kind = 'host') AS host_people
    ON host_people.host_identity = toString(turn.host)
COMMENT 'One row per turn that started in the range, with its duration, Codex''s time to first token and Claude Code''s interaction span.';
