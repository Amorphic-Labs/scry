-- Core's stored facts: what the link queue's core.* consumers compute from the tables before, so no
-- read computes them again. Each settle of a session, or of a day, writes its rows as one batch,
-- keyed by the consumer's version and the batch's generation, with a header row in core_link.
--
-- A read keeps only its unit's newest batch, by the header, so a row an older batch stored never
-- counts. The generation is in the sort key, so a merge collapses only one batch's repeated rows
-- and never drops a batch while its header is the newest, and the consumer deletes a unit's older
-- batches once the newer header has landed. core_session_fact, with one row per session, needs
-- neither.

-- One row per line of a model call: its own usage, or each Claude Code usage.iterations entry, with
-- what the call is attributed to, its billing kind and its latency. Prices and people stay at read
-- time: the records views map identities to a person and look prices up. Its columns are
-- scry-query's call_lines_insert_sql, which writes them, for the core.call_lines consumer.
CREATE TABLE IF NOT EXISTS core_llm_call_line
(
    tenant_id               UUID,
    session_id              FixedString(16),
    llm_call_id             FixedString(16),
    line                    UInt32,
    linker_version          UInt32,
    generation              UInt64,
    ts                      DateTime64(9, 'UTC'),
    turn_id                 Nullable(FixedString(16)),
    host                    LowCardinality(String),
    stream                  LowCardinality(String),
    harness                 String,
    call_model              String,
    requested_model         LowCardinality(String),
    speed                   String,
    service_tier            String,
    region                  String,
    account                 String,
    -- `login` when the account is a harness login's account, `install` when it is a harness
    -- install's id because the call ran on no login, empty when the account is unknown.
    account_kind            LowCardinality(String),
    user_email              String,
    scry_person             String,
    started_by              LowCardinality(String),
    turn_start              DateTime64(9, 'UTC'),
    billing_kind            String,
    line_count              UInt64,
    iteration               Nullable(UInt32),
    line_model              String,
    input_uncached          Nullable(UInt64),
    cache_read              Nullable(UInt64),
    cache_write_5m          Nullable(UInt64),
    cache_write_1h          Nullable(UInt64),
    -- Writes of unknown lifetime count in the prompt, and no price is guessed for them.
    cache_write_unspecified Nullable(UInt64),
    output                  Nullable(UInt64),
    call_input_uncached     Nullable(UInt64),
    call_cache_read         Nullable(UInt64),
    call_cache_write_5m     Nullable(UInt64),
    call_cache_write_1h     Nullable(UInt64),
    call_output             Nullable(UInt64),
    call_prompt_tokens      UInt64,
    -- The call's latency facts, the same on each of its lines.
    duration_ms             Nullable(UInt64),
    ttft_ms                 Nullable(UInt64),
    attempts                Nullable(UInt64)
)
ENGINE = ReplacingMergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, llm_call_id, line, linker_version, generation)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per session with what the session page's header, its tree and the session list show of
-- it, priced when stored. Each settle writes the row as the newest version, by generation, and a
-- session with no session row left is written deleted. A read with FINAL keeps each session's
-- newest version and skips a deleted one. Its columns are scry-feature-sessions'
-- session_facts_insert_sql, which writes them, for the core.session_facts consumer.
CREATE TABLE IF NOT EXISTS core_session_fact
(
    tenant_id                 UUID,
    session_id                FixedString(16),
    linker_version            UInt32,
    generation                UInt64,
    settled_at                DateTime64(9, 'UTC'),
    is_deleted                UInt8,
    root_session_id           FixedString(16),
    parent_session_id         Nullable(FixedString(16)),
    harness                   String,
    harness_version           Nullable(String),
    entrypoint                Nullable(String),
    cwd                       Nullable(String),
    git_branch                Nullable(String),
    codex_git_commit          Nullable(String),
    git_repository_url        Nullable(String),
    relation                  Nullable(String),
    spawned_by                Nullable(FixedString(16)),
    is_background             Bool,
    start                     DateTime64(9, 'UTC'),
    end                       Nullable(DateTime64(9, 'UTC')),
    end_status                Nullable(String),
    end_reason                Nullable(String),
    title                     Nullable(String),
    orchestrator              Nullable(String),
    orchestrator_thread_title Nullable(String),
    orchestrator_worktree     Nullable(String),
    orchestrator_branch       Nullable(String),
    turn_count                UInt64,
    harness_turn_count        UInt64,
    tool_call_count           UInt64,
    failed_tool_call_count    UInt64,
    denied_tool_call_count    UInt64,
    error_count               UInt64,
    retryable_error_count     UInt64,
    wait_count                UInt64,
    wait_ms                   UInt64,
    compaction_count          UInt64,
    hook_run_count            UInt64,
    cost_reported_nano_usd    Nullable(UInt64),
    account_emails            Array(String),
    last_activity_at          Nullable(DateTime64(9, 'UTC')),
    artifacts                 Array(Tuple(kind String, url String, repository Nullable(String), number Nullable(UInt64), title Nullable(String), first_seen_at DateTime64(9, 'UTC'), last_seen_at DateTime64(9, 'UTC'), role String)) COMMENT 'The artifacts the session published or named, one per URL, each with its role: opened when the session made it, referenced when it only named it.',
    llm_call_count            UInt64,
    models                    Array(String),
    accounts                  Array(String),
    -- The harness installs that ran the session's calls on no login, apart from its accounts.
    installs                  Array(String),
    identities                Array(Tuple(scry_person String, account String, user_email String, host String)),
    context_peak_tokens       Nullable(UInt64),
    input_uncached            UInt64 COMMENT 'Uncached input tokens of the session''s call lines.',
    cache_read                UInt64 COMMENT 'Cache-read tokens of the session''s call lines.',
    cache_write_5m            UInt64 COMMENT 'Five-minute cache-write tokens of the session''s call lines.',
    cache_write_1h            UInt64 COMMENT 'One-hour cache-write tokens of the session''s call lines.',
    cache_write_unspecified   UInt64,
    output                    UInt64 COMMENT 'Output tokens of the session''s call lines.',
    included_nano_usd         UInt64 COMMENT 'Estimated cost of the session''s included calls, in nano-dollars, at the prices in force when it was stored.',
    overflow_nano_usd         UInt64 COMMENT 'Estimated cost of the session''s overflow calls, in nano-dollars, at the prices in force when it was stored.',
    metered_nano_usd          UInt64 COMMENT 'Estimated cost of the session''s metered calls, in nano-dollars, at the prices in force when it was stored.',
    unknown_nano_usd          UInt64 COMMENT 'Estimated cost of the session''s calls of unknown billing kind, in nano-dollars, at the prices in force when it was stored.',
    unpriced_line_count       UInt64 COMMENT 'The session''s call lines with a bucket that holds tokens and has no price in force, which no cost counts.',
    context_window_tokens     Nullable(UInt64) COMMENT 'The context window of the model of the call with the largest input, in tokens. Null when unknown.',
    price_digest              UInt64 COMMENT 'A hash of the prices, models, aliases and model rules the row was priced with: a row whose digest differs from the catalog''s now is stored again.'
)
ENGINE = ReplacingMergeTree(generation, is_deleted)
ORDER BY (tenant_id, session_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per step of a session, as the timeline shows it, with its core row's ts, stream and host.
-- The Tools page reads its tool calls from here. Its columns are scry-feature-sessions'
-- session_steps_insert_sql, which writes them, for the core.session_steps consumer. A week of ts
-- per partition bounds a read over a time range to the weeks it touches. Within a week the rows
-- sort by session, so no index on ts can skip more.
CREATE TABLE IF NOT EXISTS core_session_step
(
    tenant_id                 UUID,
    session_id                FixedString(16),
    linker_version            UInt32,
    generation                UInt64,
    event_id                  FixedString(16),
    ts                        DateTime64(9, 'UTC'),
    stream                    LowCardinality(String),
    host                      LowCardinality(String),
    kind                      LowCardinality(String),
    turn_id                   Nullable(FixedString(16)),
    parent_id                 Nullable(FixedString(16)),
    start                     DateTime64(9, 'UTC'),
    end                       Nullable(DateTime64(9, 'UTC')),
    status                    LowCardinality(String),
    started_by                LowCardinality(Nullable(String)),
    codex_ttft_ms             Nullable(UInt64),
    -- The turn's ledger, which includes all calls in the turn. It doesn't feed call pricing.
    reported_input_tokens     Nullable(UInt64),
    reported_output_tokens    Nullable(UInt64),
    requested_model           LowCardinality(Nullable(String)),
    served_model              LowCardinality(Nullable(String)),
    cost_reported_nano_usd    Nullable(UInt64),
    ttft_ms                   Nullable(UInt64),
    stop_reason               LowCardinality(Nullable(String)),
    failed_attempt_count      Nullable(UInt64),
    name                      LowCardinality(Nullable(String)),
    tool_kind                 LowCardinality(Nullable(String)),
    category                  LowCardinality(Nullable(String)),
    server                    LowCardinality(Nullable(String)),
    permission_decision       LowCardinality(Nullable(String)),
    decision_source           LowCardinality(Nullable(String)),
    exit_code                 Nullable(Int64),
    result_size_bytes         Nullable(UInt64),
    spawned_session_id        Nullable(FixedString(16)),
    codex_has_run             Nullable(Bool),
    -- Every stage of a shell call, a stage that names no program too, since the Tools page counts
    -- each one as a run. The timeline shows only the stages that name a program.
    shell_stages              Array(Tuple(program Nullable(String), subcommand Nullable(String))),
    wait_kind                 LowCardinality(Nullable(String)),
    event                     LowCardinality(Nullable(String)),
    command                   Nullable(String),
    trigger                   LowCardinality(Nullable(String)),
    tokens_before             Nullable(UInt64),
    tokens_after              Nullable(UInt64),
    is_tokens_after_estimated Nullable(Bool),
    skill_name                LowCardinality(Nullable(String)),
    subagent_type             LowCardinality(Nullable(String)),
    error_type                LowCardinality(Nullable(String)),
    bash_command_class        LowCardinality(Nullable(String)),
    permission_check_ms       Nullable(UInt64),
    shell_parse_status        LowCardinality(Nullable(String)),
    context_tokens            Nullable(Float64) COMMENT 'On a tool call, the tokens its result added to the prompt of the model call that read it first: its share, by result size, of that call''s prompt growth, unrounded. Null with no size, no reader, a negative growth or a change of model.',
    first_reader_id           Nullable(FixedString(16)) COMMENT 'On a tool call, the event_id of the first model call of its session''s chain that started at or after its result ended. Null when none did.',
    prompt_growth_tokens      Nullable(Int64) COMMENT 'On a model call in its session''s chain, the tokens its prompt (input, cache-read and cache-write tokens) grew by since the chain''s call before it, less that call''s output tokens. Null outside the chain, on the chain''s first call, and across a change of model.',
    has_shrunk                Nullable(Bool) COMMENT 'On a model call in its session''s chain, whether its prompt is smaller than the chain''s call before it, whatever their models. Null outside the chain: a compaction''s own request, or a call only OTel saw.',
    is_compaction_request     Nullable(Bool) COMMENT 'On a model call, whether it is a compaction''s own request, which its compaction row or a summary_of link names.',
    context_costs             Array(Tuple(billing_kind String, nano_usd Nullable(Float64))) COMMENT 'On a tool call with context tokens, per billing kind of the model calls that read its result, what its tokens cost them in nano-dollars, unrounded, or null when one of those calls has no price in force.',
    price_digest              UInt64 COMMENT 'A hash of the prices, models, aliases and model rules the batch was priced with: a session whose context costs carry another digest than the catalog''s now is stored again.',

    -- The cost tab finds the sessions that launched a session by the steps that name it as spawned,
    -- while the sort key leads with the launching session.
    INDEX spawned_session_id_idx spawned_session_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toMonday(ts)
ORDER BY (tenant_id, session_id, generation, event_id)
SETTINGS non_replicated_deduplication_window = 10000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per tenant, UTC day, kind (`model` or `tool`), harness (empty for a model) and name whose
-- 7 prior UTC days hold at least 20 timed calls, so the timeline's slow tags and latency.slow_calls
-- read a day's thresholds by key. scry-query's slow_thresholds_insert_sql writes them, for the
-- core.slow_thresholds consumer. The header's unit is the day's ISO 8601 text padded with zero
-- bytes to 16. A day whose newest batch has no row has no threshold.
CREATE TABLE IF NOT EXISTS core_slow_threshold
(
    tenant_id      UUID,
    day            Date,
    linker_version UInt32,
    generation     UInt64,
    kind           LowCardinality(String),
    harness        LowCardinality(String),
    name           LowCardinality(String),
    p95_ms         Float64,
    samples        UInt64
)
ENGINE = MergeTree
ORDER BY (tenant_id, day, generation, kind, harness, name)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;
