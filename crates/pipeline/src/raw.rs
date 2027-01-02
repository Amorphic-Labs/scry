//! Raw records as a normalizer reads them from the raw tables.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, TimeDelta, Utc};
use scry_sanitizer::{RecordSecrets, TaggedText};
use scry_schema::{
    CoreRow, EventId, HarnessVersion, HostId, MetricPoint, PointValue, RawRef, RawTable,
    RecordDigest, SessionId, SpanId, StreamName, TenantId, TraceId,
};

use crate::{StreamInventory, envelope, repaired_line};

/// One raw row, located by its table (from its signal), block number and block offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawRecord {
    /// The row's `_block_number`.
    pub block: u64,
    /// The row's `_block_offset`.
    pub offset: u64,
    /// The tenant, from the materialized `tenant_id` column.
    pub tenant_id: TenantId,
    /// The stream, from the materialized `stream` column.
    pub stream: StreamName,
    /// The resource attributes, envelope included.
    pub resource: BTreeMap<String, String>,
    /// The capturing host, parsed from `scry.host` where the record is read; `None` when
    /// absent or not a UUID.
    pub host: Option<HostId>,
    /// The harness version, parsed from `scry.harness_version`, else from OTel's
    /// `service.version`, where the record is read; `None` when absent or empty.
    pub harness_version: Option<HarnessVersion>,
    /// The signal-specific columns.
    pub signal: RawSignal,
}

impl RawRecord {
    /// Where the row is: its signal's table, block number and block offset.
    pub const fn raw_ref(&self) -> RawRef {
        RawRef {
            table: self.signal.table(),
            block: self.block,
            offset: self.offset,
        }
    }

    /// A file line's byte offset in its file (`scry.offset`); `None` for a record that isn't a
    /// log with a valid offset.
    pub fn file_offset(&self) -> Option<u64> {
        let RawSignal::Log(log) = &self.signal else {
            return None;
        };
        log.attributes.get(envelope::OFFSET)?.parse().ok()
    }

    /// File identity scoped to the capturing host, and to the reading of a file written anew, whose
    /// offsets count from its start again. Older sources have only the path.
    /// A hash lets retained counts keep the order without retaining the path.
    pub fn file_position(&self, holder: SessionId) -> Option<(EventId, u64)> {
        let RawSignal::Log(log) = &self.signal else {
            return None;
        };
        let (kind, file) = [envelope::FILE_ID, envelope::FILE]
            .into_iter()
            .find_map(|key| Some((key, log.attributes.get(key)?.as_str())))?;
        let host = self.host.map_or_default(|id| id.to_string());
        let digest = RecordDigest::new(
            [host.as_str(), kind, file]
                .into_iter()
                .chain(self.reading()),
        );
        let id = EventId::for_call_copy(&self.stream, holder, None, None, &digest, 0, 0);
        Some((id, self.file_offset()?))
    }

    /// When it happened, as its raw table keeps it: a log's `Timestamp`, which for a wrapped record is
    /// when the agent read it, a span's start or a metric point's time.
    pub fn time(&self) -> DateTime<Utc> {
        match &self.signal {
            RawSignal::Log(log) => log.timestamp,
            RawSignal::Span(span) => span.start,
            RawSignal::Metric(metric) => metric.time,
        }
    }

    pub(crate) fn preceding_time(&self) -> Option<DateTime<Utc>> {
        let (harness, _) = self.stream.as_str().split_once('.')?;
        let (_, text) = self
            .resource
            .iter()
            .find(|(key, _)| key.strip_suffix(".preceding_time") == Some(harness))?;
        text.parse()
            .ok()
            .filter(|t: &DateTime<Utc>| t.timestamp_nanos_opt().is_some())
    }

    /// A file line as normalizers read it, with bad bytes repaired ([`repaired_line`]) and
    /// the preceding time filled in when the line has none. The stored record stays intact.
    pub fn readable(&self) -> Cow<'_, Self> {
        let RawSignal::Log(log) = &self.signal else {
            return Cow::Borrowed(self);
        };
        if self.file_offset().is_none() {
            return Cow::Borrowed(self);
        }
        // The agent sends a line that isn't UTF-8 as bytes, which the collector stores as base64,
        // where no line's `{` can stand.
        let bytes = (!log.body.starts_with('{'))
            .then(|| STANDARD.decode(&log.body).ok())
            .flatten()
            .filter(|bytes| str::from_utf8(bytes).is_err());
        let mut body = match bytes {
            Some(bytes) => Cow::Owned(repaired_line(&bytes).into_owned()),
            None => repaired_line(log.body.as_bytes()),
        };
        let timestamp = if let Some(at) = self.preceding_time()
            && let Ok(fields) =
                serde_json::from_str::<BTreeMap<String, Option<serde::de::IgnoredAny>>>(&body)
            && !fields.contains_key("timestamp")
            && let Some(end) = body.rfind('}')
        {
            // Append so the byte offsets of tagged secrets still name the same text.
            let comma = if fields.is_empty() { "" } else { "," };
            body.to_mut()
                .insert_str(end, &format!(r#"{comma}"timestamp":"{}""#, at.to_rfc3339()));
            at
        } else {
            log.timestamp
        };
        let Cow::Owned(body) = body else {
            return Cow::Borrowed(self);
        };
        // Cloning either the record or the log here would copy the entire damaged line again.
        Cow::Owned(Self {
            block: self.block,
            offset: self.offset,
            tenant_id: self.tenant_id,
            stream: self.stream.clone(),
            resource: self.resource.clone(),
            host: self.host,
            harness_version: self.harness_version.clone(),
            signal: RawSignal::Log(RawLog {
                timestamp,
                event_name: log.event_name.clone(),
                body,
                attributes: log.attributes.clone(),
                trace_id: log.trace_id.clone(),
                span_id: log.span_id.clone(),
            }),
        })
    }

    /// Masks in `rows`' content and labels each copy of a value the `scry.secret.*` tags of the
    /// record or of its resource name, so no content row holds a tagged value outside its `secrets`
    /// column and no title, branch, hook command or artifact address holds one at all.
    pub fn mask_secrets_in(&self, rows: &mut [CoreRow]) {
        if rows.is_empty() {
            return;
        }
        let mut tagged: Vec<TaggedText<'_>> = match &self.signal {
            RawSignal::Log(log) => TaggedText::in_log(&log.attributes, &log.body).collect(),
            RawSignal::Span(span) => TaggedText::in_attributes(&span.attributes)
                .chain(
                    span.events
                        .iter()
                        .flat_map(|event| TaggedText::in_attributes(&event.attributes)),
                )
                .collect(),
            // The sanitizer tags no metric point, since a new attribute would change the point's
            // series, but a sender may; a tag is read where the purge reads it.
            RawSignal::Metric(metric) => TaggedText::in_attributes(&metric.attributes).collect(),
        };
        tagged.extend(TaggedText::in_attributes(&self.resource));
        if tagged.is_empty() {
            return;
        }
        if !rows.iter_mut().any(|row| {
            matches!(row, CoreRow::CallCopy(_))
                || row.content_mut().is_some()
                || row.labels_mut().next().is_some()
                || row.label_attributes_mut().next().is_some()
        }) {
            return;
        }
        let Some(secrets) = RecordSecrets::new(tagged) else {
            return;
        };
        for row in rows {
            // A masked identifier cannot be priced. Keep the reading without it.
            if let CoreRow::CallCopy(copy) = row {
                let keep = |text: &str| !secrets.would_mask(text);
                copy.model = copy.model.take().filter(|id| keep(id.as_str()));
                copy.service_tier = copy.service_tier.take().filter(|id| keep(id.as_str()));
                copy.region = copy.region.take().filter(|id| keep(id.as_str()));
                let version = &mut copy.header.harness_version;
                *version = version.take().filter(|id| keep(id.as_str()));
                continue;
            }
            row.labels_mut().for_each(|label| secrets.mask_label(label));
            row.label_attributes_mut()
                .for_each(|label| secrets.mask_label(label));
            if let Some(content) = row.content_mut() {
                secrets.mask(content);
            }
        }
    }

    /// The person whose data the record is, as its sender named it in the resource's
    /// [`envelope::PERSON`]; `None` when it names none.
    pub fn person(&self) -> Option<&str> {
        self.resource.get(envelope::PERSON).map(String::as_str)
    }
}

/// The columns one raw table adds to a record. Summary points arrive with the first harness that
/// sends them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RawSignal {
    /// A `raw_otel_logs` row.
    Log(RawLog),
    /// A `raw_otel_traces` row.
    Span(Box<RawSpan>),
    /// A `raw_otel_metrics_gauge`, `raw_otel_metrics_sum`, `raw_otel_metrics_histogram` or
    /// `raw_otel_metrics_exponential_histogram` row.
    Metric(RawMetric),
}

impl RawSignal {
    /// The raw table rows of this signal live in.
    pub const fn table(&self) -> RawTable {
        match self {
            Self::Log(_) => RawTable::Logs,
            Self::Span(_) => RawTable::Traces,
            Self::Metric(metric) => match metric.point {
                MetricPoint::Gauge => RawTable::MetricsGauge,
                MetricPoint::Sum { .. } => RawTable::MetricsSum,
                MetricPoint::Histogram { .. } => RawTable::MetricsHistogram,
                MetricPoint::ExponentialHistogram { .. } => RawTable::MetricsExponentialHistogram,
            },
        }
    }
}

/// A log record: an OTel event, or a wrapped transcript line, hook payload or database row
/// whose body is the original bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawLog {
    /// `Timestamp`: the record's time, or the agent's read time for a wrapped record.
    pub timestamp: DateTime<Utc>,
    /// `EventName`; empty for wrapped records.
    pub event_name: String,
    /// `Body`.
    pub body: String,
    /// `LogAttributes`.
    pub attributes: BTreeMap<String, String>,
    /// `TraceId`, when set.
    pub trace_id: Option<TraceId>,
    /// `SpanId`, when set.
    pub span_id: Option<SpanId>,
}

/// A span.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawSpan {
    /// `Timestamp`: when the span started.
    pub start: DateTime<Utc>,
    /// `Duration`, in nanoseconds.
    pub duration_ns: u64,
    /// `TraceId`.
    pub trace_id: TraceId,
    /// `SpanId`.
    pub span_id: SpanId,
    /// `ParentSpanId`, when set.
    pub parent_span_id: Option<SpanId>,
    /// `SpanName`.
    pub name: String,
    /// `StatusCode`.
    pub status_code: String,
    /// `SpanAttributes`. A key the span holds twice keeps its last value: tracing exports a field
    /// that `Span::record` sets after the value the span declared for it.
    pub attributes: BTreeMap<String, String>,
    /// `Events`.
    pub events: Box<[RawSpanEvent]>,
}

impl RawSpan {
    /// When the span ended, its start plus its duration; `None` when the duration passes an
    /// `i64` of nanoseconds (about 292 years) or the end passes what chrono holds.
    pub fn end(&self) -> Option<DateTime<Utc>> {
        let duration = TimeDelta::nanoseconds(i64::try_from(self.duration_ns).ok()?);
        self.start.checked_add_signed(duration)
    }
}

/// One point of an OTel gauge, sum or histogram metric.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawMetric {
    /// `MetricName`.
    pub name: String,
    /// `MetricUnit`; empty when the metric names none.
    pub unit: String,
    /// `TimeUnix`: when the point was read.
    pub time: DateTime<Utc>,
    /// Whether the point is a gauge's reading, a sum's total or a histogram's samples.
    pub point: MetricPoint,
    /// `Value`, or a histogram's `Sum`, which is 0 when the point sent none.
    pub value: PointValue,
    /// `Attributes`.
    pub attributes: BTreeMap<String, String>,
}

/// Whether `name` is the name `tracing` gives an event or span event its code names none for,
/// `event <file>:<line>`, which changes with every release that moves the line.
pub fn is_tracing_default_name(name: &str) -> bool {
    name.strip_prefix("event ")
        .and_then(|place| place.rsplit_once(':'))
        .is_some_and(|(file, line)| {
            !file.is_empty() && !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit())
        })
}

/// One event inside a span.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawSpanEvent {
    /// When it happened.
    pub timestamp: DateTime<Utc>,
    /// Its name.
    pub name: String,
    /// Its attributes.
    pub attributes: BTreeMap<String, String>,
}

/// One stream in one raw table that a normalizer reads: the stream's inventory of record kinds,
/// which names the table and stream and says which of its records the normalizer reads and
/// counts.
#[derive(Clone, Debug)]
pub struct RawInput {
    /// The stream's inventory, shared by every normalizer that reads the stream.
    pub inventory: Arc<StreamInventory>,
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    /// A log record whose resource holds `resource`.
    fn record(resource: &[(&str, &str)]) -> RawRecord {
        RawRecord {
            block: 1,
            offset: 0,
            tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
            stream: "test.lines".parse().expect("a valid stream"),
            resource: resource
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            host: None,
            harness_version: None,
            signal: RawSignal::Log(RawLog {
                timestamp: DateTime::UNIX_EPOCH,
                event_name: String::new(),
                body: String::new(),
                attributes: BTreeMap::new(),
                trace_id: None,
                span_id: None,
            }),
        }
    }

    /// A line of a file with the stored body `body`.
    fn file_line(body: &str) -> RawRecord {
        let mut line = record(&[]);
        if let RawSignal::Log(log) = &mut line.signal {
            log.body = body.to_owned();
            log.attributes = BTreeMap::from([(envelope::OFFSET.to_owned(), "7".to_owned())]);
        }
        line
    }

    #[test]
    fn a_file_position_follows_the_identity_on_its_host_before_the_path() {
        let position = |host, path: &str, id: Option<&str>| {
            let mut raw = file_line("{}");
            raw.host = Some(HostId::from_uuid(Uuid::from_u128(host)));
            let RawSignal::Log(log) = &mut raw.signal else {
                unreachable!()
            };
            log.attributes.insert(envelope::FILE.into(), path.into());
            if let Some(id) = id {
                log.attributes.insert(envelope::FILE_ID.into(), id.into());
            }
            raw.file_position(SessionId::from_bytes([1; 16]))
                .expect("a position")
        };
        let first = position(1, "old", Some("file"));
        assert_eq!(first.1, 7);
        assert_eq!(first, position(1, "moved", Some("file")));
        assert_ne!(first, position(2, "old", Some("file")));
        assert_ne!(first, position(1, "old", Some("other")));
        assert_ne!(first, position(1, "file", None));
        assert_ne!(position(1, "old", None), position(1, "moved", None));

        // A file written anew counts its offsets from its start again.
        let mut anew = file_line("{}");
        let RawSignal::Log(log) = &mut anew.signal else {
            unreachable!()
        };
        log.attributes
            .insert(envelope::FILE_ID.into(), "file".into());
        let of = |raw: &RawRecord| raw.file_position(SessionId::from_bytes([1; 16]));
        let before = of(&anew);
        let RawSignal::Log(log) = &mut anew.signal else {
            unreachable!()
        };
        log.attributes
            .insert(envelope::READING.into(), "anew".into());
        assert_ne!(before, of(&anew));
    }

    fn body(record: &RawRecord) -> &str {
        match &record.signal {
            RawSignal::Log(log) => &log.body,
            RawSignal::Span(_) | RawSignal::Metric(_) => panic!("a log"),
        }
    }

    #[test]
    fn a_line_json_refuses_is_read_with_the_rest_of_it_in_place() {
        let stored = STANDARD.encode(b"{\"text\":\"Jos\xe9\"}");
        assert_eq!(
            body(&file_line(&stored).readable()),
            r#"{"text":"Jos?"}"#,
            "a line that isn't UTF-8, stored as base64"
        );
        assert_eq!(
            body(&file_line(r#"{"text":"\ud83d"}"#).readable()),
            r#"{"text":"\ufffd"}"#
        );
        for line in [r#"{"text":"fine"}"#, "not json", "", "AAAA"] {
            assert!(
                matches!(file_line(line).readable(), Cow::Borrowed(_)),
                "{line}"
            );
        }
    }

    #[test]
    fn a_record_of_no_file_is_read_as_it_is() {
        // Its text is base64 of bytes that aren't UTF-8 by chance.
        let mut event = file_line("test");
        if let RawSignal::Log(log) = &mut event.signal {
            log.attributes.clear();
        }
        assert!(matches!(event.readable(), Cow::Borrowed(_)));
    }

    #[test]
    fn a_records_person_is_the_one_its_resource_names() {
        let named = record(&[(envelope::PERSON, "person-1"), ("service.name", "test")]);
        assert_eq!(named.person(), Some("person-1"));
        assert_eq!(record(&[("service.name", "test")]).person(), None);
    }
}
