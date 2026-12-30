-- Raw tables, which the contrib ClickHouse exporter v0.164.1 writes with create_schema: false.
-- Column names and types follow the exporter's DDL at that tag
-- (exporter/clickhouseexporter/internal/sqltemplates/*_table.sql), except:
--   * metric StartTimeUnix, TimeUnix and Exemplars.TimeUnix are DateTime64(9) (the exporter's are DateTime),
--   * the exporter's k8s __otel_materialized_* columns and skip indexes are left out,
--   * tenant_id and stream are ours, computed on insert from resource attributes, and lead the sort key,
--   * InsertTime is ours, from which the server reads ingest lag: the insert time less the record time.
-- Tables are unqualified: the client's database comes from scry-store's naming function.
--
-- Raw goes cold after a week: the TTL recompresses a partition older than 7 days with ZSTD(6), and
-- deletes nothing. RECOMPRESS reaches only the columns that take the part's default codec, so every
-- column does, by CODEC(Default) or by declaring none, which act alike, but for the Delta-encoded
-- ones (the records' times, Count and IsMonotonic). While hot, that codec is the server's rule by
-- part size (deploy/compose.yaml, `<compression>`).
--
-- Every table numbers its blocks, because normalizers read raw by block range and name a record by
-- its block and offset, and keeps a deduplication window, because a retried insert must count once.
-- A window has to outlast a minute of a table's busiest inserts, since a repeat comes once its
-- writer's request times out, and 1,000 entries, two for each part an insert makes, do for each raw
-- table.
--
-- The server drops the parts a merge replaces after 10 seconds (deploy/compose.yaml), once the new
-- part is synced. A replay writes core rows again from raw, but nothing writes raw rows again, so
-- raw tables keep replaced parts ClickHouse's own 8 minutes (old_parts_lifetime), in case the new
-- one is damaged.
--
-- A vertical merge writes an index granule for each merged block and never joins small ones, so a
-- day of small inserts would leave a metric table 27 times the granules it needs, and each merge
-- reads them all. With use_const_adaptive_granularity every merge writes whole ones, at the same
-- peak memory.

CREATE TABLE IF NOT EXISTS raw_otel_logs
(
    Timestamp          DateTime64(9) CODEC(Delta(8), ZSTD(1)),
    TraceId            String CODEC(Default),
    SpanId             String CODEC(Default),
    TraceFlags         UInt8,
    SeverityText       LowCardinality(String) CODEC(Default),
    SeverityNumber     UInt8,
    ServiceName        LowCardinality(String) CODEC(Default),
    Body               String CODEC(Default),
    ResourceSchemaUrl  LowCardinality(String) CODEC(Default),
    ResourceAttributes Map(LowCardinality(String), String) CODEC(Default),
    ScopeSchemaUrl     LowCardinality(String) CODEC(Default),
    ScopeName          String CODEC(Default),
    ScopeVersion       LowCardinality(String) CODEC(Default),
    ScopeAttributes    Map(LowCardinality(String), String) CODEC(Default),
    LogAttributes      Map(LowCardinality(String), String) CODEC(Default),
    EventName          String CODEC(Default),

    tenant_id UUID MATERIALIZED toUUIDOrZero(ResourceAttributes['scry.tenant_id']),
    stream    LowCardinality(String) MATERIALIZED ResourceAttributes['scry.stream'],

    InsertTime DateTime64(9) DEFAULT now64(9) COMMENT 'When the row was inserted'
)
ENGINE = MergeTree
PARTITION BY toDate(Timestamp)
ORDER BY (tenant_id, stream, Timestamp)
TTL toDate(Timestamp) + INTERVAL 7 DAY RECOMPRESS CODEC(ZSTD(6))
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         old_parts_lifetime = 480;

CREATE TABLE IF NOT EXISTS raw_otel_traces
(
    Timestamp          DateTime64(9) CODEC(Delta, ZSTD(1)),
    TraceId            String CODEC(Default),
    SpanId             String CODEC(Default),
    ParentSpanId       String CODEC(Default),
    TraceState         String CODEC(Default),
    SpanName           LowCardinality(String) CODEC(Default),
    SpanKind           LowCardinality(String) CODEC(Default),
    ServiceName        LowCardinality(String) CODEC(Default),
    ResourceAttributes Map(LowCardinality(String), String) CODEC(Default),
    ScopeName          String CODEC(Default),
    ScopeVersion       String CODEC(Default),
    SpanAttributes     Map(LowCardinality(String), String) CODEC(Default),
    Duration           UInt64 CODEC(Default),
    StatusCode         LowCardinality(String) CODEC(Default),
    StatusMessage      String CODEC(Default),
    Events Nested (
        Timestamp  DateTime64(9),
        Name       LowCardinality(String),
        Attributes Map(LowCardinality(String), String)
    ) CODEC(Default),
    Links Nested (
        TraceId    String,
        SpanId     String,
        TraceState String,
        Attributes Map(LowCardinality(String), String)
    ) CODEC(Default),

    tenant_id UUID MATERIALIZED toUUIDOrZero(ResourceAttributes['scry.tenant_id']),
    stream    LowCardinality(String) MATERIALIZED ResourceAttributes['scry.stream'],

    InsertTime DateTime64(9) DEFAULT now64(9) COMMENT 'When the row was inserted'
)
ENGINE = MergeTree
PARTITION BY toDate(Timestamp)
ORDER BY (tenant_id, stream, Timestamp)
TTL toDate(Timestamp) + INTERVAL 7 DAY RECOMPRESS CODEC(ZSTD(6))
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         old_parts_lifetime = 480;

CREATE TABLE IF NOT EXISTS raw_otel_metrics_sum
(
    ResourceAttributes    Map(LowCardinality(String), String) CODEC(Default),
    ResourceSchemaUrl     String CODEC(Default),
    ScopeName             String CODEC(Default),
    ScopeVersion          String CODEC(Default),
    ScopeAttributes       Map(LowCardinality(String), String) CODEC(Default),
    ScopeDroppedAttrCount UInt32 CODEC(Default),
    ScopeSchemaUrl        String CODEC(Default),
    ServiceName           LowCardinality(String) CODEC(Default),
    MetricName            LowCardinality(String) CODEC(Default),
    MetricDescription     String CODEC(Default),
    MetricUnit            String CODEC(Default),
    Attributes            Map(LowCardinality(String), String) CODEC(Default),
    StartTimeUnix         DateTime64(9) CODEC(Delta, ZSTD(1)),
    TimeUnix              DateTime64(9) CODEC(Delta, ZSTD(1)),
    Value                 Float64 CODEC(Default),
    Flags                 UInt32 CODEC(Default),
    Exemplars Nested (
        FilteredAttributes Map(LowCardinality(String), String),
        TimeUnix           DateTime64(9),
        Value              Float64,
        SpanId             String,
        TraceId            String
    ) CODEC(Default),
    AggregationTemporality Int32 CODEC(Default),
    IsMonotonic            Boolean CODEC(Delta, ZSTD(1)),

    tenant_id UUID MATERIALIZED toUUIDOrZero(ResourceAttributes['scry.tenant_id']),
    stream    LowCardinality(String) MATERIALIZED ResourceAttributes['scry.stream'],

    InsertTime DateTime64(9) DEFAULT now64(9) COMMENT 'When the row was inserted'
)
ENGINE = MergeTree
PARTITION BY toDate(TimeUnix)
ORDER BY (tenant_id, stream, MetricName, TimeUnix)
TTL toDate(TimeUnix) + INTERVAL 7 DAY RECOMPRESS CODEC(ZSTD(6))
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         use_const_adaptive_granularity = 1,
         old_parts_lifetime = 480;

CREATE TABLE IF NOT EXISTS raw_otel_metrics_gauge
(
    ResourceAttributes    Map(LowCardinality(String), String) CODEC(Default),
    ResourceSchemaUrl     String CODEC(Default),
    ScopeName             String CODEC(Default),
    ScopeVersion          String CODEC(Default),
    ScopeAttributes       Map(LowCardinality(String), String) CODEC(Default),
    ScopeDroppedAttrCount UInt32 CODEC(Default),
    ScopeSchemaUrl        String CODEC(Default),
    ServiceName           LowCardinality(String) CODEC(Default),
    MetricName            LowCardinality(String) CODEC(Default),
    MetricDescription     String CODEC(Default),
    MetricUnit            String CODEC(Default),
    Attributes            Map(LowCardinality(String), String) CODEC(Default),
    StartTimeUnix         DateTime64(9) CODEC(Delta, ZSTD(1)),
    TimeUnix              DateTime64(9) CODEC(Delta, ZSTD(1)),
    Value                 Float64 CODEC(Default),
    Flags                 UInt32 CODEC(Default),
    Exemplars Nested (
        FilteredAttributes Map(LowCardinality(String), String),
        TimeUnix           DateTime64(9),
        Value              Float64,
        SpanId             String,
        TraceId            String
    ) CODEC(Default),

    tenant_id UUID MATERIALIZED toUUIDOrZero(ResourceAttributes['scry.tenant_id']),
    stream    LowCardinality(String) MATERIALIZED ResourceAttributes['scry.stream'],

    InsertTime DateTime64(9) DEFAULT now64(9) COMMENT 'When the row was inserted'
)
ENGINE = MergeTree
PARTITION BY toDate(TimeUnix)
ORDER BY (tenant_id, stream, MetricName, TimeUnix)
TTL toDate(TimeUnix) + INTERVAL 7 DAY RECOMPRESS CODEC(ZSTD(6))
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         use_const_adaptive_granularity = 1,
         old_parts_lifetime = 480;

CREATE TABLE IF NOT EXISTS raw_otel_metrics_histogram
(
    ResourceAttributes    Map(LowCardinality(String), String) CODEC(Default),
    ResourceSchemaUrl     String CODEC(Default),
    ScopeName             String CODEC(Default),
    ScopeVersion          String CODEC(Default),
    ScopeAttributes       Map(LowCardinality(String), String) CODEC(Default),
    ScopeDroppedAttrCount UInt32 CODEC(Default),
    ScopeSchemaUrl        String CODEC(Default),
    ServiceName           LowCardinality(String) CODEC(Default),
    MetricName            LowCardinality(String) CODEC(Default),
    MetricDescription     String CODEC(Default),
    MetricUnit            String CODEC(Default),
    Attributes            Map(LowCardinality(String), String) CODEC(Default),
    StartTimeUnix         DateTime64(9) CODEC(Delta, ZSTD(1)),
    TimeUnix              DateTime64(9) CODEC(Delta, ZSTD(1)),
    Count                 UInt64 CODEC(Delta, ZSTD(1)),
    Sum                   Float64 CODEC(Default),
    BucketCounts          Array(UInt64) CODEC(Default),
    ExplicitBounds        Array(Float64) CODEC(Default),
    Exemplars Nested (
        FilteredAttributes Map(LowCardinality(String), String),
        TimeUnix           DateTime64(9),
        Value              Float64,
        SpanId             String,
        TraceId            String
    ) CODEC(Default),
    Flags                  UInt32 CODEC(Default),
    Min                    Float64 CODEC(Default),
    Max                    Float64 CODEC(Default),
    AggregationTemporality Int32 CODEC(Default),

    tenant_id UUID MATERIALIZED toUUIDOrZero(ResourceAttributes['scry.tenant_id']),
    stream    LowCardinality(String) MATERIALIZED ResourceAttributes['scry.stream'],

    InsertTime DateTime64(9) DEFAULT now64(9) COMMENT 'When the row was inserted'
)
ENGINE = MergeTree
PARTITION BY toDate(TimeUnix)
ORDER BY (tenant_id, stream, MetricName, TimeUnix)
TTL toDate(TimeUnix) + INTERVAL 7 DAY RECOMPRESS CODEC(ZSTD(6))
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         use_const_adaptive_granularity = 1,
         old_parts_lifetime = 480;

CREATE TABLE IF NOT EXISTS raw_otel_metrics_exponential_histogram
(
    ResourceAttributes    Map(LowCardinality(String), String) CODEC(Default),
    ResourceSchemaUrl     String CODEC(Default),
    ScopeName             String CODEC(Default),
    ScopeVersion          String CODEC(Default),
    ScopeAttributes       Map(LowCardinality(String), String) CODEC(Default),
    ScopeDroppedAttrCount UInt32 CODEC(Default),
    ScopeSchemaUrl        String CODEC(Default),
    ServiceName           LowCardinality(String) CODEC(Default),
    MetricName            LowCardinality(String) CODEC(Default),
    MetricDescription     String CODEC(Default),
    MetricUnit            String CODEC(Default),
    Attributes            Map(LowCardinality(String), String) CODEC(Default),
    StartTimeUnix         DateTime64(9) CODEC(Delta, ZSTD(1)),
    TimeUnix              DateTime64(9) CODEC(Delta, ZSTD(1)),
    Count                 UInt64 CODEC(Delta, ZSTD(1)),
    Sum                   Float64 CODEC(Default),
    Scale                 Int32 CODEC(Default),
    ZeroCount             UInt64 CODEC(Default),
    PositiveOffset        Int32 CODEC(Default),
    PositiveBucketCounts  Array(UInt64) CODEC(Default),
    NegativeOffset        Int32 CODEC(Default),
    NegativeBucketCounts  Array(UInt64) CODEC(Default),
    Exemplars Nested (
        FilteredAttributes Map(LowCardinality(String), String),
        TimeUnix           DateTime64(9),
        Value              Float64,
        SpanId             String,
        TraceId            String
    ) CODEC(Default),
    Flags                  UInt32 CODEC(Default),
    Min                    Float64 CODEC(Default),
    Max                    Float64 CODEC(Default),
    AggregationTemporality Int32 CODEC(Default),

    tenant_id UUID MATERIALIZED toUUIDOrZero(ResourceAttributes['scry.tenant_id']),
    stream    LowCardinality(String) MATERIALIZED ResourceAttributes['scry.stream'],

    InsertTime DateTime64(9) DEFAULT now64(9) COMMENT 'When the row was inserted'
)
ENGINE = MergeTree
PARTITION BY toDate(TimeUnix)
ORDER BY (tenant_id, stream, MetricName, TimeUnix)
TTL toDate(TimeUnix) + INTERVAL 7 DAY RECOMPRESS CODEC(ZSTD(6))
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         use_const_adaptive_granularity = 1,
         old_parts_lifetime = 480;

CREATE TABLE IF NOT EXISTS raw_otel_metrics_summary
(
    ResourceAttributes    Map(LowCardinality(String), String) CODEC(Default),
    ResourceSchemaUrl     String CODEC(Default),
    ScopeName             String CODEC(Default),
    ScopeVersion          String CODEC(Default),
    ScopeAttributes       Map(LowCardinality(String), String) CODEC(Default),
    ScopeDroppedAttrCount UInt32 CODEC(Default),
    ScopeSchemaUrl        String CODEC(Default),
    ServiceName           LowCardinality(String) CODEC(Default),
    MetricName            LowCardinality(String) CODEC(Default),
    MetricDescription     String CODEC(Default),
    MetricUnit            String CODEC(Default),
    Attributes            Map(LowCardinality(String), String) CODEC(Default),
    StartTimeUnix         DateTime64(9) CODEC(Delta, ZSTD(1)),
    TimeUnix              DateTime64(9) CODEC(Delta, ZSTD(1)),
    Count                 UInt64 CODEC(Delta, ZSTD(1)),
    Sum                   Float64 CODEC(Default),
    ValueAtQuantiles Nested (
        Quantile Float64,
        Value    Float64
    ) CODEC(Default),
    Flags UInt32 CODEC(Default),

    tenant_id UUID MATERIALIZED toUUIDOrZero(ResourceAttributes['scry.tenant_id']),
    stream    LowCardinality(String) MATERIALIZED ResourceAttributes['scry.stream'],

    InsertTime DateTime64(9) DEFAULT now64(9) COMMENT 'When the row was inserted'
)
ENGINE = MergeTree
PARTITION BY toDate(TimeUnix)
ORDER BY (tenant_id, stream, MetricName, TimeUnix)
TTL toDate(TimeUnix) + INTERVAL 7 DAY RECOMPRESS CODEC(ZSTD(6))
SETTINGS non_replicated_deduplication_window = 1000,
         enable_block_number_column = 1,
         enable_block_offset_column = 1,
         use_const_adaptive_granularity = 1,
         old_parts_lifetime = 480;
