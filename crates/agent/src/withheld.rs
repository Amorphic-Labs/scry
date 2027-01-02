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
    Connector, DeletedSessions, DeletionCause, Harness, Normalizer, RawLog, RawMetric, RawRecord,
    RawSignal, RawSpan, envelope, record_rows, record_text_session,
};
use scry_schema::{CoreRow, ExtId, MetricPoint, PointValue, SessionId, TenantId};
use tracing::error;
use uuid::Uuid;

/// The deleted sessions, with the harnesses and connectors that tell whose a record is.
#[derive(Clone, Default)]
pub(crate) struct Withheld {
    deleted: Arc<DeletedSessions>,
    harnesses: Arc<[Arc<dyn Harness>]>,
    connectors: Arc<[Arc<dyn Connector>]>,
}

impl fmt::Debug for Withheld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Withheld")
            .field("deleted", &self.deleted)
            .finish_non_exhaustive()
    }
}

impl Withheld {
    pub(crate) fn new(
        deleted: Arc<DeletedSessions>,
        harnesses: &[Arc<dyn Harness>],
        connectors: &[Arc<dyn Connector>],
    ) -> Self {
        Self {
            deleted,
            harnesses: harnesses.into(),
            connectors: connectors.into(),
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
                        timestamp: DateTime::from_timestamp_nanos(
                            record
                                .observed_time_unix_nano
                                .try_into()
                                .unwrap_or_default(),
                        ),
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

    /// Who writes the stream `resource` names. `None` while no session is deleted, which costs a
    /// request nothing, and for a stream no harness or connector writes.
    fn sender(&self, resource: Option<&Resource>) -> Option<Sender<'_>> {
        if self.deleted.listed().is_empty() {
            return None;
        }
        let resource = texts(&resource?.attributes);
        let stream = resource.get(envelope::STREAM)?.parse().ok()?;
        let harness = self
            .harnesses
            .iter()
            .find(|harness| ExtId::from(&harness.def().kind).writes(&stream));
        let writer = match harness {
            Some(harness) => Writer::Harness(&**harness),
            None => Writer::Connector(
                self.connectors
                    .iter()
                    .find(|connector| connector.id().writes(&stream))?
                    .normalizers(),
            ),
        };
        Some(Sender {
            deleted: &self.deleted,
            writer,
            record: RawRecord {
                block: 0,
                offset: 0,
                // None of them reads a session from its tenant, host or version.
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

/// What wrote a resource's stream, which says whose its records are.
enum Writer<'a> {
    /// A harness, by its ids.
    Harness(&'a dyn Harness),
    /// A connector, by the sessions of the rows its normalizers make.
    Connector(Vec<Box<dyn Normalizer>>),
}

/// One resource's sender: its writer, and a record of the resource that each signal it sent
/// fills in turn.
struct Sender<'a> {
    deleted: &'a DeletedSessions,
    writer: Writer<'a>,
    record: RawRecord,
}

impl Sender<'_> {
    /// Whether `signal` belongs to deleted sessions alone. An expired one that its harness has
    /// written to since is in use again, so it comes off the list and the signal stays; a
    /// connector's record says nothing of its session's use.
    fn withholds(&mut self, signal: RawSignal) -> bool {
        self.record.signal = signal;
        let harness = match &self.writer {
            Writer::Harness(harness) => *harness,
            Writer::Connector(normalizers) => {
                let rows = rows_of(normalizers, &self.record);
                let listed = self.deleted.listed();
                let mut sessions = rows.iter().filter_map(CoreRow::session_id).peekable();
                return sessions.peek().is_some()
                    && sessions.all(|session| listed.get(session).is_some());
            }
        };
        // A fork's file can name a different session as the requester.
        let owner = record_text_session(harness, &self.record);
        let holder = harness.call_holder(&self.record);
        [owner, holder].into_iter().flatten().any(|session| {
            let Some(deleted) = self.deleted.listed().get(session).cloned() else {
                return false;
            };
            let is_resumed = match deleted.cause {
                DeletionCause::Asked => false,
                DeletionCause::Expired => {
                    was_written_since(harness, &self.record, deleted.deleted_at)
                }
            };
            !is_resumed || !take_back(self.deleted, session)
        })
    }
}

/// Whether `record` shows use after expiry. A queued hook can predate expiry, as can a file
/// or a database row read again after a restore.
fn was_written_since(harness: &dyn Harness, record: &RawRecord, since: DateTime<Utc>) -> bool {
    let RawSignal::Log(log) = &record.signal else {
        return true;
    };
    if log.attributes.contains_key(envelope::HOOK_ID) {
        return log.timestamp > since;
    }
    if let Some(file) = log.attributes.get(envelope::FILE) {
        return fs::metadata(file)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified > SystemTime::from(since));
    }
    !log.attributes.contains_key(envelope::CURSOR)
        || rows_of(&harness.normalizers(), record)
            .iter()
            .any(|row| row.header().ts > since)
}

fn rows_of(normalizers: &[Box<dyn Normalizer>], record: &RawRecord) -> Vec<CoreRow> {
    record_rows(normalizers.iter().map(|normalizer| &**normalizer), record)
}

fn take_back(deleted: &DeletedSessions, session: SessionId) -> bool {
    #[expect(
        clippy::disallowed_methods,
        reason = "the list notes when the session was in use again"
    )]
    let now = DateTime::from(SystemTime::now());
    // The entry stays when the write fails, and the next record of the session tries again.
    if let Err(error) = deleted.resume_expired(session, now) {
        error!(
            error = &error as &dyn std::error::Error,
            %session,
            "cannot take a session in use again off the list of deleted sessions"
        );
        return false;
    }
    deleted.listed().get(session).is_none()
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
    use scry_connector_t3code::T3Code;
    use scry_harness_claude_code::ClaudeCode;
    use scry_harness_grok_build::GrokBuild;
    use scry_pipeline::DeletedSession;
    use scry_sanitizer::Policy;
    use scry_schema::{HarnessKind, Owner};
    use tempfile::tempdir;

    use super::*;
    use crate::envelope::string_attribute;
    use crate::sanitize::Sanitizer;

    const NONE: [&str; 0] = [];

    fn session_of(harness: &HarnessKind, native: &str) -> SessionId {
        let native = native.parse().expect("a valid native id");
        SessionId::derive(Owner::Harness(harness), &[&native])
    }

    fn session(native: &str) -> SessionId {
        session_of(&HarnessKind::ClaudeCode, native)
    }

    /// A list holding Claude Code's session `gone`, deleted at `deleted_at` for `cause`.
    fn list(cause: DeletionCause, deleted_at: SystemTime) -> Arc<DeletedSessions> {
        list_of(HarnessKind::ClaudeCode, cause, deleted_at)
    }

    /// A list holding `harness`'s session `gone`, deleted at `deleted_at` for `cause`.
    fn list_of(
        harness: HarnessKind,
        cause: DeletionCause,
        deleted_at: SystemTime,
    ) -> Arc<DeletedSessions> {
        let list = DeletedSessions::default();
        list.add(DeletedSession {
            session_id: session_of(&harness, "gone"),
            harness,
            deleted_at: deleted_at.into(),
            cause,
            keeps_usage: true,
        })
        .expect("adds");
        Arc::new(list)
    }

    fn sanitizer(list: &Arc<DeletedSessions>) -> Sanitizer {
        let harnesses: [Arc<dyn Harness>; 2] =
            [Arc::new(ClaudeCode::default()), Arc::new(GrokBuild)];
        Sanitizer::new(Arc::new(Policy::local())).withholding(Withheld::new(
            Arc::clone(list),
            &harnesses,
            &[Arc::new(T3Code)],
        ))
    }

    fn resource(stream: &str) -> Resource {
        Resource {
            attributes: vec![string_attribute(envelope::STREAM, stream)],
            ..Resource::default()
        }
    }

    /// Transcript lines read from `file`.
    fn lines(file: &str, lines: &[&str]) -> ExportLogsServiceRequest {
        logs(
            "claude-code.transcript",
            &string_attribute(envelope::FILE, file),
            lines,
        )
    }

    /// Rows of a database that `stream`'s source reads.
    fn database_rows(stream: &str, rows: &[&str]) -> ExportLogsServiceRequest {
        logs(stream, &string_attribute(envelope::CURSOR, "1"), rows)
    }

    /// A log of `stream` for each of `bodies`, each with the attribute `position`.
    fn logs(stream: &str, position: &KeyValue, bodies: &[&str]) -> ExportLogsServiceRequest {
        ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(resource(stream)),
                scope_logs: vec![ScopeLogs {
                    log_records: bodies
                        .iter()
                        .map(|line| LogRecord {
                            body: Some(AnyValue {
                                value: Some(Value::StringValue((*line).to_owned())),
                            }),
                            attributes: vec![position.clone()],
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
    async fn a_deleted_forks_copy_cannot_return_under_the_requester() {
        let list = list(DeletionCause::Asked, SystemTime::UNIX_EPOCH);
        let copy = r#"{"type":"assistant","timestamp":"2026-01-02T03:04:05Z","sessionId":"gone",
            "requestSessionId":"kept","requestId":"call","uuid":"answer",
            "message":{"model":"m","id":"msg","usage":{"output_tokens":5}}}"#;
        assert_eq!(sent(&list, lines("/p/gone.jsonl", &[copy])).await, NONE);
        assert_eq!(sent(&list, lines("/p/other.jsonl", &[copy])).await, NONE);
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
    async fn a_queued_hook_does_not_bring_back_a_deleted_or_expired_session() {
        let body = r#"{"hook_event_name":"Stop","session_id":"gone"}"#;
        let hook = |at| {
            let mut request = logs(
                "claude-code.hook",
                &string_attribute(envelope::HOOK_ID, "h"),
                &[body],
            );
            request.resource_logs[0].scope_logs[0].log_records[0].observed_time_unix_nano = at;
            request
        };
        let deleted_at = SystemTime::UNIX_EPOCH + std::time::Duration::from_nanos(10);
        let asked = list(DeletionCause::Asked, deleted_at);
        assert_eq!(sent(&asked, hook(11)).await, NONE);
        let expired = list(DeletionCause::Expired, deleted_at);
        assert_eq!(sent(&expired, hook(9)).await, NONE);
        assert_eq!(sent(&expired, hook(10)).await, NONE);
        assert!(expired.listed().get(session("gone")).is_some());
        assert_eq!(sent(&expired, hook(11)).await, [body]);
        assert!(expired.listed().is_empty());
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

    // A database's row names no file to ask, so the run it records says when it was written.
    #[tokio::test]
    async fn an_expired_session_of_a_database_comes_back_with_its_next_run_alone() {
        let expired_at: DateTime<Utc> = "2026-02-01T00:00:00Z".parse().expect("a valid time");
        let run = |id: &str, month: u32| {
            format!(
                r#"{{"run_id":"{id}","agent_id":"gone","turn_number":1,"status":"FINISHED","result":"Done","started_at":"2026-{month:02}-01T00:00:00Z","finished_at":"2026-{month:02}-01T00:05:00Z"}}"#
            )
        };
        let (before, after) = (run("one", 1), run("two", 3));
        let list = list_of(
            HarnessKind::GrokBuild,
            DeletionCause::Expired,
            expired_at.into(),
        );
        let again = database_rows("grok-build.sdk", &[&before]);
        assert_eq!(sent(&list, again).await, NONE, "read again after a restore");
        let next = database_rows("grok-build.sdk", &[&after]);
        assert_eq!(sent(&list, next).await, [after]);
        assert!(list.listed().is_empty(), "it is off the list");
    }

    // T3 Code's record of a thread holds its title, which is its sessions' text.
    #[tokio::test]
    async fn a_connectors_record_is_left_out_once_every_session_it_names_is_deleted() {
        let thread = |natives: &[&str]| {
            let provider_threads = natives
                .iter()
                .map(|native| {
                    format!(r#"{{"id":"p","driver":"claudeAgent","native_id":"{native}"}}"#)
                })
                .collect::<Vec<_>>()
                .join(",");
            format!(
                r#"{{"sequence":1,"thread":{{"id":"t","title":"a title","provider_instance_id":null,"runtime_mode":"full-access","interaction_mode":"default","created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z","archived_at":null,"deleted_at":null,"created_by":null,"creation_source":null,"model":null,"branch":null,"worktree_path":null,"parent_thread_id":null,"relationship_to_parent":null,"root_thread_id":null,"side_chat":null,"pinned_at":null,"settled_override":null,"settled_at":null,"snoozed_until":null}},"provider_threads":[{provider_threads}],"subagent":null,"pull_requests":[],"parent":null,"sender":null}}"#
            )
        };
        let (gone, both, neither) = (thread(&["gone"]), thread(&["gone", "kept"]), thread(&[]));
        let request = database_rows("t3code.state", &[&gone, &both, &neither]);
        for cause in [DeletionCause::Asked, DeletionCause::Expired] {
            let list = list(cause, SystemTime::UNIX_EPOCH);
            assert_eq!(
                sent(&list, request.clone()).await,
                [both.clone(), neither.clone()]
            );
            assert!(list.listed().get(session("gone")).is_some());
        }
    }
}
