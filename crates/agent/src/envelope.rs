//! Stamping the envelope on passthrough OTLP, and wrapping tailed lines and records sources
//! captured as OTLP log records.

use std::sync::Arc;

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{Metric, ResourceMetrics, ScopeMetrics};
use opentelemetry_proto::tonic::resource::v1::Resource;
use rustc_hash::FxHashMap;
use scry_pipeline::envelope::{self, Build};
use scry_pipeline::{ClosedReading, FileContext, Harness, Position, SurfaceSpec};
use scry_schema::{HostId, HostName, StreamName, TenantId};

use crate::deliver::Queued;
use crate::state::FileId;
use crate::tail::Line;

/// The streams of the reports the agent relays: the collector's and the server's own metrics,
/// which each sends to the agent's receiver with its stream as its `service.name`.
const RELAYED_REPORT_STREAMS: [&str; 2] = [envelope::COLLECTOR_STREAM, envelope::SERVER_STREAM];

/// What the agent states about itself on its own metrics, beside the envelope.
#[derive(Debug, Default)]
pub(crate) struct AgentAttributes {
    /// The agent's build ([`crate::Runtime::build`]).
    pub(crate) build: Option<Build>,
    /// This machine's hostname ([`crate::Runtime::host_name`]).
    pub(crate) host_name: Option<HostName>,
}

/// What the agent stamps on every record: the tenant, the host and each sender's stream, and on
/// its own metrics its [`AgentAttributes`].
#[derive(Debug)]
pub(crate) struct Envelope {
    tenant: Box<str>,
    host: Box<str>,
    /// Each harness's OTLP `service.name`, and the collector's and the server's own, to its
    /// stream.
    streams: FxHashMap<Box<str>, StreamName>,
    /// The stream of the agent's own metrics.
    agent_stream: StreamName,
    /// What the agent's own metrics state about it.
    agent: AgentAttributes,
}

impl Envelope {
    pub(crate) fn new(
        tenant: TenantId,
        host: HostId,
        harnesses: &[Arc<dyn Harness>],
        agent: AgentAttributes,
    ) -> Self {
        let mut streams: FxHashMap<Box<str>, StreamName> = harnesses
            .iter()
            .flat_map(|harness| harness.def().surfaces.iter())
            .filter_map(|surface| match surface {
                SurfaceSpec::Otlp(otlp) => Some(otlp),
                SurfaceSpec::JsonlTail(_) | SurfaceSpec::Hook(_) => None,
            })
            .flat_map(|otlp| {
                otlp.service_names
                    .iter()
                    .map(|name| (name.clone(), otlp.stream.clone()))
            })
            .collect();
        // The collector and the server export their own metrics to the agent under their
        // stream's name.
        for stream in RELAYED_REPORT_STREAMS {
            streams.insert(
                stream.into(),
                stream.parse().expect("scry's own streams are valid names"),
            );
        }
        Self {
            tenant: tenant.to_string().into(),
            host: host.to_string().into(),
            streams,
            agent_stream: envelope::AGENT_STREAM
                .parse()
                .expect("the agent stream is a valid name"),
            agent,
        }
    }

    /// Stamps every resource of a passthrough logs request.
    pub(crate) fn stamp_logs(&self, request: &mut ExportLogsServiceRequest) {
        for resource_logs in &mut request.resource_logs {
            self.stamp(&mut resource_logs.resource);
        }
    }

    /// Stamps every resource of a passthrough traces request.
    pub(crate) fn stamp_traces(&self, request: &mut ExportTraceServiceRequest) {
        for resource_spans in &mut request.resource_spans {
            self.stamp(&mut resource_spans.resource);
        }
    }

    /// Stamps every resource of a passthrough metrics request.
    pub(crate) fn stamp_metrics(&self, request: &mut ExportMetricsServiceRequest) {
        for resource_metrics in &mut request.resource_metrics {
            self.stamp(&mut resource_metrics.resource);
        }
    }

    /// Replaces any `scry.*` resource attribute the sender set but `scry.person`, so a sender can
    /// name its person but not choose its tenant, and adds the envelope with the stream its
    /// `service.name` maps to.
    fn stamp(&self, resource: &mut Option<Resource>) {
        let resource = resource.get_or_insert_with(Resource::default);
        resource
            .attributes
            .retain(|attribute| !envelope::is_agent_key(&attribute.key));
        let stream = resource
            .attributes
            .iter()
            .find(|attribute| attribute.key == envelope::SERVICE_NAME)
            .and_then(|attribute| string_value(attribute.value.as_ref()?))
            .and_then(|name| self.streams.get(name))
            .map_or(envelope::UNKNOWN_OTLP_STREAM, StreamName::as_str);
        resource.attributes.extend([
            string_attribute(envelope::TENANT_ID, &self.tenant),
            string_attribute(envelope::STREAM, stream),
            string_attribute(envelope::HOST, &self.host),
        ]);
    }

    /// The resource of records from one stream: the envelope alone.
    fn resource(&self, stream: &StreamName) -> Resource {
        Resource {
            attributes: vec![
                string_attribute(envelope::TENANT_ID, &self.tenant),
                string_attribute(envelope::STREAM, stream.as_str()),
                string_attribute(envelope::HOST, &self.host),
            ],
            ..Resource::default()
        }
    }

    /// The resource of the agent's own metrics: the envelope on `scry.agent`, the build and the
    /// hostname, which only these carry.
    fn agent_resource(&self) -> Resource {
        let AgentAttributes { build, host_name } = &self.agent;
        let mut resource = self.resource(&self.agent_stream);
        resource
            .attributes
            .extend(build.map(|build| string_attribute(envelope::SERVICE_VERSION, build.as_str())));
        resource.attributes.extend(
            host_name
                .as_ref()
                .map(|name| string_attribute(envelope::HOST_NAME, name.as_str())),
        );
        resource
    }

    /// The resource of records from one file: the envelope and the file's context.
    fn file_resource(&self, stream: &StreamName, context: &FileContext) -> Resource {
        let mut resource = self.resource(stream);
        if let Some(version) = context.harness_version() {
            resource.attributes.push(string_attribute(
                envelope::HARNESS_VERSION,
                version.as_str(),
            ));
        }
        resource.attributes.extend(
            context
                .iter()
                .map(|(key, value)| string_attribute(key.as_str(), value)),
        );
        resource
    }

    /// Wraps tailed lines as log records whose bodies are the lines' bytes, unchanged, with
    /// time 0 and the read time as their observed time; consecutive lines with one resource
    /// share a `ResourceLogs`.
    pub(crate) fn wrap(&self, lines: &[Line]) -> ExportLogsServiceRequest {
        let mut request = ExportLogsServiceRequest::default();
        for line in lines {
            self.wrap_line(&mut request, line);
        }
        request
    }

    /// Adds `line` to the `request` being built, under its last resource when that is the
    /// line's.
    fn wrap_line(&self, request: &mut ExportLogsServiceRequest, line: &Line) {
        let resource = self.file_resource(&line.stream, &line.context);
        let mut attributes = vec![
            string_attribute(envelope::FILE, &line.path.to_string_lossy()),
            int_attribute(
                envelope::OFFSET,
                i64::try_from(line.start).expect("file offsets fit in i64"),
            ),
            int_attribute(
                envelope::LINE,
                i64::try_from(line.number).expect("line numbers fit in i64"),
            ),
            int_attribute(
                envelope::LENGTH,
                i64::try_from(line.end - line.start).expect("line lengths fit in i64"),
            ),
        ];
        attributes.extend(
            FileId::of(line.fingerprint)
                .map(|file_id| string_attribute(envelope::FILE_ID, &file_id.to_string())),
        );
        attributes.extend(
            (line.reading.as_ref())
                .map(|reading| string_attribute(envelope::READING, &reading.id.to_string())),
        );
        // The line stays with the delivery until acknowledged, so its body is copied.
        let record = LogRecord {
            time_unix_nano: 0,
            observed_time_unix_nano: line.read_at_unix_nanos,
            body: Some(AnyValue {
                value: Some(body_value(line.body.clone())),
            }),
            attributes,
            ..LogRecord::default()
        };
        push_record(request, resource, record);
    }

    /// Wraps queued records as log records whose bodies are the records' bytes, unchanged, with
    /// time 0 and the time each was received ([`Queued::observed_unix_nanos`]) as its observed
    /// time. Each carries where it
    /// was read (`scry.cursor` for a database record, `scry.hook_id` for a hook record, nothing
    /// for a live one) and the attributes its source added, except any `scry.*` key, which only
    /// the agent writes.
    pub(crate) fn wrap_captured(&self, records: &[Queued]) -> ExportLogsServiceRequest {
        let mut request = ExportLogsServiceRequest::default();
        for Queued {
            record,
            observed_unix_nanos,
            kept: _,
        } in records
        {
            let resource = self.resource(&record.stream);
            let mut attributes = match &record.position {
                Position::Database { watermark, .. } => {
                    vec![string_attribute(envelope::CURSOR, watermark)]
                }
                Position::Hook { hook_id } => {
                    vec![string_attribute(envelope::HOOK_ID, hook_id.as_str())]
                }
                Position::Live => Vec::new(),
            };
            attributes.extend(
                record
                    .attributes
                    .iter()
                    .filter(|(key, _)| !key.as_str().starts_with(envelope::PREFIX))
                    .map(|(key, value)| string_attribute(key.as_str(), value)),
            );
            let record = LogRecord {
                time_unix_nano: 0,
                observed_time_unix_nano: *observed_unix_nanos,
                body: Some(AnyValue {
                    value: Some(body_value(record.body.to_vec())),
                }),
                attributes,
                ..LogRecord::default()
            };
            push_record(&mut request, resource, record);
        }
        request
    }

    /// A request that says `closed` on stream `scry.agent`, as a log of the time `at_unix_nanos`.
    pub(crate) fn closed_reading(
        &self,
        closed: &ClosedReading,
        at_unix_nanos: u64,
    ) -> ExportLogsServiceRequest {
        let body = serde_json::to_vec(closed).expect(
            "a reading serializes: its paths are UTF-8, because the tailer skips any other",
        );
        let record = LogRecord {
            time_unix_nano: 0,
            observed_time_unix_nano: at_unix_nanos,
            event_name: envelope::READING_CLOSED.to_owned(),
            body: Some(AnyValue {
                value: Some(body_value(body)),
            }),
            ..LogRecord::default()
        };
        let mut request = ExportLogsServiceRequest::default();
        push_record(&mut request, self.resource(&self.agent_stream), record);
        request
    }

    /// A request carrying the agent's own `metrics` under the envelope, on stream `scry.agent`.
    pub(crate) fn agent_metrics(&self, metrics: Vec<Metric>) -> ExportMetricsServiceRequest {
        ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics {
                resource: Some(self.agent_resource()),
                scope_metrics: vec![ScopeMetrics {
                    metrics,
                    ..ScopeMetrics::default()
                }],
                ..ResourceMetrics::default()
            }],
        }
    }
}

/// A body's bytes as a string value when they are UTF-8, else as bytes.
fn body_value(bytes: Vec<u8>) -> any_value::Value {
    match String::from_utf8(bytes) {
        Ok(text) => any_value::Value::StringValue(text),
        Err(error) => any_value::Value::BytesValue(error.into_bytes()),
    }
}

/// Adds `record` to the `request` being built, under its last resource when that is
/// `resource`.
fn push_record(request: &mut ExportLogsServiceRequest, resource: Resource, record: LogRecord) {
    match request.resource_logs.last_mut() {
        Some(last) if last.resource.as_ref() == Some(&resource) => {
            last.scope_logs[0].log_records.push(record);
        }
        _ => request.resource_logs.push(ResourceLogs {
            resource: Some(resource),
            scope_logs: vec![ScopeLogs {
                log_records: vec![record],
                ..ScopeLogs::default()
            }],
            ..ResourceLogs::default()
        }),
    }
}

/// Whether `resource` holds the collector's or the server's own metrics, by the `service.name`
/// that stamping maps to their streams, so it reads the same before stamping as after.
pub(crate) fn is_relayed_report(resource: &ResourceMetrics) -> bool {
    resource.resource.as_ref().is_some_and(|resource| {
        resource.attributes.iter().any(|attribute| {
            attribute.key == envelope::SERVICE_NAME
                && attribute
                    .value
                    .as_ref()
                    .and_then(string_value)
                    .is_some_and(|stream| RELAYED_REPORT_STREAMS.contains(&stream))
        })
    })
}

/// A string attribute.
pub(crate) fn string_attribute(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_owned(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value.to_owned())),
        }),
        ..KeyValue::default()
    }
}

/// An integer attribute.
pub(crate) fn int_attribute(key: &str, value: i64) -> KeyValue {
    KeyValue {
        key: key.to_owned(),
        value: Some(AnyValue {
            value: Some(any_value::Value::IntValue(value)),
        }),
        ..KeyValue::default()
    }
}

fn string_value(value: &AnyValue) -> Option<&str> {
    match value.value.as_ref()? {
        any_value::Value::StringValue(text) => Some(text),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use opentelemetry_proto::tonic::trace::v1::ResourceSpans;
    use scry_pipeline::Captured;
    use uuid::Uuid;

    use super::*;
    use crate::deliver::Kept;
    use crate::tests::text;

    #[test]
    fn a_sender_keeps_its_person_but_not_the_envelope_keys() {
        let agent = Envelope::new(
            TenantId::from_uuid(Uuid::from_u128(1)),
            HostId::from_uuid(Uuid::from_u128(2)),
            &[],
            AgentAttributes::default(),
        );
        let mut request = ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(Resource {
                    attributes: vec![
                        string_attribute(envelope::PERSON, "person-1"),
                        string_attribute(envelope::TENANT_ID, "chosen"),
                        string_attribute(envelope::HOST, "chosen"),
                        string_attribute(envelope::STREAM, "chosen"),
                        string_attribute(envelope::HARNESS_VERSION, "chosen"),
                        string_attribute("scry.other", "chosen"),
                    ],
                    ..Resource::default()
                }),
                ..ResourceLogs::default()
            }],
        };
        agent.stamp_logs(&mut request);
        let attributes: Vec<(&str, Option<&str>)> = request.resource_logs[0]
            .resource
            .as_ref()
            .expect("a stamped resource")
            .attributes
            .iter()
            .map(|attribute| {
                let value = attribute.value.as_ref().and_then(string_value);
                (attribute.key.as_str(), value)
            })
            .collect();
        let tenant = TenantId::from_uuid(Uuid::from_u128(1)).to_string();
        let host = HostId::from_uuid(Uuid::from_u128(2)).to_string();
        assert_eq!(
            attributes,
            [
                (envelope::PERSON, Some("person-1")),
                (envelope::TENANT_ID, Some(tenant.as_str())),
                (envelope::STREAM, Some(envelope::UNKNOWN_OTLP_STREAM)),
                (envelope::HOST, Some(host.as_str())),
            ]
        );
    }

    #[test]
    fn the_agents_own_metrics_state_its_build_when_it_has_one() {
        let version = |build: Option<Build>| {
            let agent = Envelope::new(
                TenantId::from_uuid(Uuid::from_u128(1)),
                HostId::from_uuid(Uuid::from_u128(2)),
                &[],
                AgentAttributes {
                    build,
                    host_name: None,
                },
            );
            let request = agent.agent_metrics(Vec::new());
            request.resource_metrics[0]
                .resource
                .as_ref()
                .expect("a resource")
                .attributes
                .iter()
                .find(|attribute| attribute.key == "service.version")
                .and_then(|attribute| string_value(attribute.value.as_ref()?))
                .map(str::to_owned)
        };
        assert_eq!(
            version(Some(Build::new("0123abc-dirty"))).as_deref(),
            Some("0123abc-dirty")
        );
        assert_eq!(version(None), None);
    }

    #[test]
    fn only_the_agents_own_metrics_state_its_hostname() {
        let agent = Envelope::new(
            TenantId::from_uuid(Uuid::from_u128(1)),
            HostId::from_uuid(Uuid::from_u128(2)),
            &[],
            AgentAttributes {
                build: None,
                host_name: Some("host-a".parse().expect("a host name")),
            },
        );
        let host_name = |resource: Option<&Resource>| {
            text(
                &resource.expect("a resource").attributes,
                envelope::HOST_NAME,
            )
        };
        let metrics = agent.agent_metrics(Vec::new());
        assert_eq!(
            host_name(metrics.resource_metrics[0].resource.as_ref()).as_deref(),
            Some("host-a")
        );
        let stream = "test.stream".parse().expect("a valid stream");
        assert_eq!(host_name(Some(&agent.resource(&stream))), None);

        // Passthrough keeps a sender's own name and adds none.
        let mut logs = ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(Resource {
                    attributes: vec![string_attribute(envelope::HOST_NAME, "host-c")],
                    ..Resource::default()
                }),
                ..ResourceLogs::default()
            }],
        };
        agent.stamp_logs(&mut logs);
        assert_eq!(
            host_name(logs.resource_logs[0].resource.as_ref()).as_deref(),
            Some("host-c")
        );
        let mut traces = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans::default()],
        };
        agent.stamp_traces(&mut traces);
        assert_eq!(host_name(traces.resource_spans[0].resource.as_ref()), None);
        let mut passthrough = ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics::default()],
        };
        agent.stamp_metrics(&mut passthrough);
        assert_eq!(
            host_name(passthrough.resource_metrics[0].resource.as_ref()),
            None
        );
    }

    #[test]
    fn captured_records_of_one_stream_share_one_resource() {
        let envelope = Envelope::new(
            TenantId::from_uuid(Uuid::from_u128(1)),
            HostId::from_uuid(Uuid::from_u128(2)),
            &[],
            AgentAttributes::default(),
        );
        let record = |stream: &str, body: &str| Queued {
            record: Captured {
                stream: stream.parse().expect("a valid stream"),
                body: body.as_bytes().into(),
                position: Position::Live,
                attributes: BTreeMap::new(),
            },
            observed_unix_nanos: 7,
            kept: Kept::Spool(std::path::PathBuf::new()),
        };
        let request = envelope.wrap_captured(&[
            record("test.a", "1"),
            record("test.a", "2"),
            record("test.b", "3"),
        ]);
        let counts: Vec<usize> = request
            .resource_logs
            .iter()
            .map(|logs| logs.scope_logs[0].log_records.len())
            .collect();
        assert_eq!(counts, [2, 1]);
    }
}
