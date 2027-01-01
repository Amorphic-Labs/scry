-- The records no total counts: a line cut short or that isn't its harness's, a reply whose token
-- counts can't be its model's, a kind of line scry doesn't know, and a record too large to send. One
-- row per record and reason, under an event_id from the record's session, content and place, so an
-- agent's re-send writes nothing new. A file line names its file, its number and its byte offset.
CREATE TABLE IF NOT EXISTS core_uncounted_record
(
    tenant_id          UUID,
    event_id           FixedString(16),
    -- The record's own time, or when the agent read one that states none.
    ts                 DateTime64(9, 'UTC'),
    host               LowCardinality(String),
    stream             LowCardinality(String),
    harness_version    LowCardinality(String),
    normalizer_version UInt32,
    raw_ref            Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes         Map(LowCardinality(String), String),

    -- Null for a record that names no session. The existence check looks for such rows among the
    -- null sessions (session_id IS NULL).
    session_id         Nullable(FixedString(16)),
    -- Null when the record's kind can't be read either.
    record_kind        LowCardinality(Nullable(String)),
    -- The call whose reply the record is, which other records can hold too. Null when it names none.
    llm_call_id        Nullable(FixedString(16)),
    reason             LowCardinality(String),
    file               Nullable(String),
    -- Null for a line an older agent sent, which counted none.
    line               Nullable(UInt64),
    source_offset      Nullable(UInt64),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = MergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS allow_nullable_key = 1,
         non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1;
