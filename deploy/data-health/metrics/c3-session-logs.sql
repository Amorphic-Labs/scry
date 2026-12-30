-- C3, session logs for sessions with inference: of the sessions with an inference completion (an
-- OTel call facet or a Grok Build OTLP call), those with a session log in raw, graded on
-- the log's stream. Codex can run without a local rollout. A hook with an explicit null or empty
-- path (codex:codex-rs/core/src/session/mod.rs:5527-5539 at rust-v0.165.0) or an ephemeral
-- initialization tied to the conversation proves that, unless a rollout or other evidence
-- contradicts it. A log names its session by its file: Claude
-- Code's main log is <session>.jsonl and a subagent's agent-<agentId>.jsonl below subagents/, keyed on its
-- agent id (crates/harnesses/claude-code/src/capture.rs), Codex's rollout-<time>-<thread>.jsonl.
WITH {end} AS evidence_end,
-- {session_log_evidence}
SELECT 'capture', 'C3 sessions with a log', label, uniqExactIf(session, has_log),
    uniqExactIf(session, has_log OR session NOT IN logless), {week_or_hour}
FROM (
    SELECT {session_log_stream} AS label, (tenant_id, session_id) AS session, session IN logged AS has_log, toStartOfHour(ts) AS hour
    FROM (
        SELECT tenant_id, session_id, stream, ts FROM core_llm_call_otel
        -- Grok's timing facet is the same observation as the call below.
        -- Its end may fall in a different hour from the call's start.
        WHERE stream != 'grok-build.otel' AND ts >= {week_start} AND ts < {end}
        UNION ALL
        SELECT tenant_id, session_id, stream, ts FROM core_llm_call
        WHERE stream = 'grok-build.otel' AND ts >= {week_start} AND ts < {end}
    )
)
GROUP BY GROUPING SETS ((label), (label, hour))
