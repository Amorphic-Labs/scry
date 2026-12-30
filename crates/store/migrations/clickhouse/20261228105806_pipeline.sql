-- Core's tables about the pipeline itself: links, block and range counts, scry's own metrics and
-- monitor runs.

-- What the linkers and the core.* consumers derive from a settled unit, a session, a turn or a day.
-- Queries read the newest batch per (linker, unit): the highest (linker_version, generation), ties
-- broken by the higher _block_number. Linker versions only increase. The settle pass reads its
-- queue entry's generation before the unit's rows, so a higher generation read every row a lower
-- one did, whichever batch was written last. A batch is one synchronous insert (async_insert = 0),
-- so its rows share one block. A batch always has its header row (kind `batch`), and
-- `parent_event_id` is set only on an edge.
CREATE TABLE IF NOT EXISTS core_link
(
    tenant_id       UUID,
    linker          LowCardinality(String),
    linker_version  UInt32,
    unit            FixedString(16),
    generation      UInt64,
    unit_version    UInt64,
    unit_digest     FixedString(16),
    kind            LowCardinality(String),
    child_event_id  FixedString(16),
    parent_event_id Nullable(FixedString(16)),
    -- A hash a linker stores for a row, null on every row but a hash row. The Claude Code run-hash
    -- linker stores the hash of each transcript user and assistant line's run up to and with it, as
    -- Claude Code's request replay records name it, and never the text.
    hash            Nullable(FixedString(32)),

    -- The sort key serves the linking stage, by linker then unit. A read of a unit's links, or of
    -- the links naming a parent, with no linker skips to the granules holding the unit or parent. A
    -- projection would serve them too, but a lightweight delete, which a purge and a replay run,
    -- fails on a table with one.
    INDEX unit_idx unit TYPE bloom_filter GRANULARITY 1,
    INDEX parent_event_id_idx parent_event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
ORDER BY (tenant_id, linker, unit, linker_version, generation, kind, child_event_id)
SETTINGS non_replicated_deduplication_window = 10000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- The raw blocks each session's records sit in, so a replay reads only its session's blocks. Each
-- harness's session index writes one row per (tenant, session, stream, block) of a pass, counting
-- the block's records whose `Harness::ids` name the session, and a null session counts the records
-- that name none. `index_version` keeps a rebuilt index's rows apart from the version before it. A
-- pass inserts under its range's token, so a retried pass writes once.
CREATE TABLE IF NOT EXISTS core_session_block
(
    tenant_id     UUID,
    harness       LowCardinality(String),
    session_id    Nullable(FixedString(16)),
    raw_table     LowCardinality(String),
    stream        LowCardinality(String),
    block         UInt64,
    record_count  UInt64,
    index_version UInt32,
    ts            DateTime64(9, 'UTC')
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, harness, session_id, raw_table, block)
SETTINGS allow_nullable_key = 1,
         non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One row per (counts token, tenant, stream, harness version, kind, session, block of records that
-- name no session, hour), counted by the kind's accounting normalizer. Its event_id comes from the
-- pass's or replay's counts token and that key. A pass inserts only the rows whose (tenant_id,
-- event_id) isn't stored yet, which the event_id index serves, and carries the token too. A replay
-- deletes its session's or blocks' rows, which session_idx serves, and inserts its own. An empty
-- harness_version or record_kind means the records stated none, or their kind couldn't be read. The
-- table has no partition key: ClickHouse scopes an insert token to its partition.
CREATE TABLE IF NOT EXISTS core_pipeline_range
(
    tenant_id                 UUID,
    event_id                  FixedString(16),
    session_id                Nullable(FixedString(16)),
    normalizer                LowCardinality(String),
    normalizer_version        UInt32,
    raw_table                 LowCardinality(String),
    block_first               UInt64,
    block_last                UInt64,
    -- The newest and first time of the records counted.
    ts                        DateTime64(9, 'UTC'),
    first_ts                  Nullable(DateTime64(9, 'UTC')),
    stream                    LowCardinality(String),
    harness_version           LowCardinality(String),
    record_kind               LowCardinality(String),
    mapped_count              UInt64,
    duplicate_count           UInt64,
    skipped_count_by_rule     Map(LowCardinality(String), UInt64),
    unmapped_count            UInt64,
    malformed_count           UInt64,
    oversized_count           UInt64,
    -- The records of the counted kind that show each setup flag, whatever their outcome.
    flagged_count_by_flag     Map(LowCardinality(String), UInt64),
    -- The records of a harness version newer than scry was tested with. A row's records share one
    -- harness version, so the count is all of them when that version is newer than every tested
    -- version of its range, or its range has none, and 0 otherwise or when they state no version.
    untested_version_count    UInt64,
    -- The extra fields past their bound of 256 distinct paths per (tenant, session, raw block,
    -- stream, harness version, kind), counted per record and path.
    extra_path_overflow_count UInt64,

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1,
    INDEX session_idx session_id TYPE bloom_filter GRANULARITY 1,
    -- The redaction metrics read the counts by ts, which no key orders.
    INDEX ts_idx ts TYPE minmax GRANULARITY 1
)
ENGINE = MergeTree
ORDER BY (tenant_id, normalizer, normalizer_version, raw_table, block_first, stream, harness_version, record_kind)
SETTINGS non_replicated_deduplication_window = 10000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- One point of a metric scry's own agent or collector reports about itself, from the gauge and sum
-- tables of streams scry.agent and scry.collector. A point belongs to no session, so session_id is
-- always null and a replay reads a point by its raw block.
CREATE TABLE IF NOT EXISTS core_scry_metric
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
    metric             LowCardinality(String),
    unit               LowCardinality(String),
    temporality        LowCardinality(Nullable(String)),
    is_monotonic       Bool,
    series_start       Nullable(DateTime64(9, 'UTC')),
    -- A histogram's number of samples, whose value is their sum. Null for a gauge or a sum.
    count              Nullable(UInt64),
    value              Float64,
    metric_attributes  Map(LowCardinality(String), String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1,
    -- A replay checks for stored rows even when a new mapping produces none. Harness streams can
    -- skip granules that hold only scry's own telemetry.
    INDEX replay_stream_idx stream TYPE set(0) GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
-- A metric reads one metric's points over a range.
ORDER BY (tenant_id, metric, ts)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;

-- Every run of a monitor: a tenant's records, which `query_sql`, monitors and the Query page read
-- through the `monitor_runs` view, so they live here and not in Postgres. One row per run, keyed by
-- (tenant, monitor, `scheduled_at`, the time the run was due, which its claim names), since a
-- built-in monitor has one id in every tenant. `status` is `ok`, `query_failed`, `rows_unfit` or
-- `write_failed`, `groups_returned` counts the groups, or a match monitor's rows by key, the query
-- returned, `crossing` is the groups that crossed with their values, as the API's JSON list of
-- `{group, severity, value}`, `alert_ids` the monitor's firing alerts after the run. `elapsed_ms`,
-- `rows_read` and `bytes_read` are what ClickHouse reported for the run's query, null when it
-- reported nothing, as for a query that failed, and `error` is ClickHouse's message on
-- `query_failed`, why the rows didn't fit on `rows_unfit`, and empty otherwise. Postgres's
-- `monitor_schedules` holds when each monitor's next run is due, which a runner claims. Runs are
-- kept 7 days.
--
-- The table numbers no blocks, since no loop reads it by block, and needs no deduplication window.
-- Each insert is a single block in an unpartitioned table,
-- so a refused insert lands nothing and its retry lands once. Its writer leaves out a run already
-- stored (`insert_monitor_run`), and one runner claims each slot in Postgres before it runs, so no
-- second insert races the first.
CREATE TABLE IF NOT EXISTS core_monitor_run
(
    tenant_id       UUID,
    run_id          UUID,
    monitor_id      UUID,
    scheduled_at    DateTime64(9, 'UTC'),
    ran_at          DateTime64(9, 'UTC'),
    range_start     DateTime64(9, 'UTC'),
    range_end       DateTime64(9, 'UTC'),
    status          LowCardinality(String),
    groups_returned UInt32,
    crossing        String,
    alert_ids       Array(UUID),
    elapsed_ms      Nullable(UInt64),
    rows_read       Nullable(UInt64),
    bytes_read      Nullable(UInt64),
    error           String
)
ENGINE = MergeTree
ORDER BY (tenant_id, monitor_id, scheduled_at)
TTL toDateTime(ran_at) + INTERVAL 7 DAY;
