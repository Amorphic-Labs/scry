//! Raw rows as `read_raw` and a secret purge's find select them, turned into the pipeline's
//! `RawRecord`.
//!
//! A stored map can hold a key twice, as a span does for a field `Span::record` set after its
//! declared value; read into a `BTreeMap`, which serde fills entry by entry in stored order, the
//! key keeps its last value.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use clickhouse::Row;
use clickhouse::serde::chrono::datetime64::nanos;
use scry_pipeline::envelope::{HARNESS_VERSION, HOST, SERVICE_VERSION};
use scry_pipeline::{RawLog, RawMetric, RawRecord, RawSignal, RawSpan, RawSpanEvent};
use scry_schema::{HostId, MetricPoint, PointValue, RawTable, StreamName, Temporality, TenantId};

use crate::server::purge::{RawPlace, RecordText};
use serde::Deserialize;
use uuid::Uuid;

/// The column a raw table keeps a row's time in, for freshness.
#[cfg_attr(
    not(any(test, feature = "test-util")),
    expect(unreachable_pub, reason = "`test_util` re-exports it")
)]
pub const fn time_column(table: RawTable) -> &'static str {
    match table {
        RawTable::Logs | RawTable::Traces => "Timestamp",
        RawTable::MetricsSum
        | RawTable::MetricsGauge
        | RawTable::MetricsHistogram
        | RawTable::MetricsExponentialHistogram
        | RawTable::MetricsSummary => "TimeUnix",
    }
}

/// A raw table's row as read.
pub(crate) trait RawRow: Sized {
    /// The table it is read from.
    const TABLE: RawTable;

    /// The columns under the fields' names; the first five are the envelope [`record`] takes.
    const COLUMNS: &str;

    /// About how many bytes its record takes once read: its text, and a fixed size per record,
    /// map entry and span event. A release that counts more for the same record, `RawRecord`'s
    /// layout included, needs what lowering [`crate::RAW_READ_BUDGET_BYTES`] does.
    fn size_bytes(&self) -> usize;

    /// The record, or its text when it can't be one.
    fn try_into_record(self) -> Result<RawRecord, RecordText>;
}

/// About how many bytes `map` takes: its keys and values, and a fixed size per entry.
fn map_bytes(map: &BTreeMap<String, String>) -> usize {
    map.iter()
        .map(|(key, value)| size_of::<(String, String)>() + key.len() + value.len())
        .sum()
}

/// A `raw_otel_logs` row.
#[derive(Row, Deserialize)]
pub(crate) struct Log {
    block: u64,
    offset: u64,
    #[serde(with = "clickhouse::serde::uuid")]
    tenant_id: Uuid,
    stream: String,
    resource: BTreeMap<String, String>,
    #[serde(with = "nanos")]
    timestamp: DateTime<Utc>,
    event_name: String,
    body: String,
    attributes: BTreeMap<String, String>,
    trace_id: String,
    span_id: String,
}

impl Log {
    /// Its place in its table.
    pub(crate) const fn place(&self) -> RawPlace {
        RawPlace {
            block: self.block,
            offset: self.offset,
        }
    }
}

impl RawRow for Log {
    const TABLE: RawTable = RawTable::Logs;

    const COLUMNS: &str = "_block_number AS block, _block_offset AS offset, \
        tenant_id, stream, ResourceAttributes AS resource, Timestamp AS timestamp, \
        EventName AS event_name, Body AS body, LogAttributes AS attributes, TraceId AS trace_id, \
        SpanId AS span_id";

    fn size_bytes(&self) -> usize {
        size_of::<RawRecord>()
            + self.body.len()
            + self.event_name.len()
            + map_bytes(&self.attributes)
            + map_bytes(&self.resource)
    }

    /// The record, or its text when its stream isn't a valid name.
    fn try_into_record(self) -> Result<RawRecord, RecordText> {
        let Ok(stream) = self.stream.parse() else {
            return Err(RecordText::Log {
                body: self.body,
                attributes: self.attributes,
            });
        };
        let signal = RawSignal::Log(RawLog {
            timestamp: self.timestamp,
            event_name: self.event_name,
            body: self.body,
            attributes: self.attributes,
            trace_id: self.trace_id.parse().ok(),
            span_id: self.span_id.parse().ok(),
        });
        Ok(record(
            self.block,
            self.offset,
            self.tenant_id,
            stream,
            self.resource,
            signal,
        ))
    }
}

/// A `raw_otel_traces` row.
#[derive(Row, Deserialize)]
#[expect(
    clippy::struct_field_names,
    reason = "the fields are the columns' aliases"
)]
pub(crate) struct Span {
    block: u64,
    offset: u64,
    #[serde(with = "clickhouse::serde::uuid")]
    tenant_id: Uuid,
    stream: String,
    resource: BTreeMap<String, String>,
    #[serde(with = "nanos")]
    start: DateTime<Utc>,
    duration_ns: u64,
    trace_id: String,
    span_id: String,
    parent_span_id: String,
    name: String,
    status_code: String,
    attributes: BTreeMap<String, String>,
    event_times_ns: Vec<i64>,
    event_names: Vec<String>,
    event_attributes: Vec<BTreeMap<String, String>>,
}

impl Span {
    /// Its place in its table.
    pub(crate) const fn place(&self) -> RawPlace {
        RawPlace {
            block: self.block,
            offset: self.offset,
        }
    }
}

impl RawRow for Span {
    const TABLE: RawTable = RawTable::Traces;

    const COLUMNS: &str = "_block_number AS block, _block_offset AS offset, \
        tenant_id, stream, ResourceAttributes AS resource, Timestamp AS start, \
        Duration AS duration_ns, TraceId AS trace_id, SpanId AS span_id, \
        ParentSpanId AS parent_span_id, SpanName AS name, StatusCode AS status_code, \
        SpanAttributes AS attributes, \
        arrayMap(t -> toUnixTimestamp64Nano(t), `Events.Timestamp`) AS event_times_ns, \
        `Events.Name` AS event_names, `Events.Attributes` AS event_attributes";

    fn size_bytes(&self) -> usize {
        size_of::<RawRecord>()
            + size_of::<RawSpan>()
            + self.name.len()
            + self.status_code.len()
            + map_bytes(&self.attributes)
            + map_bytes(&self.resource)
            + self.event_times_ns.len() * size_of::<RawSpanEvent>()
            + self.event_names.iter().map(String::len).sum::<usize>()
            + self.event_attributes.iter().map(map_bytes).sum::<usize>()
    }

    /// The record, or its text when its stream isn't a valid name or its trace or span id is
    /// malformed.
    fn try_into_record(self) -> Result<RawRecord, RecordText> {
        let (Ok(stream), Ok(trace_id), Ok(span_id)) = (
            self.stream.parse(),
            self.trace_id.parse(),
            self.span_id.parse(),
        ) else {
            return Err(RecordText::Span {
                attributes: self.attributes,
                events: self.event_attributes,
            });
        };
        let events = self
            .event_times_ns
            .into_iter()
            .zip(self.event_names)
            .zip(self.event_attributes)
            .map(|((time_ns, name), attributes)| RawSpanEvent {
                timestamp: DateTime::from_timestamp_nanos(time_ns),
                name,
                attributes,
            })
            .collect();
        let signal = RawSignal::Span(Box::new(RawSpan {
            start: self.start,
            duration_ns: self.duration_ns,
            trace_id,
            span_id,
            parent_span_id: self.parent_span_id.parse().ok(),
            name: self.name,
            status_code: self.status_code,
            attributes: self.attributes,
            events,
        }));
        Ok(record(
            self.block,
            self.offset,
            self.tenant_id,
            stream,
            self.resource,
            signal,
        ))
    }
}

/// A `raw_otel_metrics_gauge` row.
#[derive(Row, Deserialize)]
pub(crate) struct Gauge {
    block: u64,
    offset: u64,
    #[serde(with = "clickhouse::serde::uuid")]
    tenant_id: Uuid,
    stream: String,
    resource: BTreeMap<String, String>,
    name: String,
    unit: String,
    #[serde(with = "nanos")]
    time: DateTime<Utc>,
    value: f64,
    attributes: BTreeMap<String, String>,
}

impl RawRow for Gauge {
    const TABLE: RawTable = RawTable::MetricsGauge;

    const COLUMNS: &str = "_block_number AS block, _block_offset AS offset, tenant_id, stream, \
        ResourceAttributes AS resource, MetricName AS name, MetricUnit AS unit, \
        TimeUnix AS time, Value AS value, Attributes AS attributes";

    fn size_bytes(&self) -> usize {
        metric_bytes(&self.name, &self.unit, &self.attributes, &self.resource)
    }

    /// The record, or its attributes when its stream isn't a valid name.
    fn try_into_record(self) -> Result<RawRecord, RecordText> {
        let Ok(stream) = self.stream.parse() else {
            return Err(metric_text(self.attributes));
        };
        let signal = RawSignal::Metric(RawMetric {
            name: self.name,
            unit: self.unit,
            time: self.time,
            point: MetricPoint::Gauge,
            value: PointValue(self.value),
            attributes: self.attributes,
        });
        Ok(record(
            self.block,
            self.offset,
            self.tenant_id,
            stream,
            self.resource,
            signal,
        ))
    }
}

/// A `raw_otel_metrics_sum` row.
#[derive(Row, Deserialize)]
pub(crate) struct Sum {
    block: u64,
    offset: u64,
    #[serde(with = "clickhouse::serde::uuid")]
    tenant_id: Uuid,
    stream: String,
    resource: BTreeMap<String, String>,
    name: String,
    unit: String,
    #[serde(with = "nanos")]
    time: DateTime<Utc>,
    value: f64,
    attributes: BTreeMap<String, String>,
    #[serde(with = "nanos")]
    start: DateTime<Utc>,
    temporality: i32,
    is_monotonic: bool,
}

impl RawRow for Sum {
    const TABLE: RawTable = RawTable::MetricsSum;

    const COLUMNS: &str = "_block_number AS block, _block_offset AS offset, tenant_id, stream, \
        ResourceAttributes AS resource, MetricName AS name, MetricUnit AS unit, \
        TimeUnix AS time, Value AS value, Attributes AS attributes, StartTimeUnix AS start, \
        AggregationTemporality AS temporality, IsMonotonic AS is_monotonic";

    fn size_bytes(&self) -> usize {
        metric_bytes(&self.name, &self.unit, &self.attributes, &self.resource)
    }

    /// The record, or its attributes when its stream isn't a valid name or its temporality is
    /// neither delta nor cumulative.
    fn try_into_record(self) -> Result<RawRecord, RecordText> {
        let (Some(temporality), Ok(stream)) = (temporality(self.temporality), self.stream.parse())
        else {
            return Err(metric_text(self.attributes));
        };
        let signal = RawSignal::Metric(RawMetric {
            name: self.name,
            unit: self.unit,
            time: self.time,
            point: MetricPoint::Sum {
                start: self.start,
                temporality,
                is_monotonic: self.is_monotonic,
            },
            value: PointValue(self.value),
            attributes: self.attributes,
        });
        Ok(record(
            self.block,
            self.offset,
            self.tenant_id,
            stream,
            self.resource,
            signal,
        ))
    }
}

/// A `raw_otel_metrics_histogram` row.
pub(crate) type Histogram = AnyHistogram<false>;

/// A `raw_otel_metrics_exponential_histogram` row.
pub(crate) type ExponentialHistogram = AnyHistogram<true>;

/// A histogram table's row: its count and sum, without its buckets, bounds, minimum, maximum and
/// exemplars, which nothing reads yet. The table stores a sum the point didn't send as 0 and has
/// no column that tells it from a sum of 0, so it reads as 0.
#[derive(Row, Deserialize)]
pub(crate) struct AnyHistogram<const IS_EXPONENTIAL: bool> {
    block: u64,
    offset: u64,
    #[serde(with = "clickhouse::serde::uuid")]
    tenant_id: Uuid,
    stream: String,
    resource: BTreeMap<String, String>,
    name: String,
    unit: String,
    #[serde(with = "nanos")]
    time: DateTime<Utc>,
    count: u64,
    sum: f64,
    attributes: BTreeMap<String, String>,
    #[serde(with = "nanos")]
    start: DateTime<Utc>,
    temporality: i32,
}

impl<const IS_EXPONENTIAL: bool> RawRow for AnyHistogram<IS_EXPONENTIAL> {
    const TABLE: RawTable = if IS_EXPONENTIAL {
        RawTable::MetricsExponentialHistogram
    } else {
        RawTable::MetricsHistogram
    };

    const COLUMNS: &str = "_block_number AS block, _block_offset AS offset, tenant_id, stream, \
        ResourceAttributes AS resource, MetricName AS name, MetricUnit AS unit, \
        TimeUnix AS time, Count AS count, Sum AS sum, Attributes AS attributes, \
        StartTimeUnix AS start, AggregationTemporality AS temporality";

    fn size_bytes(&self) -> usize {
        metric_bytes(&self.name, &self.unit, &self.attributes, &self.resource)
    }

    /// The record, or its attributes when its stream isn't a valid name or its temporality is
    /// neither delta nor cumulative.
    fn try_into_record(self) -> Result<RawRecord, RecordText> {
        let (Some(temporality), Ok(stream)) = (temporality(self.temporality), self.stream.parse())
        else {
            return Err(metric_text(self.attributes));
        };
        let (start, count) = (self.start, self.count);
        let point = if IS_EXPONENTIAL {
            MetricPoint::ExponentialHistogram {
                start,
                temporality,
                count,
            }
        } else {
            MetricPoint::Histogram {
                start,
                temporality,
                count,
            }
        };
        let signal = RawSignal::Metric(RawMetric {
            name: self.name,
            unit: self.unit,
            time: self.time,
            point,
            value: PointValue(self.sum),
            attributes: self.attributes,
        });
        Ok(record(
            self.block,
            self.offset,
            self.tenant_id,
            stream,
            self.resource,
            signal,
        ))
    }
}

/// OTLP's `AggregationTemporality`: 1 is delta and 2 cumulative; `None` for 0, unspecified, which
/// a sum or histogram never sends.
const fn temporality(code: i32) -> Option<Temporality> {
    match code {
        1 => Some(Temporality::Delta),
        2 => Some(Temporality::Cumulative),
        _ => None,
    }
}

/// About how many bytes a metric point's record takes once read.
fn metric_bytes(
    name: &str,
    unit: &str,
    attributes: &BTreeMap<String, String>,
    resource: &BTreeMap<String, String>,
) -> usize {
    size_of::<RawRecord>() + name.len() + unit.len() + map_bytes(attributes) + map_bytes(resource)
}

/// A metric point's text: its attributes.
const fn metric_text(attributes: BTreeMap<String, String>) -> RecordText {
    RecordText::Metric { attributes }
}

/// A record with its envelope parsed: its harness version is the agent's stamp, else the OTel
/// `service.version` the harness sent; a malformed host or harness version reads as `None`.
fn record(
    block: u64,
    offset: u64,
    tenant_id: Uuid,
    stream: StreamName,
    resource: BTreeMap<String, String>,
    signal: RawSignal,
) -> RawRecord {
    let host = resource
        .get(HOST)
        .and_then(|host| Uuid::parse_str(host).ok())
        .map(HostId::from_uuid);
    let harness_version = resource
        .get(HARNESS_VERSION)
        .or_else(|| resource.get(SERVICE_VERSION))
        .and_then(|v| v.parse().ok());
    RawRecord {
        block,
        offset,
        tenant_id: TenantId::from_uuid(tenant_id),
        stream,
        resource,
        host,
        harness_version,
        signal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(attributes: &[(&str, &str)]) -> Option<String> {
        let resource = attributes
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        let stream = "claude-code.otel".parse().expect("a valid stream");
        let signal = RawSignal::Log(RawLog {
            timestamp: DateTime::UNIX_EPOCH,
            event_name: String::new(),
            body: String::new(),
            attributes: BTreeMap::new(),
            trace_id: None,
            span_id: None,
        });
        record(1, 0, Uuid::nil(), stream, resource, signal)
            .harness_version
            .map(|version| version.as_str().to_owned())
    }

    #[test]
    fn a_record_takes_the_agents_version_else_the_one_its_harness_sent() {
        assert_eq!(
            version(&[(HARNESS_VERSION, "2.1.312"), (SERVICE_VERSION, "2.1.1")]).as_deref(),
            Some("2.1.312")
        );
        assert_eq!(
            version(&[(SERVICE_VERSION, "2.1.1")]).as_deref(),
            Some("2.1.1")
        );
        // scry's own agent and server state the commit they were built from.
        assert_eq!(
            version(&[(SERVICE_VERSION, "0123abc-dirty")]).as_deref(),
            Some("0123abc-dirty")
        );
        assert_eq!(version(&[]), None);
    }
}
