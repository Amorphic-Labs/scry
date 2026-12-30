//! Raw records for the harness's normalizer tests, how the normalize loop counts them, and the
//! conversation rows it inserts for them after its in-range dedup.

use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use scry_pipeline::{
    FileContext, Harness as _, KindDeclaration, Normalized, Normalizer, RawMetric, RawRecord,
    RawSignal, RawSpan, RecordOutcome, envelope, test_util,
};
use scry_schema::{CoreRow, MetricPoint, NativeId, PointValue, TableRows, Temporality};
use serde_json::Value;

use super::normalizers;
use crate::capture::fixture::{self, log_record};

/// A native id the test names.
pub(crate) fn native(id: &str) -> NativeId {
    id.parse().expect("a valid id")
}

/// A log record on `stream` with `body`, read from byte `offset` of its file.
pub(crate) fn record(stream: &str, body: &str, offset: u64) -> RawRecord {
    log_record(
        stream,
        body,
        &[(envelope::OFFSET, &offset.to_string())],
        received(),
    )
}

/// A span of the OTel stream named `name`, with `attributes`.
pub(crate) fn span(name: &str, attributes: &[(&str, &str)]) -> RawRecord {
    RawRecord {
        signal: RawSignal::Span(Box::new(RawSpan {
            start: received(),
            duration_ns: 1_000_000,
            trace_id: "0af7651916cd43dd8448eb211c80319c"
                .parse()
                .expect("a valid trace id"),
            span_id: "b7ad6b7169203331".parse().expect("a valid span id"),
            parent_span_id: None,
            name: name.to_owned(),
            status_code: "Ok".to_owned(),
            attributes: attributes
                .iter()
                .map(|&(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
            events: Box::new([]),
        })),
        ..log_record(crate::OTEL, "", &[], received())
    }
}

/// A point of OTel metric `name` of `value`, with `attributes`: a delta sum, as 2.1.325 sends
/// every metric, over the minute before [`received`].
pub(crate) fn metric(name: &str, value: f64, attributes: &[(&str, &str)]) -> RawRecord {
    RawRecord {
        signal: RawSignal::Metric(RawMetric {
            name: name.to_owned(),
            unit: String::new(),
            time: received(),
            point: MetricPoint::Sum {
                start: received() - TimeDelta::minutes(1),
                temporality: Temporality::Delta,
                is_monotonic: true,
            },
            value: PointValue(value),
            attributes: attributes
                .iter()
                .map(|&(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
        }),
        ..log_record(crate::OTEL, "", &[], received())
    }
}

/// A point of OTel metric `name` of `value` in session `s-1`, as 2.1.312 sends it: the identity
/// keys every point carries, then `own`, which can replace one, under its exporter's resource.
pub(crate) fn point(name: &str, value: f64, own: &[(&str, &str)]) -> RawRecord {
    let identity = [
        ("user.id", "install-1"),
        ("session.id", "s-1"),
        ("organization.id", "00000000-0000-4000-8000-000000000002"),
        ("user.email", "someone@example.com"),
        ("user.account_uuid", "00000000-0000-4000-8000-000000000001"),
        ("user.account_id", "user_01"),
        ("terminal.type", "xterm-256color"),
    ];
    let attributes: Vec<(&str, &str)> = identity.into_iter().chain(own.iter().copied()).collect();
    RawRecord {
        resource: [
            ("service.name", "claude-code"),
            ("service.version", "2.1.325"),
            ("os.type", "linux"),
            ("os.version", "6.8.0"),
            ("host.arch", "amd64"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect(),
        ..metric(name, value, &attributes)
    }
}

/// A hook record with `body`, the run the capture hook named `run`, received at `at`.
pub(crate) fn hook(body: &str, run: &str, at: DateTime<Utc>) -> RawRecord {
    log_record(crate::HOOK, body, &[(envelope::HOOK_ID, run)], at)
}

/// When the agent read a record, which no row should take as its time.
pub(crate) fn received() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0)
        .single()
        .expect("a valid time")
}

/// Every Claude Code normalizer, as the harness lists them.
pub(crate) fn harness_normalizers() -> Vec<Box<dyn Normalizer>> {
    crate::ClaudeCode::default().normalizers()
}

/// How the loop counts `record`: the one outcome, among every Claude Code normalizer, of the
/// normalizer that counts it.
pub(crate) fn outcome(record: &RawRecord) -> RecordOutcome {
    test_util::outcome(&harness_normalizers(), record)
}

/// The paths of `record`'s extra fields, which the normalizer that counts it keeps.
pub(crate) fn extra_paths(record: &RawRecord) -> Vec<String> {
    harness_normalizers()
        .iter()
        .filter_map(|normalizer| Normalized::new(&**normalizer, record).counted)
        .flat_map(|counted| counted.extra_fields)
        .map(|field| field.path)
        .collect()
}

/// Whether `record` is of a kind its stream declares unmapped: data no normalizer maps yet.
pub(crate) fn is_declared_gap(record: &RawRecord) -> bool {
    let inventory = test_util::inventory_of(&harness_normalizers(), record);
    let declaration = inventory
        .kind_of(record)
        .and_then(|kind| inventory.declaration(&kind).cloned());
    matches!(declaration, Some(KindDeclaration::Unmapped { .. }))
}

/// The name of the rule that skips `record`; `None` when no rule skips it.
pub(crate) fn skip_rule(record: &RawRecord) -> Option<&'static str> {
    match outcome(record) {
        RecordOutcome::Skipped(rule) => Some(rule.name.as_str()),
        RecordOutcome::Mapped
        | RecordOutcome::KnownCopy(_)
        | RecordOutcome::Unmapped
        | RecordOutcome::Malformed
        | RecordOutcome::Oversized => None,
    }
}

/// The rows `records` map to through the conversation normalizers, routed as the loop routes
/// them, after the loop's dedup: the first row per (table, tenant, `event_id`) in record order.
pub(crate) fn rows(records: &[RawRecord]) -> Vec<CoreRow> {
    deduped_rows(&normalizers(), records)
}

/// The rows `records` map to through every Claude Code normalizer, after the loop's dedup.
pub(crate) fn harness_rows(records: &[RawRecord]) -> Vec<CoreRow> {
    deduped_rows(&harness_normalizers(), records)
}

fn deduped_rows(normalizers: &[Box<dyn Normalizer>], records: &[RawRecord]) -> Vec<CoreRow> {
    let mapped = records
        .iter()
        .flat_map(|record| test_util::rows(normalizers, record));
    TableRows::group(mapped)
        .iter()
        .flat_map(|group| group.rows().iter().cloned())
        .collect()
}

/// Transcript records of `lines`, one file, at the byte offsets the lines would sit at, each
/// stamped with the file context the agent keeps as it reads them.
pub(crate) fn transcript(lines: &[String]) -> Vec<RawRecord> {
    let surface = fixture::transcript_surface();
    let mut context = FileContext::default();
    let mut offset = 0;
    lines
        .iter()
        .map(|line| {
            crate::capture::file_context(surface, line.as_bytes(), &mut context);
            let raw = fixture::transcript_record(line, offset, &context);
            offset += u64::try_from(line.len()).expect("a line fits u64") + 1;
            raw
        })
        .collect()
}

/// An OTLP/JSON attribute list of string values.
fn string_attributes(attributes: &Value) -> Vec<(String, String)> {
    attributes
        .as_array()
        .into_iter()
        .flatten()
        .map(|attribute| {
            let value = &attribute["value"]["stringValue"];
            (
                attribute["key"].as_str().expect("a key").to_owned(),
                value.as_str().expect("a string value").to_owned(),
            )
        })
        .collect()
}

/// The OTLP/JSON logs request's records, on the OTel stream, with their attributes and resource.
pub(crate) fn otlp(request: &Value) -> Vec<RawRecord> {
    let records = request["resourceLogs"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|resource| {
            let scopes = resource["scopeLogs"].as_array().into_iter().flatten();
            scopes
                .flat_map(|scope| scope["logRecords"].as_array().into_iter().flatten())
                .map(move |entry| (resource, entry))
        });
    records
        .map(|(resource, entry)| {
            let attributes = string_attributes(&entry["attributes"]);
            let nanos: i64 = entry["timeUnixNano"]
                .as_str()
                .expect("a time")
                .parse()
                .expect("nanoseconds");
            let pairs: Vec<(&str, &str)> = attributes
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();
            RawRecord {
                resource: string_attributes(&resource["resource"]["attributes"])
                    .into_iter()
                    .collect(),
                ..log_record(
                    crate::OTEL,
                    "",
                    &pairs,
                    DateTime::from_timestamp_nanos(nanos),
                )
            }
        })
        .collect()
}
