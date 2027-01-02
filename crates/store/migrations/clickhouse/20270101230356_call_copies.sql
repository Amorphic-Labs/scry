-- A copy is evidence in the session that kept it. Its call_id can occur in many
-- sessions, while its event_id identifies one version and one part in one file.
CREATE OR REPLACE TABLE core_call_copy
(
    tenant_id               UUID,
    event_id                FixedString(16),
    ts                      DateTime64(9, 'UTC'),
    host                    LowCardinality(String),
    stream                  LowCardinality(String),
    harness_version         LowCardinality(String),
    normalizer_version      UInt32,
    raw_ref                 Tuple(table LowCardinality(String), block UInt64, offset UInt64),
    attributes              Map(LowCardinality(String), String),

    session_id              FixedString(16),
    source_id               FixedString(16),
    kind                    LowCardinality(String),
    call_id                 Nullable(FixedString(16)),
    message_key             UInt32,
    line_key                UInt32,
    source_offset           Nullable(UInt64),
    part                    UInt32,
    model                   LowCardinality(Nullable(String)),
    input_uncached          Nullable(UInt64),
    cache_read              Nullable(UInt64),
    cache_write_5m          Nullable(UInt64),
    cache_write_1h          Nullable(UInt64),
    output                  Nullable(UInt64),
    cache_write_unspecified Nullable(UInt64),
    output_reasoning        UInt64,
    source                  LowCardinality(String) DEFAULT 'recorded',
    origin                  LowCardinality(String) DEFAULT 'own',
    is_finished             Bool,
    copied_from             Nullable(FixedString(16)),
    speed                   LowCardinality(Nullable(String)),
    service_tier            LowCardinality(Nullable(String)),
    region                  LowCardinality(Nullable(String)),

    INDEX event_id_idx event_id TYPE bloom_filter GRANULARITY 1
)
ENGINE = ReplacingMergeTree
PARTITION BY toYYYYMM(ts)
ORDER BY (tenant_id, session_id, event_id)
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1

-- Build and publish the complete seed in one statement. A retry after an
-- interrupted migration must not append another copy of a partial seed.
-- Version zero and the original stream let each session replay replace its
-- seed. The zero message tag matches a fork replayed before its original.
-- Usage can outlive the transcript. Keep names such as provider/model but
-- discard file paths and prose in fields a sender can fill with any string.
AS WITH name -> if(match(name, '^[a-zA-Z0-9_][][a-zA-Z0-9_@:./+-]*$')
                   AND NOT position(name, ':/') AND NOT position(name, '/../'), name, NULL) AS billing_id
SELECT * REPLACE (
    ifNull(billing_id(harness_version), '') AS harness_version,
    billing_id(model) AS model,
    billing_id(service_tier) AS service_tier,
    billing_id(region) AS region
) FROM
(
    SELECT c.tenant_id, c.event_id, c.ts, c.host, c.stream, c.harness_version,
           0 AS normalizer_version, c.raw_ref, map() AS attributes,
           c.session_id, c.event_id AS source_id, 'request' AS kind, c.event_id AS call_id,
           0 AS message_key, 0 AS line_key, c.source_offset, 0 AS part,
           coalesce(c.served_model, c.requested_model) AS model,
           c.input_uncached, c.cache_read, c.cache_write_5m, c.cache_write_1h,
           coalesce(e.output, c.output) AS output,
           toUInt64OrNull(c.attributes['grok-build.cache_creation_tokens']) AS cache_write_unspecified,
           coalesce(e.output_reasoning, c.output_reasoning, 0) AS output_reasoning,
           coalesce(nullIf(c.attributes['scry.usage_source'], ''), 'recorded') AS source,
           'own' AS origin, c.stream != 'claude-code.transcript' OR e.stop_reason != '' AS is_finished,
           NULL AS copied_from, coalesce(c.speed, c.requested_speed) AS speed,
           c.service_tier, c.claude_code_inference_geo AS region
    FROM core_llm_call AS c
    LEFT JOIN core_claude_code_llm_call_end AS e
        ON c.tenant_id = e.tenant_id AND c.session_id = e.session_id AND c.event_id = e.event_id

    UNION ALL
    SELECT tenant_id, event_id, ts, host, stream, harness_version, 0, raw_ref, map(),
           session_id, parent_event_id, 'request', parent_event_id, 0, 0, NULL, iteration + 1,
           model, input_uncached, cache_read, cache_write_5m, cache_write_1h, output, NULL, 0,
           'recorded', 'own', true, NULL, NULL, NULL, NULL
    FROM core_claude_code_llm_call_iteration

    -- Give telemetry a separate id even when it shares a file call's id.
    UNION ALL
    WITH toFixedString(substring(SHA256(concat('call_copy.otel', session_id, event_id)), 1, 16), 16) AS facet
    SELECT tenant_id, facet, ts, host, stream, harness_version, 0, raw_ref, map(),
           session_id, facet, 'request', event_id, 0, 0, NULL, 0,
           requested_model, check_input_uncached, check_cache_read, check_cache_write_5m,
           check_cache_write_1h, check_output, NULL, ifNull(output_reasoning, 0), 'recorded',
           multiIf(stream = 'codex.otel', 'model_telemetry',
                   mapContains(attributes, 'claude-code.unkeyed_call'), 'session_telemetry',
                   'telemetry'), true, NULL, requested_speed, service_tier, NULL
    FROM core_llm_call_otel
    WHERE stream IN ('claude-code.otel', 'codex.otel')

    UNION ALL
    SELECT tenant_id, event_id, ts, host, stream, harness_version, 0, raw_ref, map(),
           session_id, event_id, 'tool', event_id, 0, 0, NULL, 0,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0,
           'recorded', 'own', false, NULL, NULL, NULL, NULL
    FROM core_tool_call

    UNION ALL
    SELECT tenant_id, event_id, ts, host, stream, harness_version, 0, raw_ref, map(),
           session_id, event_id, 'own', NULL, 0, 0, NULL, 0,
           NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0,
           'recorded', 'own', false, NULL, NULL, NULL, NULL
    FROM core_turn
)
-- Sorting by the shared (tenant, session) prefix in memory can hold a whole
-- session. Let both sides spill the full sort even for one very large session.
SETTINGS join_algorithm = 'full_sorting_merge', join_use_nulls = 0, optimize_read_in_order = 0,
         max_bytes_before_external_sort = 16777216, max_rows_in_set_to_optimize_join = 0,
         max_threads = 1, max_insert_threads = 1, max_block_size = 8192,
         min_insert_block_size_rows = 0, min_insert_block_size_bytes = 4194304;
