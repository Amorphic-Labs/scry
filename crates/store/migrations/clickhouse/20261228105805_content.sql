-- Core's content tables: prompts, responses, tool input and output, which only the feature reader
-- reads, so `query_sql` never does. Each row but an extra field's is under the event_id of the row
-- it is the content of.
--
-- A point read of one call's or message's content decompresses a whole granule, so granules are
-- 1,024 rows and 1 MiB rather than ClickHouse's 10 MiB. ClickHouse can't change a table's granules
-- in place.
--
-- secrets holds each row's masked secrets: normalizing replaces every copy of a value the record's
-- own scry.secret.* tags name with a [secret:<rule>:<index>] placeholder, and keeps the values here
-- by index for the reveal to read. No reader is granted the column.

CREATE TABLE IF NOT EXISTS core_content_messages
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
    blocks             String,
    text               String,
    secrets            Array(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1,
    -- Session search finds a word whatever its case, in any script: the index covers
    -- `lowerUTF8(text)`, and a search compares that same expression with its lowercased words, so
    -- the index serves the search and a part read without it matches the same rows.
    INDEX text_index lowerUTF8(text) TYPE text(tokenizer = 'splitByNonAlpha')
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         index_granularity = 1024,
         index_granularity_bytes = 1048576,
         -- ClickHouse 26.3 syncs each part a merge writes (deploy/compose.yaml) but for its text
         -- index's files (ClickHouse issue 111269, fixed in 26.8), and only this table has one. A
         -- power loss before Linux writes them out would lose the merged part, so the parts it
         -- replaces stay 8 minutes, as the raw tables' do.
         old_parts_lifetime = 480;

-- A tool call's arguments.
CREATE TABLE IF NOT EXISTS core_content_tool_io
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
    arguments          String,
    secrets            Array(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         index_granularity = 1024,
         index_granularity_bytes = 1048576;

-- A tool call's result.
CREATE TABLE IF NOT EXISTS core_content_tool_results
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
    result             String,
    secrets            Array(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         index_granularity = 1024,
         index_granularity_bytes = 1048576;

-- The params and cacheControl of a Claude Code request attempt.
CREATE TABLE IF NOT EXISTS core_content_claude_code_requests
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
    params             String,
    cache_control      String,
    secrets            Array(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         index_granularity = 1024,
         index_granularity_bytes = 1048576;

-- The blob and shape lines a Claude Code request attempt is rebuilt from, whose kind and hash are
-- in core_claude_code_request_part. A part Claude Code writes again after a compaction keeps the
-- same event_id.
CREATE TABLE IF NOT EXISTS core_content_claude_code_request_parts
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
    body               String,
    secrets            Array(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         index_granularity = 1024,
         index_granularity_bytes = 1048576;

-- A failure's message template.
CREATE TABLE IF NOT EXISTS core_content_errors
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
    message_template   String,
    secrets            Array(String),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         index_granularity = 1024,
         index_granularity_bytes = 1048576;

-- The fields of a record that its kind's inventory doesn't read, kept by the normalizer that counts
-- the record: a read kind's undeclared and gap fields, and every field of an unmapped or undeclared
-- kind. One row per (record, path), under an event_id from the record's session, its content and
-- the path, so an agent's re-send writes nothing new.
CREATE TABLE IF NOT EXISTS core_content_extra_fields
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

    -- Null for a record that names no session, as a quota sample's. The existence check looks for
    -- such rows among the null sessions (session_id IS NULL).
    session_id         Nullable(FixedString(16)),
    record_kind        LowCardinality(String),
    path               LowCardinality(String),
    -- The field's JSON text cut to 64 KiB, and its whole length in bytes.
    value              String,
    value_length       UInt64,
    secrets            Array(String),

    -- Prunes the check of rows of no session within the null sessions' granules.
    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS allow_nullable_key = 1,
         non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         index_granularity = 1024,
         index_granularity_bytes = 1048576;
