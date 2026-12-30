-- Core's session, turn and message tables. Every core table follows these rules, but where its own
-- comment says otherwise:
--
--   * Its columns are the ones scry-schema declares for it, in that order. A table a normalizer
--     writes starts with the nine every such row carries. A null means the record doesn't say.
--   * A table or column only one harness fills carries that harness's id (`claude_code_`,
--     `codex_`).
--   * Its sort key leads with tenant_id, then with what its readers look rows up by, most often the
--     session. Before a normalizer's row is written, the existence check looks its event_id up
--     across all time, since many records write one row under one event_id, each with its own ts,
--     so a table a normalizer writes has a bloom filter on event_id, unless its sort key reaches it
--     right after tenant_id.
--   * It numbers its blocks, because the link loop reads it by block range, and keeps a
--     deduplication window, because a retried insert must count once. A server holds a loaded
--     table's whole window in memory, about 160 bytes an entry, and ClickHouse 26.3 writes two
--     entries for each part an insert makes. A repeat comes within about a minute of the insert it
--     repeats, once its writer's request times out, so a window has to outlast a minute of the
--     table's busiest inserts. 1,000 entries do for every table that takes at most 400 inserts a
--     minute while a whole history is replayed, and core_link, core_session_step and
--     core_pipeline_range, which take more, keep 10,000.
--   * It declares no codec, so its parts follow the server's rule by part size
--     (deploy/compose.yaml, `<compression>`).
--   * The readers' users, profile, grants and row policies are not statements here. The runner's
--     `grant_readers` sets them up after every run, from the tables that exist, so a later
--     migration's table is granted the same way.

-- One row per session, from its first record.
CREATE TABLE IF NOT EXISTS core_session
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

    native_id          String,
    harness            LowCardinality(String),
    entrypoint         LowCardinality(Nullable(String)),
    cwd                Nullable(String),
    -- The git facts the session's first record states.
    git_branch         Nullable(String),
    codex_git_commit   Nullable(String),
    git_repository_url Nullable(String),
    parent_session_id  Nullable(FixedString(16)),
    root_session_id    Nullable(FixedString(16)),
    relation           LowCardinality(Nullable(String)),
    spawned_by         Nullable(FixedString(16)),
    -- A subagent's type.
    agent_type         LowCardinality(Nullable(String))
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per report of a session's end, under the report's own event_id: a session the harness
-- resumes ends once per run, and its end is its latest report.
CREATE TABLE IF NOT EXISTS core_session_end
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
    end_time           DateTime64(9, 'UTC'),
    status             LowCardinality(String),
    reason             Nullable(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- What a session's records say about how it bills, under the session's event_id. Codex's plan is
-- not here: it comes with every rate-limit snapshot, so core_quota_sample holds it.
CREATE TABLE IF NOT EXISTS core_session_billing
(
    tenant_id                             UUID,
    event_id                              FixedString(16),
    ts                                    DateTime64(9, 'UTC'),
    host                                  LowCardinality(String),
    stream                                LowCardinality(String),
    harness_version                       LowCardinality(String),
    normalizer_version                    UInt32,
    raw_ref                               Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes                            Map(LowCardinality(String), String),

    provider                              LowCardinality(Nullable(String)),
    auth_mode                             LowCardinality(Nullable(String)),
    claude_code_fast_mode_state           LowCardinality(Nullable(String)),
    claude_code_fast_mode_disabled_reason LowCardinality(Nullable(String))
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- What T3 Code's state says about each session it ran, one row per change to the thread, under an
-- event_id of its own, since the normalize loop keeps one row per event_id and a later title would
-- never land under the session's. A reader takes each session's newest row by ts, then by raw block
-- and offset.
CREATE TABLE IF NOT EXISTS core_session_orchestrator
(
    tenant_id                UUID,
    event_id                 FixedString(16),
    ts                       DateTime64(9, 'UTC'),
    host                     LowCardinality(String),
    stream                   LowCardinality(String),
    harness_version          LowCardinality(String),
    normalizer_version       UInt32,
    raw_ref                  Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes               Map(LowCardinality(String), String),

    session_id               FixedString(16),
    orchestrator             LowCardinality(String),
    entrypoint               LowCardinality(String),
    thread_title             Nullable(String),
    worktree                 Nullable(String),
    git_branch               Nullable(String),
    requested_model          LowCardinality(Nullable(String)),
    relation                 LowCardinality(Nullable(String)),
    delegated_by             Nullable(FixedString(16)),
    archived_at              Nullable(DateTime64(9, 'UTC')),
    deleted_at               Nullable(DateTime64(9, 'UTC')),
    t3code_provider_instance LowCardinality(Nullable(String)),
    t3code_runtime_mode      LowCardinality(Nullable(String)),
    t3code_interaction_mode  LowCardinality(Nullable(String)),
    t3code_created_by        LowCardinality(Nullable(String)),
    t3code_creation_source   LowCardinality(Nullable(String)),
    t3code_is_side_chat      Bool,
    t3code_pinned_at         Nullable(DateTime64(9, 'UTC')),
    t3code_settled_override  LowCardinality(Nullable(String)),
    t3code_settled_at        Nullable(DateTime64(9, 'UTC')),
    t3code_snoozed_until     Nullable(DateTime64(9, 'UTC')),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- What a session's hooks state about it, under the session's event_id: the working folder of a
-- session that keeps no transcript, such as a Codex session without a rollout, whose only other
-- record is its OTel billing facet.
CREATE TABLE IF NOT EXISTS core_session_hook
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

    cwd                String
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per lifecycle event of a session, such as a new title.
CREATE TABLE IF NOT EXISTS core_session_event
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
    kind               LowCardinality(String),
    title              Nullable(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One point of a harness's own OTel metric that names its session: Claude Code's active time and
-- lines of code, which no other surface records. A point's event_id comes from its metric, session,
-- attributes, series start and time, so a re-sent point writes nothing new. ts is the point's time,
-- the end of the window a delta point counts, and metric_attributes the attributes that tell its
-- series apart within the session. A histogram's value is its samples' sum and count its number of
-- samples, and a gauge's or sum's count is null.
CREATE TABLE IF NOT EXISTS core_session_metric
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
    metric             LowCardinality(String),
    temporality        LowCardinality(Nullable(String)),
    is_monotonic       Bool,
    series_start       Nullable(DateTime64(9, 'UTC')),
    count              Nullable(UInt64),
    value              Float64,
    metric_attributes  Map(LowCardinality(String), String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
-- A metric sums a session's points, and a purge or replay finds them by session.
ORDER BY (tenant_id, session_id, metric, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per record that a session published an artifact, or that its orchestrator linked one to
-- it. A harness keys the event_id on (session, URL, time), and T3 Code on (session, URL, the state
-- of its thread), since every state of a link carries the link's time.
CREATE TABLE IF NOT EXISTS core_artifact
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
    url                String,
    repository         Nullable(String),
    number             Nullable(UInt64),
    title              Nullable(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per agent loop, from the record that started it, a person's prompt or the harness's own,
-- to its final response.
CREATE TABLE IF NOT EXISTS core_turn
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

    native_id                  String,
    started_by                 LowCardinality(Nullable(String)),
    codex_model_context_window Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per report of a turn's end. A harness can report it more than once, as Claude Code's
-- transcript and hooks each do, so a turn's end is its latest report.
CREATE TABLE IF NOT EXISTS core_turn_end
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
    end_time                    DateTime64(9, 'UTC'),
    status                      LowCardinality(String),
    claude_code_fast_mode_state LowCardinality(Nullable(String)),
    codex_ttft_ms               Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

CREATE TABLE IF NOT EXISTS core_message
(
    tenant_id                UUID,
    event_id                 FixedString(16),
    ts                       DateTime64(9, 'UTC'),
    host                     LowCardinality(String),
    stream                   LowCardinality(String),
    harness_version          LowCardinality(String),
    normalizer_version       UInt32,
    raw_ref                  Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes               Map(LowCardinality(String), String),

    session_id               FixedString(16),
    turn_id                  Nullable(FixedString(16)),
    native_id                String,
    parent_event_id          Nullable(FixedString(16)),
    role                     LowCardinality(String),
    -- Whether the harness wrote the message into the conversation. Null means it records no marker.
    is_injected              Nullable(Bool),
    claude_code_is_sidechain Nullable(Bool),
    claude_code_is_api_error Nullable(Bool),
    claude_code_agent_id     Nullable(String),
    source_offset            Nullable(UInt64),
    -- The model call that wrote the message. A Claude Code assistant line names its `requestId`,
    -- which keys the call row the same line writes. Every other message is null: input, an API
    -- error line, which writes no call, and every Codex message, since no Codex record names the
    -- response an item came from.
    llm_call_id              Nullable(FixedString(16)),
    -- A prompt only OTel holds, whose text the harness withheld, has no content row. It names the
    -- setting that would send the text, as the harness spells it, and the text's length in the
    -- harness's own unit: Codex counts Unicode scalar values, Claude Code UTF-16 code units. Both
    -- are null on every message with content, and on a prompt with no text, such as a Codex input
    -- of only images, skills or mentions (`prompt_length` 0), which has no content row either.
    withheld_by              LowCardinality(Nullable(String)),
    withheld_length          Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1
COMMENT 'One prompt or response per row. A user row on a stream ending in .otel was written by an OTel prompt event and copies the prompt a transcript or rollout records, when the session has one: the messages shown for a session are its rows on other streams, plus its .otel rows only when it has no user row on another stream, as messages_sql in scry-query selects them.';

-- The names a host's agent reported for its machine, from the host.name on the agent's own metric
-- points (stream scry.agent). A row's event_id derives from the host, the name and the point's
-- time, so the existence check keeps a point sent twice once and each report writes a row. Merges
-- keep each host's newest row of each name in a month's partition, so the table grows with reports
-- only between merges, and a host's newest row by ts names it before and after them. A host belongs
-- to no session, so session_id is always null.
CREATE TABLE IF NOT EXISTS core_host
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

    session_id         Nullable(FixedString(16)),
    name               String,

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = ReplacingMergeTree(ts)
PARTITION BY toYYYYMM(ts)
-- A read takes each host's newest name.
ORDER BY (tenant_id, host, name)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;
