-- usage-cost's records views. Each runs as its reader (SQL SECURITY INVOKER), so every table it
-- reads applies that table's row policy, and each read in it filters by the tenant and the range
-- from the settings a query sends, or by a bound its comment names. The views only usage-cost reads
-- live here, and the call views other features read too, llm_calls and llm_usage_lines, are core's.
-- The views read core's tables, so the set applies after core's.
--
-- Their calls are the ones scry-query's calls_sql counts: each core_llm_call row, a Claude Code OTel
-- facet with no call of its event_id (a side request the transcript doesn't record), and a Codex
-- facet unless its session has a rollout call of the same requested model.

CREATE VIEW IF NOT EXISTS reported_costs
(
    tenant_id                 UUID COMMENT 'The tenant whose cost it is.',
    report_id                 FixedString(16) COMMENT 'The `event_id` of the record that reported it: a Claude Code OTel call or a Codex turn cost.',
    ts                        DateTime64(9, 'UTC') COMMENT 'When the cost was reported.',
    harness                   String COMMENT 'The harness that reported it, such as `codex`.',
    model                     String COMMENT 'Claude Code''s call''s served model, else its requested, or empty for Codex and when unknown.',
    cost_reported_nano_usd    UInt64 COMMENT 'The cost as the harness reported it, in billionths of a dollar.'
)
SQL SECURITY INVOKER
AS WITH
    facets AS (
        SELECT tenant_id, event_id, ts, stream, cost_reported_nano_usd FROM core_llm_call_otel
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
          AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
          AND startsWith(stream, 'claude-code.') AND cost_reported_nano_usd IS NOT NULL)
SELECT facet.tenant_id AS tenant_id, facet.event_id AS report_id, facet.ts AS ts,
    toString(splitByChar('.', facet.stream)[1]) AS harness,
    toString(coalesce(call.served_model, call.requested_model, '')) AS model,
    assumeNotNull(facet.cost_reported_nano_usd) AS cost_reported_nano_usd
FROM facets AS facet
-- A call's model comes from its call, as llm_calls counts calls (a side request's from its own
-- facet), matched by event id alone: the row's time can fall outside the range, since a call's
-- transcript time and OTel time can straddle the range's start, and its session can differ,
-- since a subagent's OTel log names the root session while its call row names the subagent's.
LEFT JOIN (
    SELECT event_id, served_model, requested_model FROM core_llm_call
    WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND event_id IN (SELECT event_id FROM facets)
    UNION ALL
    SELECT event_id, NULL, requested_model FROM core_llm_call_otel
    WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND event_id IN (SELECT event_id FROM facets)
      AND event_id NOT IN (
          SELECT event_id FROM core_llm_call
          WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND startsWith(stream, 'claude-code.')
            AND event_id IN (SELECT event_id FROM facets))) AS call
    ON call.event_id = facet.event_id
UNION ALL
SELECT tenant_id, event_id, ts, toString(splitByChar('.', stream)[1]), '',
    assumeNotNull(cost_reported_nano_usd)
FROM core_codex_turn_cost
WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
  AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
  AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
  AND cost_reported_nano_usd IS NOT NULL
COMMENT 'One row per cost a harness reported in the range: Claude Code''s per call, Codex''s per turn. A Claude Code cost''s call model is looked up by its event id at any time.';

CREATE VIEW IF NOT EXISTS llm_call_idle_gaps
(
    tenant_id                 UUID COMMENT 'The tenant whose call it is.',
    llm_call_id               FixedString(16) COMMENT 'The call''s `event_id`.',
    ts                        DateTime64(9, 'UTC') COMMENT 'When the call''s record places it: a transcript call''s start, an OTel-reported call''s end.',
    session_id                FixedString(16) COMMENT 'The call''s session.',
    harness                   String COMMENT 'The harness that wrote the call, such as `claude-code`.',
    model                     String COMMENT 'The served model, else the requested, or empty when unknown.',
    previous_call_end         Nullable(DateTime64(9, 'UTC')) COMMENT 'When the session''s previous call ended, from its whole history before the range''s end, or null for a session''s first call.',
    idle_seconds              Nullable(Int64) COMMENT 'Seconds from the previous call''s end to this call''s start, else its `ts` when it records no start, or null for a session''s first call.',
    is_idle_past_cache_ttl    Bool COMMENT 'Whether the gap passed the previous call''s prompt cache lifetime: an hour after a one-hour cache write, else five minutes.'
)
SQL SECURITY INVOKER
AS WITH
    -- The sessions of every call row in the range, a superset of the calls' sessions without
    -- their facet checks: each read below keeps to them and joins back to the calls, so a session
    -- no call counts adds nothing, and ClickHouse doesn't run `calls`' checks again at each read.
    call_sessions AS (
        SELECT session_id FROM core_llm_call
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
          AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
        UNION ALL
        SELECT session_id FROM core_llm_call_otel
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
          AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')),
    calls AS (
        SELECT tenant_id, event_id, ts, stream, session_id, start_time, requested_model, served_model
        FROM core_llm_call
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
          AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
        UNION ALL
        SELECT tenant_id, event_id, ts, stream, session_id, NULL, requested_model, NULL
        FROM core_llm_call_otel
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
          AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
          AND ((startsWith(stream, 'claude-code.')
                AND event_id NOT IN (
                    SELECT event_id FROM core_llm_call
                    WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND startsWith(stream, 'claude-code.')
                      AND event_id IN (
                          SELECT event_id FROM core_llm_call_otel
                          WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                            AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
                            AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC'))))
            OR (startsWith(stream, 'codex.')
                AND (session_id, ifNull(requested_model, '')) NOT IN (
                    SELECT session_id, ifNull(requested_model, '') FROM core_llm_call
                    WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND startsWith(stream, 'codex.')
                      AND session_id IN (
                          SELECT session_id FROM core_llm_call_otel
                          WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                            AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
                            AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')))))),
    -- The calls of the in-range calls' sessions before the range's end, counted as calls are,
    -- so a call whose previous call ran before the range still has one.
    previous_calls AS (
        SELECT event_id, session_id, ts, end_time, cache_write_1h FROM core_llm_call
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
          AND session_id IN (SELECT session_id FROM call_sessions)
        UNION ALL
        SELECT event_id, session_id, ts, NULL, check_cache_write_1h FROM core_llm_call_otel
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
          AND session_id IN (SELECT session_id FROM call_sessions)
          AND ((startsWith(stream, 'claude-code.')
                AND event_id NOT IN (
                    SELECT event_id FROM core_llm_call
                    WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND startsWith(stream, 'claude-code.')
                      AND event_id IN (
                          SELECT event_id FROM core_llm_call_otel
                          WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                            AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
                            AND session_id IN (SELECT session_id FROM call_sessions))))
            OR (startsWith(stream, 'codex.')
                AND (session_id, ifNull(requested_model, '')) NOT IN (
                    SELECT session_id, ifNull(requested_model, '') FROM core_llm_call
                    WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND startsWith(stream, 'codex.')
                      AND session_id IN (
                          SELECT session_id FROM core_llm_call_otel
                          WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                            AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
                            AND session_id IN (SELECT session_id FROM call_sessions))))))
SELECT call.tenant_id AS tenant_id, call.event_id AS llm_call_id, call.ts AS ts,
    call.session_id AS session_id, toString(splitByChar('.', call.stream)[1]) AS harness,
    toString(coalesce(call.served_model, call.requested_model, '')) AS model,
    if(toUnixTimestamp64Nano(previous.previous_ts) > 0, previous.end_ts, NULL) AS previous_call_end,
    -- A facet counted as a call has no start_time, so it starts at its ts.
    dateDiff('second', previous_call_end, coalesce(call.start_time, call.ts)) AS idle_seconds,
    -- The lifetime is an hour after a one-hour cache write, else five minutes, Anthropic's and
    -- OpenAI's default. shortcut: the lifetime comes from the previous call alone, though a
    -- one-hour prefix written earlier in the session outlives a five-minute tail, upgrade to the
    -- session's longest live write if the cache-miss detector measures misses this way overcounts.
    toBool(ifNull(idle_seconds > if(ifNull(previous.cache_write_1h_tokens, 0) > 0, 3600, 300), 0))
        AS is_idle_past_cache_ttl
FROM calls AS call
-- A call's end is its own end_time, else its Claude Code stop line's latest time wherever it
-- falls, so it never depends on the range, else its start. An unmatched join fills a time with
-- the epoch.
ASOF LEFT JOIN (
    SELECT session_id AS previous_session_id, ts AS previous_ts,
        coalesce(end_time, if(toUnixTimestamp64Nano(call_end.stop_ts) > 0, call_end.stop_ts, NULL),
            ts) AS end_ts,
        cache_write_1h AS cache_write_1h_tokens
    FROM previous_calls AS previous_call
    LEFT JOIN (
        SELECT event_id AS stop_event_id, max(ts) AS stop_ts
        FROM core_claude_code_llm_call_end
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND session_id IN (SELECT session_id FROM call_sessions)
        GROUP BY stop_event_id) AS call_end
        ON call_end.stop_event_id = previous_call.event_id) AS previous
    ON previous.previous_session_id = call.session_id AND call.ts > previous.previous_ts
COMMENT 'One row per model call in the range, with the idle gap since its session''s previous call ended. The previous call comes from its session''s whole history before the range''s end, its stop line from its session at any time, and its OTel facets are read by the tenant and that end alone.';
