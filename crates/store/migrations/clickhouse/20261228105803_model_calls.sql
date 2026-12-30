-- Core's model call tables: each call, what other records add to it, and the requests, errors,
-- compactions and quota around it.

-- One row per logical model request, which counts its tokens.
CREATE TABLE IF NOT EXISTS core_llm_call
(
    tenant_id                  UUID,
    event_id                   FixedString(16),
    ts                         DateTime64(9, 'UTC'),
    host                       LowCardinality(String),
    stream                     LowCardinality(String),
    harness_version            LowCardinality(String),
    normalizer_version         UInt32,
    raw_ref                    Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes                 Map(LowCardinality(String), String),

    session_id                 FixedString(16),
    root_session_id            Nullable(FixedString(16)),
    turn_id                    Nullable(FixedString(16)),
    parent_event_id            Nullable(FixedString(16)),
    start_time                 DateTime64(9, 'UTC'),
    end_time                   Nullable(DateTime64(9, 'UTC')),
    status                     LowCardinality(String),
    trace_id                   Nullable(String),
    span_id                    Nullable(String),

    request_id                 String,
    -- The call's own HTTP attempt in core_claude_code_api_request, which holds its digest and
    -- requested speed.
    claude_code_api_request_id Nullable(FixedString(16)),
    claude_code_agent_id       Nullable(String),
    -- The subagent's type, from the transcript's attributionAgent.
    claude_code_agent_name     Nullable(String),
    source_offset              Nullable(UInt64),
    requested_model            LowCardinality(Nullable(String)),
    served_model               LowCardinality(Nullable(String)),
    reasoning_effort           LowCardinality(Nullable(String)),
    input_uncached             Nullable(UInt64),
    cache_read                 Nullable(UInt64),
    cache_write_5m             Nullable(UInt64),
    cache_write_1h             Nullable(UInt64),
    output                     Nullable(UInt64),
    -- A part of output, never summed with the buckets.
    output_reasoning           Nullable(UInt64),
    service_tier               LowCardinality(Nullable(String)),
    claude_code_inference_geo  LowCardinality(Nullable(String)),
    speed                      LowCardinality(Nullable(String)),
    requested_speed            LowCardinality(Nullable(String)),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- What OTel knows about a call that its own row doesn't, under the call's event_id, or under its
-- own native ids where the record can't name the call, which the linking stage then attaches. A
-- facet with no call of its own counts as its call.
CREATE TABLE IF NOT EXISTS core_llm_call_otel
(
    tenant_id                   UUID,
    event_id                    FixedString(16),
    ts                          DateTime64(9, 'UTC'),
    host                        LowCardinality(String),
    stream                      LowCardinality(String),
    harness_version             LowCardinality(String),
    normalizer_version          UInt32,
    raw_ref                     Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes                  Map(LowCardinality(String), String),

    session_id                  FixedString(16),
    turn_id                     Nullable(FixedString(16)),
    duration_ms                 Nullable(UInt64),
    ttft_ms                     Nullable(UInt64),
    http_status                 Nullable(UInt16),
    requested_model             LowCardinality(Nullable(String)),
    reasoning_effort            LowCardinality(Nullable(String)),
    output_reasoning            Nullable(UInt64),
    cost_reported_nano_usd      Nullable(UInt64),
    service_tier                LowCardinality(Nullable(String)),
    requested_speed             LowCardinality(Nullable(String)),
    -- Null means unknown, as for a login whose records name no account. claude_code_organization_id
    -- is the organization of Claude Code's claude.ai login, null under an API key or a cloud
    -- provider, and claude_code_user_id the user id Claude Code sent, a random id per install or a
    -- gateway login's subject.
    account                     Nullable(String),
    user_email                  Nullable(String),
    claude_code_organization_id Nullable(String),
    claude_code_user_id         Nullable(String),
    person                      Nullable(String),
    -- The skill, MCP tool, subagent and plugin Claude Code attributes the call to, as written.
    claude_code_skill_name      Nullable(String),
    claude_code_mcp_server_name Nullable(String),
    claude_code_mcp_tool_name   Nullable(String),
    claude_code_agent_name      Nullable(String),
    claude_code_plugin_name     Nullable(String),
    -- The tokens as OTel reports them, for a join's check that the facet matches its call, which
    -- owns the tokens. Only a facet with no call of its own counts them.
    check_input_uncached        Nullable(UInt64),
    check_cache_read            Nullable(UInt64),
    check_cache_write_5m        Nullable(UInt64),
    check_cache_write_1h        Nullable(UInt64),
    check_output                Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- What Antigravity's local generation record measures of a call. The transcript owns the call, so a
-- row here never makes one. It names the call in llm_call_id, under an event_id of its own, because
-- a later generation record can supply the first token or response model missing from an earlier
-- read.
CREATE TABLE IF NOT EXISTS core_antigravity_generation
(
    tenant_id          UUID,
    event_id           FixedString(16),
    ts                 DateTime64(9, 'UTC'),
    host               LowCardinality(String),
    stream             LowCardinality(String),
    harness_version    LowCardinality(String),
    normalizer_version UInt32,
    raw_ref            Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes         Map(LowCardinality(String), String),

    session_id         FixedString(16),
    llm_call_id        FixedString(16),
    start_time         DateTime64(9, 'UTC'),
    end_time           DateTime64(9, 'UTC'),
    ttft_ms            Nullable(UInt64),
    output_reasoning   Nullable(UInt64),
    response_model     LowCardinality(Nullable(String)),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- A Claude Code call's end, from its stop line, under the call's event_id.
CREATE TABLE IF NOT EXISTS core_claude_code_llm_call_end
(
    tenant_id          UUID,
    event_id           FixedString(16),
    ts                 DateTime64(9, 'UTC'),
    host               LowCardinality(String),
    stream             LowCardinality(String),
    harness_version    LowCardinality(String),
    normalizer_version UInt32,
    raw_ref            Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes         Map(LowCardinality(String), String),

    session_id         FixedString(16),
    turn_id            Nullable(FixedString(16)),
    stop_reason        LowCardinality(String),
    output             Nullable(UInt64),
    -- The thinking part of the output, which only the stop line holds.
    output_reasoning   Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One entry of a Claude Code call's `usage.iterations`. When a call has iterations, they count its
-- tokens and cost, not the call's own buckets.
CREATE TABLE IF NOT EXISTS core_claude_code_llm_call_iteration
(
    tenant_id          UUID,
    event_id           FixedString(16),
    ts                 DateTime64(9, 'UTC'),
    host               LowCardinality(String),
    stream             LowCardinality(String),
    harness_version    LowCardinality(String),
    normalizer_version UInt32,
    raw_ref            Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes         Map(LowCardinality(String), String),

    session_id         FixedString(16),
    turn_id            Nullable(FixedString(16)),
    parent_event_id    FixedString(16),
    iteration          UInt32,
    model              LowCardinality(Nullable(String)),
    input_uncached     Nullable(UInt64),
    cache_read         Nullable(UInt64),
    cache_write_5m     Nullable(UInt64),
    cache_write_1h     Nullable(UInt64),
    output             Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, parent_event_id, iteration)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per transcript `api-request` line, an HTTP attempt. A call joins its own attempt on
-- core_llm_call.claude_code_api_request_id, and the linking stage links the others with
-- `attempt_of`.
CREATE TABLE IF NOT EXISTS core_claude_code_api_request
(
    tenant_id          UUID,
    event_id           FixedString(16),
    ts                 DateTime64(9, 'UTC'),
    host               LowCardinality(String),
    stream             LowCardinality(String),
    harness_version    LowCardinality(String),
    normalizer_version UInt32,
    raw_ref            Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes         Map(LowCardinality(String), String),

    session_id         FixedString(16),
    agent_id           Nullable(String),
    source_offset      UInt64,
    request_digest     Nullable(String),
    requested_speed    LowCardinality(Nullable(String)),
    query_source       LowCardinality(Nullable(String)),
    -- How to rebuild what the attempt sent: the first `keep` messages of its base attempt, then one
    -- message per tail hash. Its params and cacheControl are in core_content_claude_code_requests
    -- under the same event_id.
    base               Nullable(FixedString(16)),
    keep               UInt32,
    tail               Array(FixedString(32)),
    shape_hash         Nullable(FixedString(32)),
    withheld           Array(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- The kind and hash of each Claude Code request replay part, under the event_id of its
-- core_content_claude_code_request_parts row, so a reader without the content permission, such as a
-- monitor, can tell which hashes a session's parts hold without reading their bodies.
CREATE TABLE IF NOT EXISTS core_claude_code_request_part
(
    tenant_id          UUID,
    event_id           FixedString(16),
    ts                 DateTime64(9, 'UTC'),
    host               LowCardinality(String),
    stream             LowCardinality(String),
    harness_version    LowCardinality(String),
    normalizer_version UInt32,
    raw_ref            Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes         Map(LowCardinality(String), String),

    session_id         FixedString(16),
    kind               LowCardinality(String),
    hash               FixedString(32),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per `model_fallback` or `model_refusal_fallback` line, which marks the later calls it
-- covers as served by another model. A query reads a session's rows, or its root session's for a
-- session-wide fallback.
CREATE TABLE IF NOT EXISTS core_claude_code_model_fallback
(
    tenant_id          UUID,
    event_id           FixedString(16),
    ts                 DateTime64(9, 'UTC'),
    host               LowCardinality(String),
    stream             LowCardinality(String),
    harness_version    LowCardinality(String),
    normalizer_version UInt32,
    raw_ref            Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes         Map(LowCardinality(String), String),

    session_id         FixedString(16),
    turn_id            Nullable(FixedString(16)),
    scope              LowCardinality(String),
    original_model     LowCardinality(Nullable(String)),
    fallback_model     LowCardinality(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per Claude Code span, keyed on its span id: model requests, tool calls, permission checks
-- and turns. step_event_id names the call of a model request's span and the tool call of a tool's.
CREATE TABLE IF NOT EXISTS core_claude_code_span
(
    tenant_id            UUID,
    event_id             FixedString(16),
    ts                   DateTime64(9, 'UTC'),
    host                 LowCardinality(String),
    stream               LowCardinality(String),
    harness_version      LowCardinality(String),
    normalizer_version   UInt32,
    raw_ref              Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes           Map(LowCardinality(String), String),

    session_id           FixedString(16),
    kind                 LowCardinality(String),
    trace_id             String,
    span_id              String,
    parent_span_id       Nullable(String),
    start_time           DateTime64(9, 'UTC'),
    end_time             DateTime64(9, 'UTC'),
    step_event_id        Nullable(FixedString(16)),
    provider             LowCardinality(Nullable(String)),
    bash_command_class   LowCardinality(Nullable(String)),
    permission_decision  LowCardinality(Nullable(String)),
    decision_source      LowCardinality(Nullable(String)),
    interaction_sequence Nullable(UInt64),
    queued_send_count    Nullable(UInt64),
    trace_parent_source  LowCardinality(Nullable(String)),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1,
    INDEX step_event_id_idx step_event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
-- A permission check joins its tool call's span, and an interaction its calls' spans, on the trace
-- and span within one session.
ORDER BY (tenant_id, session_id, trace_id, span_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per span of a Codex sampling try. Only `codex.sampling` names the session, so the table
-- is keyed by trace.
CREATE TABLE IF NOT EXISTS core_codex_llm_call_span
(
    tenant_id            UUID,
    event_id             FixedString(16),
    ts                   DateTime64(9, 'UTC'),
    host                 LowCardinality(String),
    stream               LowCardinality(String),
    harness_version      LowCardinality(String),
    normalizer_version   UInt32,
    raw_ref              Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes           Map(LowCardinality(String), String),

    session_id           Nullable(FixedString(16)),
    turn_id              Nullable(FixedString(16)),
    kind                 LowCardinality(String),
    trace_id             String,
    span_id              String,
    parent_span_id       Nullable(String),
    start_time           DateTime64(9, 'UTC'),
    end_time             DateTime64(9, 'UTC'),
    -- Only for a join's check that the span matches its call, never summed.
    check_input_uncached Nullable(UInt64),
    check_cache_read     Nullable(UInt64),
    check_cache_write_5m Nullable(UInt64),
    check_cache_write_1h Nullable(UInt64),
    check_output         Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1,
    -- A unit finds its traces through the rows that name its session or turn.
    INDEX session_id_idx session_id TYPE bloom_filter GRANULARITY 1,
    INDEX turn_id_idx turn_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, trace_id, span_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- What `codex.turn_cost` reported for a turn, under the turn's event_id, never summed with an
-- estimated cost.
CREATE TABLE IF NOT EXISTS core_codex_turn_cost
(
    tenant_id              UUID,
    event_id               FixedString(16),
    ts                     DateTime64(9, 'UTC'),
    host                   LowCardinality(String),
    stream                 LowCardinality(String),
    harness_version        LowCardinality(String),
    normalizer_version     UInt32,
    raw_ref                Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes             Map(LowCardinality(String), String),

    session_id             FixedString(16),
    turn_id                FixedString(16),
    cost_reported_nano_usd UInt64,
    speed                  LowCardinality(Nullable(String)),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per model request that failed, or try that failed or was cancelled.
CREATE TABLE IF NOT EXISTS core_error
(
    tenant_id            UUID,
    event_id             FixedString(16),
    ts                   DateTime64(9, 'UTC'),
    host                 LowCardinality(String),
    stream               LowCardinality(String),
    harness_version      LowCardinality(String),
    normalizer_version   UInt32,
    raw_ref              Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes           Map(LowCardinality(String), String),

    session_id           FixedString(16),
    turn_id              Nullable(FixedString(16)),
    llm_call_id          Nullable(FixedString(16)),
    class                LowCardinality(Nullable(String)),
    http_status          Nullable(UInt16),
    api_error_code       LowCardinality(Nullable(String)),
    -- The failure's group, a hash of its own error facts, set only on a failure for good.
    error_fingerprint    Nullable(UInt64),
    provider             LowCardinality(Nullable(String)),
    is_retryable         Nullable(Bool),
    requested_speed      LowCardinality(Nullable(String)),
    is_cost_unknown      Bool,
    claude_code_agent_id Nullable(String),
    source_offset        Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

CREATE TABLE IF NOT EXISTS core_compaction
(
    tenant_id              UUID,
    event_id               FixedString(16),
    ts                     DateTime64(9, 'UTC'),
    host                   LowCardinality(String),
    stream                 LowCardinality(String),
    harness_version        LowCardinality(String),
    normalizer_version     UInt32,
    raw_ref                Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes             Map(LowCardinality(String), String),

    session_id             FixedString(16),
    root_session_id        Nullable(FixedString(16)),
    turn_id                Nullable(FixedString(16)),
    parent_event_id        Nullable(FixedString(16)),
    start_time             DateTime64(9, 'UTC'),
    end_time               Nullable(DateTime64(9, 'UTC')),
    status                 LowCardinality(String),
    trace_id               Nullable(String),
    span_id                Nullable(String),

    trigger                LowCardinality(Nullable(String)),
    llm_call_id            Nullable(FixedString(16)),
    tokens_before          Nullable(UInt64),
    tokens_after           Nullable(UInt64),
    tokens_after_estimated Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One reading of one quota window of a login, keyed on (account, window, fetch time).
CREATE TABLE IF NOT EXISTS core_quota_sample
(
    tenant_id                                      UUID,
    event_id                                       FixedString(16),
    ts                                             DateTime64(9, 'UTC'),
    host                                           LowCardinality(String),
    stream                                         LowCardinality(String),
    harness_version                                LowCardinality(String),
    normalizer_version                             UInt32,
    raw_ref                                        Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes                                     Map(LowCardinality(String), String),

    harness                                        LowCardinality(String),
    session_id                                     Nullable(FixedString(16)),
    account                                        Nullable(String),
    window                                         LowCardinality(String),
    -- The window's length as its harness states it, so the Codex first-snapshot rule starts a
    -- period from its exact length rather than its name's shortest.
    window_minutes                                 Nullable(UInt64),
    used_basis_points                              Nullable(UInt32),
    resets_at                                      Nullable(DateTime64(9, 'UTC')),
    fetched_at                                     DateTime64(9, 'UTC'),
    source                                         LowCardinality(String),
    -- Claude Code's extra-usage state beside its counter, so a null counter reads as "off" with its
    -- reason rather than as no data.
    claude_code_extra_usage_used_cents             Nullable(UInt64),
    claude_code_extra_usage_is_enabled             Nullable(Bool),
    claude_code_extra_usage_disabled_reason        LowCardinality(Nullable(String)),
    claude_code_extra_usage_is_spend_limit_reached Nullable(Bool),
    claude_code_extra_usage_is_user_disabled       Nullable(Bool),
    claude_code_extra_usage_monthly_limit_cents    Nullable(UInt64),
    claude_code_extra_usage_currency               LowCardinality(Nullable(String)),
    codex_is_ordinary_usage_allowed                Nullable(Bool),
    codex_has_credits                              Nullable(Bool),
    -- Codex's plan, which comes with every rate-limit snapshot.
    codex_plan_type                                LowCardinality(Nullable(String)),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, harness, window, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;
