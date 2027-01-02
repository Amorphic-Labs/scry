//! The OTLP envelope: attributes the agent adds to every record it forwards.
//!
//! Resource attributes hold what a whole batch shares; log attributes hold what one record
//! alone has.

/// The prefix of the envelope's keys, and of [`PERSON`], the one such key a sender sets.
pub const PREFIX: &str = "scry.";

/// Whether `key` is one of the agent's own, which a sender can't set and which no harness wrote:
/// a [`PREFIX`] key other than [`PERSON`].
pub fn is_agent_key(key: &str) -> bool {
    key.starts_with(PREFIX) && key != PERSON
}

/// Resource: the tenant UUID from `TenantResolver`.
pub const TENANT_ID: &str = "scry.tenant_id";
/// Resource: the stream name.
pub const STREAM: &str = "scry.stream";
/// Resource: the agent's generated host id.
pub const HOST: &str = "scry.host";
/// Resource: OTel's `host.name`, the machine's hostname, identity data. The agent states it on
/// its own metrics only, beside [`HOST`]: on a record it relays, the key names the sender's
/// machine.
pub const HOST_NAME: &str = "host.name";
/// Resource: the harness version that wrote the record, when the harness module knows it,
/// from the file context ([`crate::FileContext::harness_version`]).
pub const HARNESS_VERSION: &str = "scry.harness_version";
/// Resource: OTel's `service.name`, the sender's name.
pub const SERVICE_NAME: &str = "service.name";
/// Resource: OTel's `service.version`, the version a harness states on the OTLP it exports.
///
/// A record without [`HARNESS_VERSION`] takes its version from it. scry's own metrics carry it
/// too: the agent and the server send their [`Build`], and the collector sends its release.
pub const SERVICE_VERSION: &str = "service.version";
/// Resource: the person whose data the record is, when its sender names one. The one `scry.*`
/// key a sender sets, which the agent passes through.
pub const PERSON: &str = "scry.person";

/// The build of a scry binary: the full hash of the commit it was built from, with `-dirty`
/// appended when tracked files had changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Build(&'static str);

impl Build {
    /// The build whose text is `stamp`.
    pub const fn new(stamp: &'static str) -> Self {
        Self(stamp)
    }

    /// The build's text, as [`SERVICE_VERSION`] states it.
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// Log: the source file's path, for file surfaces.
pub const FILE: &str = "scry.file";
/// Log: the record's byte offset in its file, in decompressed bytes for a compressed file.
pub const OFFSET: &str = "scry.offset";
/// Log: a file line's length in bytes, its newline included when it has one.
///
/// The next line of the file starts at its [`OFFSET`] plus this, unless a blank line, which the
/// agent never sends, comes between. In decompressed bytes for a compressed file.
pub const LENGTH: &str = "scry.length";
/// Log: a file line's number in its file, from 1, blank lines counted.
///
/// Absent on a line sent by an agent from before it counted them.
pub const LINE: &str = "scry.line";
/// Log: the identity of a file line's file that outlives a rename or a move.
///
/// It is `<inode>:<birth_unix_nanos>`, the inode and birth time the agent keys the file's cursor
/// by; the birth time tells the file from an earlier, deleted one whose inode it reuses. Absent
/// on a file system that keeps no birth times, where the file has no such identity.
pub const FILE_ID: &str = "scry.file_id";
/// Log: the id of the reading a file line belongs to, once its file was written anew
/// ([`crate::FileReading`]). Absent on a line of a file's first reading.
pub const READING: &str = "scry.reading";
/// Log: the id of the reading that replaced this record's, as the server marks the record once it
/// has proof ([`crate::Replacement`]). No sender sets it.
pub const REPLACED: &str = "scry.replaced";
/// The event name of the log on [`AGENT_STREAM`] whose body is a [`crate::ClosedReading`].
pub const READING_CLOSED: &str = "scry.reading_closed";
/// Log: the row watermark, for database surfaces.
pub const CURSOR: &str = "scry.cursor";
/// Resource, log and span: the prefix of one tag per secret match, declared with the data classes.
pub use scry_schema::SECRET_PREFIX;
/// Log: the id scry's hook command mints once per hook invocation, from
/// [`Position::Hook`](crate::Position::Hook).
pub const HOOK_ID: &str = "scry.hook_id";
/// Log: the size in bytes of a record sent as an empty placeholder.
pub const OVERSIZED: &str = "scry.oversized";

/// The stream of passthrough OTLP whose `service.name` matches no harness.
pub const UNKNOWN_OTLP_STREAM: &str = "otlp.unknown";
/// The stream of the collector's own metrics.
pub const COLLECTOR_STREAM: &str = "scry.collector";
/// The collector's gauge of the batches waiting in one exporter's queue, by
/// [`COLLECTOR_DATA_TYPE`].
pub const COLLECTOR_QUEUE_SIZE: &str = "otelcol_exporter_queue_size";
/// The attribute of a collector export queue's point that names the signal the queue holds:
/// `logs`, `traces` or `metrics`.
pub const COLLECTOR_DATA_TYPE: &str = "data_type";
/// The collector's cumulative sum of the log records an exporter failed to send, by
/// [`COLLECTOR_EXPORTER`].
pub const COLLECTOR_SEND_FAILED_LOG_RECORDS: &str = "otelcol_exporter_send_failed_log_records";
/// The collector's cumulative sum of the metric points an exporter failed to send, by
/// [`COLLECTOR_EXPORTER`].
pub const COLLECTOR_SEND_FAILED_METRIC_POINTS: &str = "otelcol_exporter_send_failed_metric_points";
/// The collector's cumulative sum of the spans an exporter failed to send, by
/// [`COLLECTOR_EXPORTER`].
pub const COLLECTOR_SEND_FAILED_SPANS: &str = "otelcol_exporter_send_failed_spans";
/// The attribute of a collector exporter's point that names the exporter, such as `clickhouse`.
pub const COLLECTOR_EXPORTER: &str = "exporter";
/// The stream of the agent's own metrics: its disks' free space, the records it dropped, refused
/// or held and its failed cursor saves.
pub const AGENT_STREAM: &str = "scry.agent";
/// The agent's gauge of the free bytes on the disk holding its state folder and spool.
pub const AGENT_STATE_DISK_FREE_BYTES: &str = "scry.agent.state_disk_free_bytes";
/// The agent's gauge of the free bytes on the data disk, which holds the collector's queue and
/// ClickHouse's data.
pub const AGENT_DATA_DISK_FREE_BYTES: &str = "scry.agent.data_disk_free_bytes";
/// The agent's cumulative sum of the harnesses' passthrough records it refused while the data
/// disk was low, by [`AGENT_SIGNAL`].
///
/// A harness may retry them, so a record can be refused more than once. The collector's and the
/// server's own reports, which neither resends, don't count.
pub const AGENT_REFUSED_RECORDS: &str = "scry.agent.refused_records";
/// The attribute of an [`AGENT_REFUSED_RECORDS`] point that names the records' signal: `logs`,
/// `traces` or `metrics`.
pub const AGENT_SIGNAL: &str = "signal";
/// The agent's cumulative sum of the records it or `scry hook` dropped, by
/// [`AGENT_DROP_REASON`].
pub const AGENT_DROPPED_RECORDS: &str = "scry.agent.dropped_records";
/// The agent's cumulative sum of its cursor saves that failed, as on a full state disk.
pub const AGENT_CURSOR_SAVE_FAILURES: &str = "scry.agent.cursor_save_failures";
/// The agent's cumulative sum of the captured records it held, which the collector refused for
/// good.
///
/// The agent keeps each where it is until it restarts, a spooled record in its spool file and a
/// database record behind its stream's cursor, and the next start sends it again, so a record
/// refused on every start counts once per start.
pub const AGENT_HELD_RECORDS: &str = "scry.agent.held_records";
/// The attribute of an [`AGENT_DROPPED_RECORDS`] point that names why its records were dropped.
pub const AGENT_DROP_REASON: &str = "reason";
/// The agent's cumulative sum of the secret values it tagged, by [`AGENT_RULE`]: one per match.
pub const AGENT_TAGGED_VALUES: &str = "scry.agent.tagged_values";
/// The agent's gauge of the distinct secret values it tagged since it started, by
/// [`AGENT_RULE`], told apart by secret fingerprint.
pub const AGENT_DISTINCT_TAGGED_VALUES: &str = "scry.agent.distinct_tagged_values";
/// The agent's cumulative sum of the matches it didn't tag because config ignores their value
/// (`agent.ignored_secrets`), by [`AGENT_RULE`].
pub const AGENT_SUPPRESSED_VALUES: &str = "scry.agent.suppressed_values";
/// The attribute of an [`AGENT_TAGGED_VALUES`], [`AGENT_DISTINCT_TAGGED_VALUES`] or
/// [`AGENT_SUPPRESSED_VALUES`] point that names the sanitizer rule that matched.
pub const AGENT_RULE: &str = "rule";
/// The stream of the server's own metrics, which it sends to the agent with this
/// `service.name`.
///
/// It holds the pipeline loops' failed passes, the CPU and memory of each part of scry, the
/// stores' memory, disk and connections, and the raw tables' ingest lag.
pub const SERVER_STREAM: &str = "scry.server";
/// The server's gauge of one pipeline loop's failed passes in a row, by [`SERVER_LOOP`]: 0 once
/// its latest pass succeeded.
pub const SERVER_LOOP_FAILED_PASSES: &str = "scry.server.loop_failed_passes";
/// The attribute of a [`SERVER_LOOP_FAILED_PASSES`] point that names its loop.
///
/// A cursor's loop is `<consumer> v<version> <table> <pass>`, as
/// `claude-code.otel v3 raw_otel_logs live`, or `<consumer> <table> <pass>` for a harness's scan,
/// which has no version, as `claude-code/scan raw_otel_logs live`; a linker's settle loop
/// `<linker> v<version> settle`, as `codex.tier v1 settle`; the replay runner's `replay`.
pub const SERVER_LOOP: &str = "loop";
/// The server's gauge of the bytes ClickHouse uses: the larger of the memory it tracks and its
/// resident memory, which it checks against its cap.
pub const SERVER_CLICKHOUSE_MEMORY_BYTES: &str = "scry.server.clickhouse_memory_bytes";
/// The server's gauge of ClickHouse's memory cap in bytes (`max_server_memory_usage`); not
/// reported while ClickHouse sets none.
pub const SERVER_CLICKHOUSE_MEMORY_LIMIT_BYTES: &str = "scry.server.clickhouse_memory_limit_bytes";
/// The server's gauge of the CPU one part used over the report's last interval, in cores, by
/// [`SERVER_PART`].
///
/// 0.25 is a quarter of one core. It isn't reported on the part's first reading, or after the
/// part restarted: its cgroup folder is a new one, or its CPU time went backwards.
pub const SERVER_PART_CPU_CORES: &str = "scry.server.part_cpu_cores";
/// The server's gauge of one part's memory in bytes, by [`SERVER_PART`]: scry's resident set, or a
/// container's `memory.current` less its `inactive_file`, as `docker stats` counts it.
pub const SERVER_PART_MEMORY_BYTES: &str = "scry.server.part_memory_bytes";
/// The server's gauge of a container's memory limit in bytes (`memory.max`), by [`SERVER_PART`];
/// not reported for scry, or for a container without a limit.
pub const SERVER_PART_MEMORY_LIMIT_BYTES: &str = "scry.server.part_memory_limit_bytes";
/// The server's gauge, always 1, of a part it couldn't read this report, by [`SERVER_PART`] and
/// [`SERVER_UNREAD_REASON`].
pub const SERVER_PART_UNREAD: &str = "scry.server.part_unread";
/// The attribute of a part's point that names the part: `scry` (the agent and the server, one
/// process), `collector`, `clickhouse` or `postgres`.
pub const SERVER_PART: &str = "part";
/// The attribute of a [`SERVER_PART_UNREAD`] point that names why the part wasn't read.
///
/// `no_cgroup`: no cgroup v2 folder of its container; `unreadable`: a file failed to read or
/// parse; `not_running`: no container id.
pub const SERVER_UNREAD_REASON: &str = "reason";
/// The server's gauge of the bytes on disk of ClickHouse's active data parts in scry's database,
/// by [`SERVER_LAYER`].
pub const SERVER_CLICKHOUSE_DISK_BYTES: &str = "scry.server.clickhouse_disk_bytes";
/// The attribute of a [`SERVER_CLICKHOUSE_DISK_BYTES`] point that names the tables' layer: `raw`
/// (`raw_*`), `content` (`core_content_*`), `core` (other `core_*`) or `other`.
pub const SERVER_LAYER: &str = "layer";
/// The server's gauge of ClickHouse's active data parts in scry's database.
pub const SERVER_CLICKHOUSE_PARTS: &str = "scry.server.clickhouse_parts";
/// The server's gauge of the merges running in scry's ClickHouse database.
pub const SERVER_CLICKHOUSE_MERGES: &str = "scry.server.clickhouse_merges";
/// The server's gauge of the uncompressed bytes in the active patch parts of the table of scry's
/// ClickHouse database that holds the most, which ClickHouse caps per table.
pub const SERVER_CLICKHOUSE_PATCH_BYTES_MAX: &str = "scry.server.clickhouse_patch_bytes_max";
/// The server's gauge of ClickHouse's cap on a table's uncompressed bytes in patch parts.
///
/// Past `max_uncompressed_bytes_in_patches`, ClickHouse refuses lightweight deletes and updates.
/// It isn't reported while ClickHouse sets no cap.
pub const SERVER_CLICKHOUSE_PATCH_LIMIT_BYTES: &str = "scry.server.clickhouse_patch_limit_bytes";
/// The server's gauge of the bytes scry's Postgres database takes (`pg_database_size`).
pub const SERVER_POSTGRES_BYTES: &str = "scry.server.postgres_bytes";
/// The server's gauge of its Postgres pool's open connections.
pub const SERVER_POSTGRES_POOL_CONNECTIONS: &str = "scry.server.postgres_pool_connections";
/// The server's gauge of the most connections its Postgres pool opens.
pub const SERVER_POSTGRES_POOL_MAX: &str = "scry.server.postgres_pool_max";
/// The server's gauge of the median ingest lag in milliseconds, by [`SERVER_INGEST_STREAM`] and
/// [`SERVER_INGEST_TABLE`], over the rows inserted into a raw table since its report before.
///
/// A row's lag is its insert time less its record's time: a span's end, or any other record's
/// own time. Not reported for a table that took no row, or on the server's first report.
pub const SERVER_INGEST_LAG_P50_MS: &str = "scry.server.ingest_lag_p50_ms";
/// The server's gauge of the 95th percentile ingest lag in milliseconds, over the rows of
/// [`SERVER_INGEST_LAG_P50_MS`].
pub const SERVER_INGEST_LAG_P95_MS: &str = "scry.server.ingest_lag_p95_ms";
/// The server's gauge of the rows behind [`SERVER_INGEST_LAG_P50_MS`]'s point of the same
/// attributes.
pub const SERVER_INGEST_RECORDS: &str = "scry.server.ingest_records";
/// The attribute of an ingest lag point that names the rows' stream.
pub const SERVER_INGEST_STREAM: &str = "stream";
/// The attribute of an ingest lag point that names the raw table the rows went to, as
/// `raw_otel_logs`: one stream can write several, and their quantiles don't combine.
pub const SERVER_INGEST_TABLE: &str = "table";
