//! scry's own connector: the metrics scry's agent, its collector and its server report about
//! themselves, on streams `scry.agent`, `scry.collector` and `scry.server`, which its id owns. It
//! maps each gauge and sum point to a `core_scry_metric` row, so pipeline health and the seeded
//! monitors read them as registry metrics, and skips the points of a metric scry no longer sends.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use scry_pipeline::envelope::{
    AGENT_CURSOR_SAVE_FAILURES, AGENT_DATA_DISK_FREE_BYTES, AGENT_DISTINCT_TAGGED_VALUES,
    AGENT_DROP_REASON, AGENT_DROPPED_RECORDS, AGENT_HELD_RECORDS, AGENT_REFUSED_RECORDS,
    AGENT_RULE, AGENT_SIGNAL, AGENT_STATE_DISK_FREE_BYTES, AGENT_STREAM, AGENT_SUPPRESSED_VALUES,
    AGENT_TAGGED_VALUES, COLLECTOR_DATA_TYPE, COLLECTOR_EXPORTER, COLLECTOR_QUEUE_SIZE,
    COLLECTOR_SEND_FAILED_LOG_RECORDS, COLLECTOR_SEND_FAILED_METRIC_POINTS,
    COLLECTOR_SEND_FAILED_SPANS, COLLECTOR_STREAM, HOST_NAME, SERVER_CLICKHOUSE_DISK_BYTES,
    SERVER_CLICKHOUSE_MEMORY_BYTES, SERVER_CLICKHOUSE_MEMORY_LIMIT_BYTES, SERVER_CLICKHOUSE_MERGES,
    SERVER_CLICKHOUSE_PARTS, SERVER_CLICKHOUSE_PATCH_BYTES_MAX,
    SERVER_CLICKHOUSE_PATCH_LIMIT_BYTES, SERVER_INGEST_LAG_P50_MS, SERVER_INGEST_LAG_P95_MS,
    SERVER_INGEST_RECORDS, SERVER_INGEST_STREAM, SERVER_INGEST_TABLE, SERVER_LAYER, SERVER_LOOP,
    SERVER_LOOP_FAILED_PASSES, SERVER_PART, SERVER_PART_CPU_CORES, SERVER_PART_MEMORY_BYTES,
    SERVER_PART_MEMORY_LIMIT_BYTES, SERVER_PART_UNREAD, SERVER_POSTGRES_BYTES,
    SERVER_POSTGRES_POOL_CONNECTIONS, SERVER_POSTGRES_POOL_MAX, SERVER_STREAM,
    SERVER_UNREAD_REASON,
};
use scry_pipeline::{
    Connector, Field, KindDeclaration, Linker, MapOutcome, MappedRows, Normalizer, RawInput,
    RawMetric, RawRecord, RawSignal, Roots, RowContext, RuleName, SkipRule, SkippedRecord, Source,
    StreamInventory, metric_kind,
};
use scry_schema::{
    CoreRow, CoreTable, EventId, ExtId, HostName, HostRow, NativeId, NormalizerId, Owner, RawTable,
    RecordKind, ScryMetricRow,
};

/// The connector's owner id, which owns every `scry.*` stream.
pub const ID: &str = "scry";

static CONNECTOR_ID: LazyLock<ExtId> = LazyLock::new(|| ID.parse().expect("a valid id"));

/// The id of the normalizer of scry's own metrics.
const METRICS: &str = "scry.metrics";

/// The agent's gauges.
const AGENT_GAUGES: &[&str] = &[
    AGENT_DATA_DISK_FREE_BYTES,
    AGENT_DISTINCT_TAGGED_VALUES,
    AGENT_STATE_DISK_FREE_BYTES,
];

/// The agent's sums.
const AGENT_SUMS: &[&str] = &[
    AGENT_CURSOR_SAVE_FAILURES,
    AGENT_DROPPED_RECORDS,
    AGENT_HELD_RECORDS,
    AGENT_REFUSED_RECORDS,
    AGENT_SUPPRESSED_VALUES,
    AGENT_TAGGED_VALUES,
];

/// The server's gauges.
const SERVER_GAUGES: &[&str] = &[
    SERVER_CLICKHOUSE_DISK_BYTES,
    SERVER_CLICKHOUSE_MEMORY_BYTES,
    SERVER_CLICKHOUSE_MEMORY_LIMIT_BYTES,
    SERVER_CLICKHOUSE_MERGES,
    SERVER_CLICKHOUSE_PARTS,
    SERVER_CLICKHOUSE_PATCH_BYTES_MAX,
    SERVER_CLICKHOUSE_PATCH_LIMIT_BYTES,
    SERVER_INGEST_LAG_P50_MS,
    SERVER_INGEST_LAG_P95_MS,
    SERVER_INGEST_RECORDS,
    SERVER_LOOP_FAILED_PASSES,
    SERVER_PART_CPU_CORES,
    SERVER_PART_MEMORY_BYTES,
    SERVER_PART_MEMORY_LIMIT_BYTES,
    SERVER_PART_UNREAD,
    SERVER_POSTGRES_BYTES,
    SERVER_POSTGRES_POOL_CONNECTIONS,
    SERVER_POSTGRES_POOL_MAX,
];

/// The server's gauges a newer server no longer sends, whose raw rows stay, each with the rule
/// that skips it.
const RETIRED_SERVER_GAUGES: &[(&str, SkipRule)] =
    &[("scry.server.cursor_failed_passes", RETIRED_METRIC)];

/// A metric scry no longer sends: its points are retired data, which no row holds.
const RETIRED_METRIC: SkipRule = SkipRule {
    name: RuleName::new("retired_metric"),
    source: "`scry.server.cursor_failed_passes` replaced by `scry.server.loop_failed_passes`",
    record: SkippedRecord::SkippedKind,
};

/// The collector's gauges at its normal telemetry level, from the `metadata.yaml` of
/// opentelemetry-collector v0.164.0's `exporter/exporterhelper` and `service`.
const COLLECTOR_GAUGES: &[&str] = &[
    "otelcol_exporter_queue_capacity",
    COLLECTOR_QUEUE_SIZE,
    "otelcol_process_memory_rss",
    "otelcol_process_runtime_heap_alloc_bytes",
    "otelcol_process_runtime_total_sys_memory_bytes",
];

/// The collector's sums at its normal telemetry level for the logs, traces and metrics pipelines
/// `scry up` configures, from the `metadata.yaml` of opentelemetry-collector v0.164.0's
/// `exporter/exporterhelper`, `receiver/receiverhelper`, `processor/processorhelper`,
/// `processor/memorylimiterprocessor` and `service`.
const COLLECTOR_SUMS: &[&str] = &[
    "otelcol_exporter_enqueue_failed_log_records",
    "otelcol_exporter_enqueue_failed_metric_points",
    "otelcol_exporter_enqueue_failed_spans",
    "otelcol_exporter_in_flight_requests",
    COLLECTOR_SEND_FAILED_LOG_RECORDS,
    COLLECTOR_SEND_FAILED_METRIC_POINTS,
    COLLECTOR_SEND_FAILED_SPANS,
    "otelcol_exporter_sent_log_records",
    "otelcol_exporter_sent_metric_points",
    "otelcol_exporter_sent_spans",
    "otelcol_process_cpu_seconds",
    "otelcol_process_runtime_total_alloc_bytes",
    "otelcol_process_uptime",
    "otelcol_processor_incoming_items",
    "otelcol_processor_memory_limiter_accepted_log_records",
    "otelcol_processor_memory_limiter_accepted_metric_points",
    "otelcol_processor_memory_limiter_accepted_spans",
    "otelcol_processor_memory_limiter_refused_log_records",
    "otelcol_processor_memory_limiter_refused_metric_points",
    "otelcol_processor_memory_limiter_refused_spans",
    "otelcol_processor_outgoing_items",
    "otelcol_receiver_accepted_log_records",
    "otelcol_receiver_accepted_metric_points",
    "otelcol_receiver_accepted_spans",
    "otelcol_receiver_failed_log_records",
    "otelcol_receiver_failed_metric_points",
    "otelcol_receiver_failed_spans",
    "otelcol_receiver_refused_log_records",
    "otelcol_receiver_refused_metric_points",
    "otelcol_receiver_refused_spans",
];

/// The column a point's attributes go to.
const METRIC_ATTRIBUTES: &str = "core_scry_metric.metric_attributes";

/// The version of the build that sent a point: the agent's and the server's commit, the
/// collector's release.
const RESOURCE_VERSION: Field = Field::dropped(
    "resource.service.version",
    "the store reads it as the record's version, which every row's header holds",
);

/// The field path of the agent's hostname, which its points' resource carries.
const AGENT_HOST_NAME: &str = "resource.host.name";

/// The fields an agent point can carry: its host's name, the reason a drop counts under, the
/// signal a refusal counts under, the rule a secret value counts under, and the version of the
/// build that sent the point.
const AGENT_FIELDS: &[Field] = &[
    Field::column(AGENT_HOST_NAME, "core_host.name"),
    Field::column(AGENT_DROP_REASON, METRIC_ATTRIBUTES),
    Field::column(AGENT_RULE, METRIC_ATTRIBUTES),
    Field::column(AGENT_SIGNAL, METRIC_ATTRIBUTES),
    RESOURCE_VERSION,
];

/// The fields a server point can carry: the loop a count of failed passes is of, the part a
/// reading is of and why it went unread, the layer of a disk's bytes, the stream and raw table an
/// ingest lag is of, the `service.name` the server sends under, and the version of the build that
/// sent the point.
const SERVER_FIELDS: &[Field] = &[
    Field::column(SERVER_INGEST_STREAM, METRIC_ATTRIBUTES),
    Field::column(SERVER_INGEST_TABLE, METRIC_ATTRIBUTES),
    Field::column(SERVER_LAYER, METRIC_ATTRIBUTES),
    Field::column(SERVER_LOOP, METRIC_ATTRIBUTES),
    Field::column(SERVER_PART, METRIC_ATTRIBUTES),
    Field::column(SERVER_UNREAD_REASON, METRIC_ATTRIBUTES),
    Field::dropped(
        "resource.service.name",
        "always scry.server, which the stream already names",
    ),
    RESOURCE_VERSION,
];

/// The fields a collector point can carry: the attributes that tell its series apart, and the
/// collector's resource.
const COLLECTOR_FIELDS: &[Field] = &[
    Field::column(COLLECTOR_DATA_TYPE, METRIC_ATTRIBUTES),
    Field::column(COLLECTOR_EXPORTER, METRIC_ATTRIBUTES),
    Field::column("otel.signal", METRIC_ATTRIBUTES),
    Field::column("processor", METRIC_ATTRIBUTES),
    Field::column("receiver", METRIC_ATTRIBUTES),
    Field::column("transport", METRIC_ATTRIBUTES),
    Field::dropped(
        "resource.service.name",
        "always scry.collector, which the stream already names",
    ),
    Field::dropped(
        "resource.service.instance.id",
        "a random id per collector start; a sum's series start already tells starts apart",
    ),
    RESOURCE_VERSION,
];

/// The inventory of `stream`'s points in `table`, of the metrics `names`, each of which
/// carries `fields`, and of the `retired` metrics, each skipped under its rule.
fn inventory(
    table: RawTable,
    stream: &str,
    names: &[&str],
    fields: &'static [Field],
    retired: &[(&str, SkipRule)],
) -> Arc<StreamInventory> {
    let normalizer = normalizer_id();
    let kind = |name: &str| {
        name.parse::<RecordKind>()
            .expect("a declared kind is valid")
    };
    let read = names.iter().map(|name| {
        (
            kind(name),
            KindDeclaration::read(normalizer.clone(), [], fields.into()),
        )
    });
    let skipped = retired
        .iter()
        .map(|(name, rule)| (kind(name), KindDeclaration::Skip(*rule)));
    let kinds = read.chain(skipped);
    Arc::new(StreamInventory::new(
        table,
        stream.parse().expect("a valid stream name"),
        metric_kind,
        normalizer.clone(),
        kinds,
    ))
}

fn normalizer_id() -> NormalizerId {
    METRICS.parse().expect("a valid normalizer id")
}

/// scry's own connector.
#[derive(Debug, Default)]
pub struct Scry;

impl Connector for Scry {
    fn id(&self) -> &ExtId {
        &CONNECTOR_ID
    }

    fn sources(&self, _roots: &Roots) -> Vec<Box<dyn Source>> {
        Vec::new()
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        vec![Box::new(MetricsNormalizer::new())]
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        Vec::new()
    }
}

/// Maps each gauge and sum point of scry's own streams to one `core_scry_metric` row.
struct MetricsNormalizer {
    id: NormalizerId,
    inputs: Box<[RawInput]>,
}

impl MetricsNormalizer {
    fn new() -> Self {
        let inventories = [
            inventory(
                RawTable::MetricsGauge,
                AGENT_STREAM,
                AGENT_GAUGES,
                AGENT_FIELDS,
                &[],
            ),
            inventory(
                RawTable::MetricsSum,
                AGENT_STREAM,
                AGENT_SUMS,
                AGENT_FIELDS,
                &[],
            ),
            inventory(
                RawTable::MetricsGauge,
                COLLECTOR_STREAM,
                COLLECTOR_GAUGES,
                COLLECTOR_FIELDS,
                &[],
            ),
            inventory(
                RawTable::MetricsSum,
                COLLECTOR_STREAM,
                COLLECTOR_SUMS,
                COLLECTOR_FIELDS,
                &[],
            ),
            inventory(
                RawTable::MetricsGauge,
                SERVER_STREAM,
                SERVER_GAUGES,
                SERVER_FIELDS,
                RETIRED_SERVER_GAUGES,
            ),
        ];
        Self {
            id: normalizer_id(),
            inputs: inventories
                .into_iter()
                .map(|inventory| RawInput { inventory })
                .collect(),
        }
    }
}

impl Normalizer for MetricsNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.id
    }

    fn version(&self) -> u32 {
        2
    }

    fn inputs(&self) -> &[RawInput] {
        &self.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        // Its inputs are the gauge and sum tables, which hold only metric points.
        let RawSignal::Metric(metric) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let Ok(metric_name) = metric.name.parse() else {
            return MapOutcome::Malformed;
        };
        let row = ScryMetricRow {
            header: record.header(point_id(record.raw(), metric), metric.time, BTreeMap::new()),
            session_id: None,
            metric: metric_name,
            unit: metric.unit.as_str().into(),
            point: metric.point,
            value: metric.value,
            metric_attributes: metric.attributes.clone(),
        };
        let mut rows = vec![CoreRow::ScryMetric(Box::new(row))];
        rows.extend(host_row(record, metric).map(|host| CoreRow::Host(Box::new(host))));
        MapOutcome::Mapped(MappedRows::new(rows).expect("the metric's row"))
    }
}

/// The name an agent point states for its host, as a `core_host` row; `None` for a point of
/// another stream, whose `host.name` would name the sender's machine rather than the agent's host
/// (a collector on another machine relays through the agent), or one without a host or a valid
/// name.
///
/// Its id derives from the host, the name and the point's time, so a point sent twice keeps one
/// row and each report writes its own, which the table's merges reduce to each name's newest.
fn host_row(record: RowContext<'_>, metric: &RawMetric) -> Option<HostRow> {
    let raw = record.raw();
    if raw.stream.as_str() != AGENT_STREAM {
        return None;
    }
    let host = raw.host?;
    let name: HostName = raw.resource.get(HOST_NAME)?.parse().ok()?;
    let parts: [NativeId; 3] = [
        host.to_string(),
        name.as_str().to_owned(),
        metric.time.to_rfc3339(),
    ]
    .map(|part| {
        part.parse().expect(
            "a UUID, a host name (non-empty, with no control character) and an RFC 3339 time are \
             key parts",
        )
    });
    let event_id = EventId::derive_in(
        CoreTable::Host,
        Owner::Connector(&CONNECTOR_ID),
        &[&parts[0], &parts[1], &parts[2]],
    );
    Some(HostRow {
        header: record.header(event_id, metric.time, BTreeMap::new()),
        session_id: None,
        name,
    })
}

/// A point's id. A point has no native id: its series (the metric, the emitter's host, the
/// point's attributes and a sum's start) and its time tell it apart, so a point sent twice keeps
/// one id and two hosts' points of one time keep two.
fn point_id(record: &RawRecord, metric: &RawMetric) -> EventId {
    let key = serde_json::json!({
        "metric": metric.name,
        "host": record.host,
        "attributes": metric.attributes,
        "start": metric.point.series_start(),
        "time": metric.time,
    });
    // JSON escapes every control character, so the key never holds the parts' separator.
    let key: NativeId = key
        .to_string()
        .parse()
        .expect("a JSON object is a non-empty key part");
    EventId::derive_in(
        CoreTable::ScryMetric,
        Owner::Connector(&CONNECTOR_ID),
        &[&key],
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use chrono::{DateTime, TimeZone, Utc};
    use proptest::prelude::*;
    use scry_pipeline::test_util::{check_fields, check_inventories, inventory_of, outcome, rows};
    use scry_pipeline::{FieldFate, KindDeclaration, RecordOutcome};
    use scry_schema::{HostId, MetricPoint, PointValue, Temporality, TenantId};
    use uuid::Uuid;

    use super::*;

    /// The map of `pairs`.
    fn attributes(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn at(second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, second)
            .single()
            .expect("a valid time")
    }

    /// A point of `name` on `stream` from host 9 at `at(10)`, of value 3, carrying
    /// `attributes`.
    fn point(
        stream: &str,
        name: &str,
        point: MetricPoint,
        attributes: BTreeMap<String, String>,
    ) -> RawRecord {
        RawRecord {
            block: 1,
            offset: 0,
            tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
            stream: stream.parse().expect("a valid stream"),
            resource: BTreeMap::new(),
            host: Some(HostId::from_uuid(Uuid::from_u128(9))),
            harness_version: None,
            signal: RawSignal::Metric(RawMetric {
                name: name.to_owned(),
                unit: "{record}".to_owned(),
                time: at(10),
                point,
                value: PointValue(3.0),
                attributes,
            }),
        }
    }

    fn cumulative() -> MetricPoint {
        MetricPoint::Sum {
            start: at(1),
            temporality: Temporality::Cumulative,
            is_monotonic: true,
        }
    }

    fn normalizers() -> Vec<Box<dyn Normalizer>> {
        Scry.normalizers()
    }

    /// A point of every declared metric, in its table, carrying every field its stream declares.
    fn every_metric() -> Vec<RawRecord> {
        let agent = attributes(&[
            ("reason", "too_large"),
            ("rule", "github-pat"),
            ("signal", "logs"),
        ]);
        let agent_resource = attributes(&[("service.version", "0123abc"), ("host.name", "host-a")]);
        let server = attributes(&[
            ("loop", "claude-code.otel v3 raw_otel_logs live"),
            ("stream", "claude-code.otel"),
            ("table", "raw_otel_logs"),
            ("layer", "raw"),
            ("part", "postgres"),
            ("reason", "no_cgroup"),
        ]);
        let server_resource = attributes(&[
            ("service.name", "scry.server"),
            ("service.version", "0123abc-dirty"),
        ]);
        let collector = attributes(&[
            ("data_type", "logs"),
            ("exporter", "clickhouse"),
            ("otel.signal", "logs"),
            ("processor", "memory_limiter"),
            ("receiver", "otlp"),
            ("transport", "grpc"),
        ]);
        let resource = attributes(&[
            ("service.name", "scry.collector"),
            ("service.instance.id", "0f3c"),
            ("service.version", "0.164.0"),
        ]);
        let streams = [
            (
                AGENT_STREAM,
                AGENT_GAUGES,
                MetricPoint::Gauge,
                &agent,
                Some(&agent_resource),
            ),
            (
                AGENT_STREAM,
                AGENT_SUMS,
                cumulative(),
                &agent,
                Some(&agent_resource),
            ),
            (
                COLLECTOR_STREAM,
                COLLECTOR_GAUGES,
                MetricPoint::Gauge,
                &collector,
                Some(&resource),
            ),
            (
                COLLECTOR_STREAM,
                COLLECTOR_SUMS,
                cumulative(),
                &collector,
                Some(&resource),
            ),
            (
                SERVER_STREAM,
                SERVER_GAUGES,
                MetricPoint::Gauge,
                &server,
                Some(&server_resource),
            ),
        ];
        streams
            .into_iter()
            .flat_map(|(stream, names, kind, fields, resource)| {
                names.iter().map(move |name| {
                    let mut record = point(stream, name, kind, fields.clone());
                    record.resource = resource.cloned().unwrap_or_default();
                    record
                })
            })
            .collect()
    }

    #[test]
    fn the_scry_streams_are_owned_by_the_connector() {
        for stream in [AGENT_STREAM, COLLECTOR_STREAM, SERVER_STREAM] {
            assert!(Scry.id().writes(&stream.parse().expect("a valid stream")));
        }
    }

    #[test]
    fn every_stream_has_one_inventory_and_every_field_a_fate() {
        let normalizers = normalizers();
        check_inventories(&normalizers);
        check_fields(&normalizers, &every_metric());
    }

    #[test]
    fn every_declared_metric_maps_to_its_point_and_an_agent_point_to_its_host_too() {
        let normalizers = normalizers();
        for record in every_metric() {
            assert_eq!(outcome(&normalizers, &record), RecordOutcome::Mapped);
            let tables: Vec<CoreTable> = rows(&normalizers, &record)
                .iter()
                .map(CoreRow::table)
                .collect();
            let expected = if record.stream.as_str() == AGENT_STREAM {
                vec![CoreTable::ScryMetric, CoreTable::Host]
            } else {
                vec![CoreTable::ScryMetric]
            };
            assert_eq!(tables, expected, "{}", record.stream.as_str());
        }
    }

    #[test]
    fn an_agent_point_names_its_host_at_each_report() {
        let normalizers = normalizers();
        let named = |stream: &str, name: &str, second: u32| {
            let mut record = point(
                stream,
                "scry.agent.state_disk_free_bytes",
                MetricPoint::Gauge,
                BTreeMap::new(),
            );
            record.resource = attributes(&[("host.name", name)]);
            if let RawSignal::Metric(metric) = &mut record.signal {
                metric.time = at(second);
            }
            record
        };
        let host_row = |record: &RawRecord| {
            rows(&normalizers, record)
                .into_iter()
                .find_map(|row| match row {
                    CoreRow::Host(host) => Some(*host),
                    _ => None,
                })
        };

        let first = host_row(&named(AGENT_STREAM, " host-a ", 10)).expect("a host row");
        assert_eq!(
            (
                first.header.host,
                first.header.ts,
                first.name.as_str(),
                first.session_id
            ),
            (
                Some(HostId::from_uuid(Uuid::from_u128(9))),
                at(10),
                "host-a",
                None
            )
        );
        // A point sent twice is one row; each later report is a row of its own, so a host that
        // returns to an earlier name has a newer row of it.
        let resent = host_row(&named(AGENT_STREAM, "host-a", 10)).expect("a host row");
        assert_eq!(resent.header.event_id, first.header.event_id);
        let renamed = host_row(&named(AGENT_STREAM, "host-b", 20)).expect("a host row");
        let returned = host_row(&named(AGENT_STREAM, "host-a", 30)).expect("a host row");
        let ids: BTreeSet<EventId> = [&first, &renamed, &returned]
            .map(|row| row.header.event_id)
            .into();
        assert_eq!(ids.len(), 3);

        // An empty name, one that can't be a key part, or a name another stream's sender states,
        // names no host; the point still maps to its metric row.
        for name in [" ", "host\u{1f}a"] {
            let tables: Vec<CoreTable> = rows(&normalizers, &named(AGENT_STREAM, name, 10))
                .iter()
                .map(CoreRow::table)
                .collect();
            assert_eq!(tables, [CoreTable::ScryMetric], "{name:?}");
        }
        let mut relayed = named(COLLECTOR_STREAM, "host-c", 10);
        if let RawSignal::Metric(metric) = &mut relayed.signal {
            metric.name = "otelcol_exporter_queue_size".to_owned();
        }
        assert_eq!(rows(&normalizers, &relayed).len(), 1);
    }

    #[test]
    fn a_drop_maps_to_its_point_with_its_reason_and_series_start() {
        let record = point(
            AGENT_STREAM,
            "scry.agent.dropped_records",
            cumulative(),
            attributes(&[("reason", "too_large")]),
        );
        let rows = rows(&normalizers(), &record);
        let [CoreRow::ScryMetric(row)] = rows.as_slice() else {
            panic!("one metric row");
        };
        assert_eq!(
            (row.header.ts, row.metric.as_str(), row.point, row.value,),
            (
                at(10),
                "scry.agent.dropped_records",
                cumulative(),
                PointValue(3.0),
            )
        );
        assert_eq!(
            row.metric_attributes,
            attributes(&[("reason", "too_large")])
        );
        assert_eq!(row.session_id, None);
    }

    #[test]
    fn a_point_drops_its_version_and_keeps_no_version_row_attribute() {
        let normalizers = normalizers();
        for (stream, metric) in [
            (AGENT_STREAM, "scry.agent.state_disk_free_bytes"),
            (SERVER_STREAM, "scry.server.postgres_bytes"),
            (COLLECTOR_STREAM, "otelcol_exporter_queue_size"),
        ] {
            let mut record = point(stream, metric, MetricPoint::Gauge, BTreeMap::new());
            record.resource = attributes(&[("service.version", "0123abc-dirty")]);
            let inventory = inventory_of(&normalizers, &record);
            let kind = inventory.kind_of(&record).expect("a declared metric");
            let Some(KindDeclaration::Read { fields, .. }) = inventory.declaration(&kind) else {
                panic!("{stream}: {metric} isn't read");
            };
            assert!(
                fields
                    .iter()
                    .any(|field| field.path == "resource.service.version"
                        && matches!(field.fate, FieldFate::Dropped(_))),
                "{stream}"
            );
            let [row] = rows(&normalizers, &record).try_into().expect("one row");
            assert!(row.header().attributes.is_empty(), "{stream}");
        }
    }

    #[test]
    fn a_metric_its_stream_doesnt_declare_counts_as_unmapped() {
        let normalizers = normalizers();
        let unknown = point(
            COLLECTOR_STREAM,
            "otelcol_exporter_new_counter",
            cumulative(),
            BTreeMap::new(),
        );
        assert_eq!(outcome(&normalizers, &unknown), RecordOutcome::Unmapped);
        // A gauge's name in the sum table is no declared sum.
        let misplaced = point(
            AGENT_STREAM,
            "scry.agent.state_disk_free_bytes",
            cumulative(),
            BTreeMap::new(),
        );
        assert_eq!(outcome(&normalizers, &misplaced), RecordOutcome::Unmapped);
    }

    #[test]
    fn a_retired_server_metric_is_skipped_under_its_rule() {
        let record = point(
            SERVER_STREAM,
            "scry.server.cursor_failed_passes",
            MetricPoint::Gauge,
            attributes(&[("cursor", "claude-code.otel v3 raw_otel_logs live")]),
        );
        assert_eq!(
            outcome(&normalizers(), &record),
            RecordOutcome::Skipped(RETIRED_METRIC)
        );
    }

    #[test]
    fn a_point_keeps_its_id_when_sent_again_and_differs_by_series_and_time() {
        let normalizers = normalizers();
        let id = |record: &RawRecord| {
            let [row] = rows(&normalizers, record).try_into().expect("one row");
            row.header().event_id
        };
        let drop = |reason: &str| {
            point(
                AGENT_STREAM,
                "scry.agent.dropped_records",
                cumulative(),
                attributes(&[("reason", reason)]),
            )
        };
        let first = drop("too_large");
        let mut resent = drop("too_large");
        resent.block = 2;
        assert_eq!(id(&first), id(&resent));

        let mut other_host = drop("too_large");
        other_host.host = Some(HostId::from_uuid(Uuid::from_u128(8)));
        let mut later = drop("too_large");
        if let RawSignal::Metric(metric) = &mut later.signal {
            metric.time = at(20);
        }
        let mut restarted = drop("too_large");
        if let RawSignal::Metric(metric) = &mut restarted.signal {
            metric.point = MetricPoint::Sum {
                start: at(5),
                temporality: Temporality::Cumulative,
                is_monotonic: true,
            };
        }
        for other in [drop("state_disk_full"), other_host, later, restarted] {
            assert_ne!(id(&first), id(&other));
        }
    }

    proptest! {
        #[test]
        fn mapping_any_point_never_panics(
            name in ".*",
            key in ".*",
            value in ".*",
            number in proptest::num::f64::ANY,
            host_name in ".*",
        ) {
            let mut record = point(
                AGENT_STREAM,
                &name,
                cumulative(),
                attributes(&[(&key, &value)]),
            );
            if let RawSignal::Metric(metric) = &mut record.signal {
                metric.value = PointValue(number);
            }
            // A declared metric, so the point reaches its host's name.
            let mut named = point(
                AGENT_STREAM,
                "scry.agent.state_disk_free_bytes",
                MetricPoint::Gauge,
                BTreeMap::new(),
            );
            named.resource = attributes(&[("host.name", &host_name)]);
            for normalizer in normalizers() {
                let _ = normalizer.map(RowContext::new(&record, 1));
                let _ = normalizer.map(RowContext::new(&named, 1));
            }
        }
    }
}
