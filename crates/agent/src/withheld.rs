//! Leaving out what belongs to a deleted session before anything is scanned or sent, so a file
//! that grows or is read again never brings the session back.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::SystemTime;
use std::{fmt, fs};

use chrono::{DateTime, Utc};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::resource::v1::Resource;
use scry_pipeline::{
    DeletedSessions, DeletionCause, Harness, RawLog, RawMetric, RawRecord, RawSignal, RawSpan,
    envelope, record_text_session,
};
use scry_schema::{ExtId, MetricPoint, PointValue, SessionId, TenantId};
use tracing::error;
use uuid::Uuid;

/// The deleted sessions, with the harnesses that tell whose a record is.
#[derive(Clone, Default)]
pub(crate) struct Withheld {
    deleted: Arc<DeletedSessions>,
    harnesses: Arc<[Arc<dyn Harness>]>,
}

impl fmt::Debug for Withheld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Withheld")
            .field("deleted", &self.deleted)
            .finish_non_exhaustive()
    }
}

impl Withheld {
    pub(crate) fn new(deleted: Arc<DeletedSessions>, harnesses: &[Arc<dyn Harness>]) -> Self {
        Self {
            deleted,
            harnesses: harnesses.into(),
        }
    }

    /// Drops the log records of deleted sessions from `request`, whose resources are stamped.
    /// Blocks on a file's times.
    pub(crate) fn leave_out_logs(&self, request: &mut ExportLogsServiceRequest) {
        for logs in &mut request.resource_logs {
            let Some(mut sender) = self.sender(logs.resource.as_ref()) else {
                continue;
            };
            for scope in &mut logs.scope_logs {
                scope.log_records.retain(|record| {
                    !sender.withholds(RawSignal::Log(RawLog {
                        timestamp: DateTime::UNIX_EPOCH,
                        event_name: record.event_name.clone(),
                        body: record.body.as_ref().and_then(text).unwrap_or_default(),
                        attributes: texts(&record.attributes),
                        trace_id: None,
                        span_id: None,
                    }))
                });
            }
        }
    }

    /// Drops the spans of deleted sessions from `request`, whose resources are stamped.
    pub(crate) fn leave_out_spans(&self, request: &mut ExportTraceServiceRequest) {
        for spans in &mut request.resource_spans {
            let Some(mut sender) = self.sender(spans.resource.as_ref()) else {
                continue;
            };
            for scope in &mut spans.scope_spans {
                scope.spans.retain(|span| {
                    !sender.withholds(RawSignal::Span(Box::new(RawSpan {
                        start: DateTime::UNIX_EPOCH,
                        duration_ns: 0,
                        // A harness reads a span's session from its attributes alone.
                        trace_id: "1".repeat(32).parse().expect("a valid trace id"),
                        span_id: "1".repeat(16).parse().expect("a valid span id"),
                        parent_span_id: None,
                        name: span.name.clone(),
                        status_code: String::new(),
                        attributes: texts(&span.attributes),
                        events: Box::default(),
                    })))
                });
            }
        }
    }

    /// Drops the metric points of deleted sessions from `request`, whose resources are stamped.
    pub(crate) fn leave_out_points(&self, request: &mut ExportMetricsServiceRequest) {
        for metrics in &mut request.resource_metrics {
            let Some(mut sender) = self.sender(metrics.resource.as_ref()) else {
                continue;
            };
            let metrics = metrics
                .scope_metrics
                .iter_mut()
                .flat_map(|scope| &mut scope.metrics);
            for metric in metrics {
                let (name, unit) = (&metric.name, &metric.unit);
                let mut keeps = |attributes: &[KeyValue]| {
                    !sender.withholds(RawSignal::Metric(RawMetric {
                        name: name.clone(),
                        unit: unit.clone(),
                        time: DateTime::UNIX_EPOCH,
                        point: MetricPoint::Gauge,
                        value: PointValue(0.0),
                        attributes: texts(attributes),
                    }))
                };
                match &mut metric.data {
                    Some(Data::Gauge(gauge)) => gauge.data_points.retain(|p| keeps(&p.attributes)),
                    Some(Data::Sum(sum)) => sum.data_points.retain(|p| keeps(&p.attributes)),
                    Some(Data::Histogram(histogram)) => {
                        histogram.data_points.retain(|p| keeps(&p.attributes));
                    }
                    Some(Data::ExponentialHistogram(histogram)) => {
                        histogram.data_points.retain(|p| keeps(&p.attributes));
                    }
                    Some(Data::Summary(summary)) => {
                        summary.data_points.retain(|p| keeps(&p.attributes));
                    }
                    None => {}
                }
            }
        }
    }

    /// The harness whose stream `resource` names. `None` while no session is deleted, which costs
    /// a request nothing, and for a stream no harness writes, such as scry's own or a
    /// connector's.
    fn sender(&self, resource: Option<&Resource>) -> Option<Sender<'_>> {
        if self.deleted.listed().is_empty() {
            return None;
        }
        let resource = texts(&resource?.attributes);
        let stream = resource.get(envelope::STREAM)?.parse().ok()?;
        let harness = self
            .harnesses
            .iter()
            .find(|harness| ExtId::from(&harness.def().kind).writes(&stream))?;
        Some(Sender {
            deleted: &self.deleted,
            harness: &**harness,
            record: RawRecord {
                block: 0,
                offset: 0,
                // No harness reads a session from its tenant, host or version.
                tenant_id: TenantId::from_uuid(Uuid::nil()),
                stream,
                resource,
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
            },
        })
    }
}

/// One resource's sender: its harness, and a record of the resource that each signal it sent
/// fills in turn.
struct Sender<'a> {
    deleted: &'a DeletedSessions,
    harness: &'a dyn Harness,
    record: RawRecord,
}

impl Sender<'_> {
    /// Whether `signal` belongs to a deleted session. An expired one that its harness has written
    /// to since is in use again, so it comes off the list and the signal stays.
    fn withholds(&mut self, signal: RawSignal) -> bool {
        self.record.signal = signal;
        let Some(session) = record_text_session(self.harness, &self.record) else {
            return false;
        };
        let Some(deleted) = self.deleted.listed().get(session).cloned() else {
            return false;
        };
        let is_resumed = match deleted.cause {
            DeletionCause::Asked => false,
            DeletionCause::Expired => was_written_since(&self.record, deleted.deleted_at),
        };
        if is_resumed {
            take_back(self.deleted, session);
        }
        !is_resumed
    }
}

/// Whether `record` shows its session in use after `since`: a hook's or OTel's record always
/// does, a file's line when the file was written later. A database's row doesn't say, since a
/// source reads old rows again after a restore.
fn was_written_since(record: &RawRecord, since: DateTime<Utc>) -> bool {
    let RawSignal::Log(log) = &record.signal else {
        return true;
    };
    match log.attributes.get(envelope::FILE) {
        Some(file) => fs::metadata(file)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified > SystemTime::from(since)),
        None => !log.attributes.contains_key(envelope::CURSOR),
    }
}

fn take_back(deleted: &DeletedSessions, session: SessionId) {
    #[expect(
        clippy::disallowed_methods,
        reason = "the list notes when the session was in use again"
    )]
    let now = DateTime::from(SystemTime::now());
    // The entry stays when the write fails, and the next record of the session tries again.
    if let Err(error) = deleted.take_back(session, now) {
        error!(
            error = &error as &dyn std::error::Error,
            %session,
            "cannot take a session in use again off the list of deleted sessions"
        );
    }
}

/// The text of `value`, which is where a harness's ids sit; `None` for a list, a map or bytes.
fn text(value: &AnyValue) -> Option<String> {
    Some(match value.value.as_ref()? {
        Value::StringValue(text) => text.clone(),
        Value::IntValue(number) => number.to_string(),
        Value::DoubleValue(number) => number.to_string(),
        Value::BoolValue(flag) => flag.to_string(),
        Value::ArrayValue(_)
        | Value::KvlistValue(_)
        | Value::BytesValue(_)
        | Value::StringValueStrindex(_) => return None,
    })
}

fn texts(attributes: &[KeyValue]) -> BTreeMap<String, String> {
    attributes
        .iter()
        .filter_map(|attribute| {
            let text = text(attribute.value.as_ref()?)?;
            Some((attribute.key.clone(), text))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
    use opentelemetry_proto::tonic::metrics::v1::{
        Gauge, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics,
    };
    use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};
    use scry_harness_claude_code::ClaudeCode;
    use scry_pipeline::DeletedSession;
    use scry_sanitizer::Policy;
    use scry_schema::{HarnessKind, Owner};
    use tempfile::tempdir;

    use super::*;
    use crate::envelope::string_attribute;
    use crate::sanitize::Sanitizer;

    const NONE: [&str; 0] = [];

    fn session(native: &str) -> SessionId {
        let native = native.parse().expect("a valid native id");
        SessionId::derive(Owner::Harness(&HarnessKind::ClaudeCode), &[&native])
    }

    /// A list holding Claude Code's session `gone`, deleted at `deleted_at` for `cause`.
    fn list(cause: DeletionCause, deleted_at: SystemTime) -> Arc<DeletedSessions> {
        let list = DeletedSessions::default();
        list.add(DeletedSession {
            session_id: session("gone"),
            harness: HarnessKind::ClaudeCode,
            deleted_at: deleted_at.into(),
            cause,
            keeps_usage: true,
        })
        .expect("adds");
        Arc::new(list)
    }

    fn sanitizer(list: &Arc<DeletedSessions>) -> Sanitizer {
        let harnesses: [Arc<dyn Harness>; 1] = [Arc::new(ClaudeCode::default())];
        Sanitizer::new(Arc::new(Policy::local()))
            .withholding(Withheld::new(Arc::clone(list), &harnesses))
    }

    fn resource(stream: &str) -> Resource {
        Resource {
            attributes: vec![string_attribute(envelope::STREAM, stream)],
            ..Resource::default()
        }
    }

    /// Transcript lines read from `file`.
    fn lines(file: &str, lines: &[&str]) -> ExportLogsServiceRequest {
        ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(resource("claude-code.transcript")),
                scope_logs: vec![ScopeLogs {
                    log_records: lines
                        .iter()
                        .map(|line| LogRecord {
                            body: Some(AnyValue {
                                value: Some(Value::StringValue((*line).to_owned())),
                            }),
                            attributes: vec![string_attribute(envelope::FILE, file)],
                            ..LogRecord::default()
                        })
                        .collect(),
                    ..ScopeLogs::default()
                }],
                ..ResourceLogs::default()
            }],
        }
    }

    /// The bodies of the lines of `request` that `list` lets through.
    async fn sent(list: &Arc<DeletedSessions>, request: ExportLogsServiceRequest) -> Vec<String> {
        sanitizer(list).logs(request).await.request.resource_logs[0].scope_logs[0]
            .log_records
            .iter()
            .filter_map(|record| text(record.body.as_ref()?))
            .collect()
    }

    #[tokio::test]
    async fn a_deleted_sessions_lines_are_left_out_and_its_neighbours_stay() {
        let list = list(DeletionCause::Asked, SystemTime::UNIX_EPOCH);
        let (gone, kept) = (r#"{"sessionId":"gone"}"#, r#"{"sessionId":"kept"}"#);
        // A subagent's line names its parent's session beside its own.
        let subagent = r#"{"sessionId":"gone","agentId":"a1","isSidechain":true}"#;
        let request = lines("/p/other.jsonl", &[gone, kept, subagent, "not JSON"]);
        assert_eq!(sent(&list, request).await, [kept, subagent, "not JSON"]);

        // A summary names no session, so its file does.
        let summary = r#"{"type":"summary","summary":"a title"}"#;
        assert_eq!(sent(&list, lines("/p/gone.jsonl", &[summary])).await, NONE);
        assert_eq!(
            sent(&list, lines("/p/kept.jsonl", &[summary])).await,
            [summary]
        );
    }

    #[tokio::test]
    async fn a_deleted_sessions_spans_and_points_are_left_out() {
        let sanitizer = sanitizer(&list(DeletionCause::Asked, SystemTime::UNIX_EPOCH));
        let sessions = ["gone", "kept"].map(|id| vec![string_attribute("session.id", id)]);
        let traces = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(resource("claude-code.otel")),
                scope_spans: vec![ScopeSpans {
                    spans: sessions
                        .iter()
                        .map(|attributes| Span {
                            attributes: attributes.clone(),
                            ..Span::default()
                        })
                        .collect(),
                    ..ScopeSpans::default()
                }],
                ..ResourceSpans::default()
            }],
        };
        let traces = sanitizer.traces(traces).await.request;
        let spans = &traces.resource_spans[0].scope_spans[0].spans;
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].attributes, sessions[1]);

        let metrics = ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics {
                resource: Some(resource("claude-code.otel")),
                scope_metrics: vec![ScopeMetrics {
                    metrics: vec![Metric {
                        data: Some(Data::Gauge(Gauge {
                            data_points: sessions
                                .iter()
                                .map(|attributes| NumberDataPoint {
                                    attributes: attributes.clone(),
                                    ..NumberDataPoint::default()
                                })
                                .collect(),
                        })),
                        ..Metric::default()
                    }],
                    ..ScopeMetrics::default()
                }],
                ..ResourceMetrics::default()
            }],
        };
        let metrics = sanitizer.metrics(metrics).await.request;
        let Some(Data::Gauge(gauge)) =
            &metrics.resource_metrics[0].scope_metrics[0].metrics[0].data
        else {
            panic!("the gauge stays");
        };
        assert_eq!(gauge.data_points.len(), 1);
        assert_eq!(gauge.data_points[0].attributes, sessions[1]);
    }

    #[tokio::test]
    async fn an_expired_session_comes_back_only_once_its_file_is_written_again() {
        let dir = tempdir().expect("a temporary folder");
        let file = dir.path().join("gone.jsonl");
        let line = r#"{"sessionId":"gone"}"#;
        fs::write(&file, line).expect("writes");
        let written = fs::metadata(&file)
            .and_then(|m| m.modified())
            .expect("reads");
        let file = file.to_str().expect("UTF-8");
        let second = std::time::Duration::from_secs(1);

        // Read again after a restore: nothing was written since it expired.
        let list_after = list(DeletionCause::Expired, written + second);
        assert_eq!(sent(&list_after, lines(file, &[line])).await, NONE);
        assert!(list_after.listed().get(session("gone")).is_some());

        let list_before = list(DeletionCause::Expired, written - second);
        assert_eq!(sent(&list_before, lines(file, &[line])).await, [line]);
        assert!(list_before.listed().is_empty(), "it is off the list");

        // One a person deleted stays deleted however it goes on.
        let asked = list(DeletionCause::Asked, written - second);
        assert_eq!(sent(&asked, lines(file, &[line])).await, NONE);
    }
}
