-- Core's tool call, permission wait and hook tables.

-- One row per tool call. How it ended is in core_tool_call_end, its permission decision in
-- core_tool_call_decision, its arguments in core_content_tool_io and its result in
-- core_content_tool_results.
CREATE TABLE IF NOT EXISTS core_tool_call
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
    root_session_id      Nullable(FixedString(16)),
    turn_id              Nullable(FixedString(16)),
    parent_event_id      Nullable(FixedString(16)),
    start_time           DateTime64(9, 'UTC'),
    end_time             Nullable(DateTime64(9, 'UTC')),
    status               LowCardinality(String),
    trace_id             Nullable(String),
    span_id              Nullable(String),

    native_id            String,
    name                 LowCardinality(String),
    kind                 LowCardinality(String),
    -- What the tool does. Null marks a tool its harness doesn't declare, for pipeline health to
    -- count.
    category             LowCardinality(Nullable(String)),
    server               LowCardinality(Nullable(String)),
    -- The namespace of a tool call that isn't an MCP server's.
    codex_namespace      Nullable(String),
    -- The names the call's input gives: the skill a skill call activates and the subagent type a
    -- subagent call asks for.
    skill_name           LowCardinality(Nullable(String)),
    requested_agent_type LowCardinality(Nullable(String)),
    -- The byte length and digest of the arguments core_content_tool_io holds, so a feature measures
    -- them and the loop monitor compares two calls' without reading content. Null when the call
    -- writes no arguments row.
    arguments_size_bytes Nullable(UInt64),
    arguments_digest     Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- A tool call's end, from the later record that carries its result, under the tool call's event_id.
CREATE TABLE IF NOT EXISTS core_tool_call_end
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
    end_time           DateTime64(9, 'UTC'),
    status             LowCardinality(String),
    result_size_bytes  Nullable(UInt64),
    spawned_session_id Nullable(FixedString(16)),
    -- The type of the subagent a Claude Code call spawned, from its result's agentType.
    spawned_agent_type LowCardinality(Nullable(String)),
    exit_code          Nullable(Int32),
    -- The failure's group, a hash of its own error facts, set only on a failure.
    error_fingerprint  Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- What a tool call's OTel record adds, under the tool call's event_id: its duration, whether the
-- tool reports it ran (Codex codex.tool_result), and the class of a failed Claude Code tool call's
-- error (its tool_result's error_type). A facet, because the rollout writes the call's end row
-- under the same event_id.
CREATE TABLE IF NOT EXISTS core_tool_call_otel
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
    turn_id                Nullable(FixedString(16)),
    duration_ms            Nullable(UInt64),
    codex_has_run          Nullable(Bool),
    claude_code_error_type LowCardinality(Nullable(String)),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- A tool call's permission decision and who made it, whoever decided. A facet, because the
-- transcript or rollout writes the call's own row.
CREATE TABLE IF NOT EXISTS core_tool_call_decision
(
    tenant_id           UUID,
    event_id            FixedString(16),
    ts                  DateTime64(9, 'UTC'),
    host                LowCardinality(String),
    stream              LowCardinality(String),
    harness_version     LowCardinality(String),
    normalizer_version  UInt32,
    raw_ref             Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes          Map(LowCardinality(String), String),

    session_id          FixedString(16),
    turn_id             Nullable(FixedString(16)),
    -- The tool call decided, which readers group by to take a call's latest decision: a Codex call
    -- can be decided more than once, as a Config approval and then a person's answer on its
    -- unsandboxed retry, so its decisions are keyed on the call and the decision's time.
    tool_call_id        FixedString(16),
    permission_decision LowCardinality(String),
    decision_source     LowCardinality(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1,
    INDEX tool_call_id_idx tool_call_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- Which programs a shell call ran, under the tool call's event_id: every simple command in source
-- order, as a (program, subcommand) tuple, which readers take as `stages.program` or by `ARRAY JOIN
-- stages`.
CREATE TABLE IF NOT EXISTS core_tool_call_shell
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
    parse_status       LowCardinality(String),
    stages             Array(Tuple(program LowCardinality(Nullable(String)), subcommand Nullable(String))),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- The code-mode cell each Codex tool call started, ran in or waited on, under the tool call's
-- event_id, which links a command (`exec-…`) to its model-level `exec` call (`call_…`). Codex
-- numbers cells from 1 in every process, so a cell is named by its session, turn and cell id, the
-- sort key's order.
CREATE TABLE IF NOT EXISTS core_codex_tool_call_cell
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
    turn_id            FixedString(16),
    cell_id            String,
    role               LowCardinality(String),
    -- How an `exec` or `wait` call ended, as its code-mode handler span's last `outcome` states it.
    -- Null for an inner command, whose end holds it.
    status             LowCardinality(Nullable(String)),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, turn_id, cell_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- A Codex tool call's outcome and attribution, from its completed turn item or a Legacy thread's
-- end line, under the tool call's event_id. A facet, because another record owns the call's
-- core_tool_call_end: a model-level call's output, whose status is unknown, so readers take this
-- row's status first, or an inner command's own item, whose status here is null.
CREATE TABLE IF NOT EXISTS core_codex_tool_call_item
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
    end_time           DateTime64(9, 'UTC'),
    status             LowCardinality(Nullable(String)),
    exit_code          Nullable(Int32),
    duration_ms        Nullable(UInt64),
    error_fingerprint  Nullable(UInt64),
    connector_id       LowCardinality(Nullable(String)),
    plugin_id          LowCardinality(Nullable(String)),
    app_name           LowCardinality(Nullable(String)),
    action_name        LowCardinality(Nullable(String)),
    link_id            LowCardinality(Nullable(String)),
    read_only_hint     Nullable(Bool),
    spawned_session_id Nullable(FixedString(16)),
    -- The byte length of the output an inner call's item records, which went to its code-mode cell,
    -- not the model. Null for a model-level call, whose end holds its size.
    result_size_bytes  Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per wait of a turn, such as for a permission.
CREATE TABLE IF NOT EXISTS core_wait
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
    root_session_id    Nullable(FixedString(16)),
    turn_id            Nullable(FixedString(16)),
    parent_event_id    Nullable(FixedString(16)),
    start_time         DateTime64(9, 'UTC'),
    end_time           Nullable(DateTime64(9, 'UTC')),
    status             LowCardinality(String),
    trace_id           Nullable(String),
    span_id            Nullable(String),

    kind               LowCardinality(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- A wait's end, under the wait's event_id when the end's record names it, else under its own and
-- joined to the wait by an `end_of` link.
CREATE TABLE IF NOT EXISTS core_wait_end
(
    tenant_id           UUID,
    event_id            FixedString(16),
    ts                  DateTime64(9, 'UTC'),
    host                LowCardinality(String),
    stream              LowCardinality(String),
    harness_version     LowCardinality(String),
    normalizer_version  UInt32,
    raw_ref             Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes          Map(LowCardinality(String), String),

    session_id          FixedString(16),
    turn_id             Nullable(FixedString(16)),
    end_time            DateTime64(9, 'UTC'),
    status              LowCardinality(String),
    permission_decision LowCardinality(Nullable(String)),
    decision_source     LowCardinality(Nullable(String)),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per run of a person's hook command, or of scry's own capture hook when it failed or was
-- stopped.
CREATE TABLE IF NOT EXISTS core_hook_run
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
    root_session_id    Nullable(FixedString(16)),
    turn_id            Nullable(FixedString(16)),
    parent_event_id    Nullable(FixedString(16)),
    start_time         DateTime64(9, 'UTC'),
    end_time           Nullable(DateTime64(9, 'UTC')),
    status             LowCardinality(String),
    trace_id           Nullable(String),
    span_id            Nullable(String),

    event              LowCardinality(String),
    command            Nullable(String),
    exit_code          Nullable(Int32),
    duration_ms        Nullable(UInt64),
    -- The failure's group, a hash of its own error facts, set only on a failure.
    error_fingerprint  Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One firing of a Claude Code hook event, every hook command it ran together, from OTel
-- hook_execution_complete.
CREATE TABLE IF NOT EXISTS core_claude_code_hook_event_run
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
    turn_id                    Nullable(FixedString(16)),
    event                      LowCardinality(String),
    match_query                LowCardinality(Nullable(String)),
    end_time                   DateTime64(9, 'UTC'),
    duration_ms                Nullable(UInt64),
    hook_count                 Nullable(UInt64),
    success_count              Nullable(UInt64),
    blocking_count             Nullable(UInt64),
    non_blocking_error_count   Nullable(UInt64),
    cancelled_count            Nullable(UInt64),
    stdout_chars               Nullable(UInt64),
    additional_context_chars   Nullable(UInt64),
    system_message_chars       Nullable(UInt64),
    initial_user_message_chars Nullable(UInt64),
    persisted_output_count     Nullable(UInt64),
    is_managed_only            Nullable(Bool),
    is_safe_mode               Nullable(Bool),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- When Claude Code fired a tool hook event (PreToolUse, PostToolUse, PostToolUseFailure) for a tool
-- call, as the agent received scry's capture hook's payload, keyed on the capture hook's
-- scry.hook_id. The wait linker orders a turn's permission waits against these times.
CREATE TABLE IF NOT EXISTS core_claude_code_tool_hook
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
    tool_call_id       FixedString(16),
    event              LowCardinality(String),
    fired_at           DateTime64(9, 'UTC'),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- The tool call each Codex PreToolUse hook named, keyed on the capture hook's scry.hook_id. A
-- PermissionRequest names no call, so the wait linker finds its call here by turn, tool and input.
CREATE TABLE IF NOT EXISTS core_codex_tool_hook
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
    tool_call_id       FixedString(16),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;
