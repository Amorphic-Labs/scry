//! Forwarding to the collector: protobuf requests of at most 4 MiB, at most 4 in flight, each
//! within a 10 s deadline. A record larger than 4 MiB goes alone with nothing else in flight, and
//! one the collector can't take becomes a `scry.oversized` placeholder. Every request carries the
//! collector's token, without which the collector refuses it.

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_client::LogsServiceClient;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_client::MetricsServiceClient;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_client::TraceServiceClient;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use prost::Message;
use scry_pipeline::envelope;
use thiserror::Error;
use tokio::sync::{Notify, Semaphore, watch};
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::Interceptor;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Request, Status};

use crate::disk::is_low_on_space;
use crate::envelope::int_attribute;

/// The largest request the agent builds, in encoded bytes.
pub(crate) const REQUEST_CAP: usize = 4 * 1024 * 1024;
/// The largest request the collector's receiver accepts.
pub(crate) const COLLECTOR_LIMIT: usize = 8 * 1024 * 1024;
/// How many requests may be in flight at once.
const IN_FLIGHT: u32 = 4;
/// The most encoded bytes in flight at once: every slot holding a request at the cap. A larger
/// request goes alone and is at most [`COLLECTOR_LIMIT`].
pub(crate) const IN_FLIGHT_BYTES_MAX: u64 = IN_FLIGHT as u64 * REQUEST_CAP as u64;
/// How long one forward may take; a harness never waits longer.
pub(crate) const DEADLINE: Duration = Duration::from_secs(10);

/// The collector didn't accept a request.
#[derive(Debug, Error)]
pub(crate) enum ForwardError {
    /// The collector answered with an error.
    #[error("the collector refused the request")]
    Refused(#[source] Status),
    /// The collector didn't answer within the deadline.
    #[error("the collector did not answer within the deadline")]
    Timeout,
    /// The collector's disk has too little space free, so nothing was sent (`crate::disk`).
    #[error("the collector's disk is low on free space")]
    DiskLow,
}

impl ForwardError {
    /// Whether a later attempt can pass: the collector was busy, unreachable or slow, the
    /// connection dropped mid-request, which tonic reports as `UNKNOWN`, or its disk was low.
    pub(crate) fn is_retryable(&self) -> bool {
        match self {
            Self::Refused(status) => is_retryable_code(status.code()),
            Self::Timeout | Self::DiskLow => true,
        }
    }

    /// The gRPC status code, for logs; never the collector's message.
    pub(crate) fn code(&self) -> Code {
        match self {
            Self::Refused(status) => status.code(),
            Self::Timeout => Code::DeadlineExceeded,
            Self::DiskLow => Code::Unavailable,
        }
    }

    /// Whether the collector refused the agent's token, a fault of configuration that the next
    /// start fixes once the agent and the collector read the same `secrets.env`.
    pub(crate) fn is_token_refused(&self) -> bool {
        matches!(self, Self::Refused(status) if status.code() == Code::Unauthenticated)
    }
}

/// Whether a collector's refusal with `code` can pass on a later attempt: the collector was busy,
/// unreachable or slow, or the connection dropped mid-request, which tonic reports as `UNKNOWN`.
pub(crate) const fn is_retryable_code(code: Code) -> bool {
    matches!(
        code,
        Code::Unavailable | Code::Cancelled | Code::DeadlineExceeded | Code::Unknown
    )
}

/// The token the collector's receiver requires of every request, which `scry up` derives from
/// `secrets.env`, and the `authorization` header that carries it. Its `Debug` never shows it.
#[derive(Clone)]
pub struct CollectorToken {
    token: Box<str>,
    header: MetadataValue<Ascii>,
}

impl CollectorToken {
    /// `token` as the collector checks it, `Bearer <token>`; fails when the header can't carry it.
    pub fn new(token: &str) -> Result<Self, InvalidCollectorTokenError> {
        let mut header = MetadataValue::try_from(format!("Bearer {token}"))
            .map_err(|_| InvalidCollectorTokenError)?;
        header.set_sensitive(true);
        Ok(Self {
            token: token.into(),
            header,
        })
    }

    /// The token itself, for the one call that gives it to the collector's environment.
    pub fn expose(&self) -> &str {
        &self.token
    }
}

impl fmt::Debug for CollectorToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CollectorToken(..)")
    }
}

/// A collector token holds a byte an HTTP header can't.
#[derive(Debug, Error)]
#[error("the collector token holds a byte a request header can't carry")]
pub struct InvalidCollectorTokenError;

impl Interceptor for CollectorToken {
    fn call(&mut self, mut request: Request<()>) -> Result<Request<()>, Status> {
        request
            .metadata_mut()
            .insert("authorization", self.header.clone());
        Ok(request)
    }
}

/// The channel to the collector, adding the token to every request.
type AuthorizedChannel = InterceptedService<Channel, CollectorToken>;

/// Whether a request waits out a low disk on the collector.
#[derive(Clone, Copy, Debug)]
enum Pause {
    /// Sends nothing while the disk is low, failing with [`ForwardError::DiskLow`].
    WhileDiskLow,
    /// Sends regardless, as the agent's own report does.
    Never,
}

/// One channel to the collector, shared by every receiver and the delivery.
#[derive(Clone, Debug)]
pub(crate) struct Forwarder {
    logs: LogsServiceClient<AuthorizedChannel>,
    traces: TraceServiceClient<AuthorizedChannel>,
    metrics: MetricsServiceClient<AuthorizedChannel>,
    in_flight: Arc<Semaphore>,
    /// The free bytes on the collector's disk, from the [`crate::disk::DiskGuard`].
    queue_disk_free_bytes: watch::Receiver<u64>,
    /// Notified of each request the collector takes ([`crate::Receiving::delivery_notice`]).
    notice: Arc<Notify>,
}

impl Forwarder {
    /// A forwarder to the collector at `collector`, showing `token` with every request, which
    /// sends nothing but the agent's own report ([`Forwarder::report`]) while
    /// `queue_disk_free_bytes` reads low. It connects on first use, so the agent starts while the
    /// collector is down.
    pub(crate) fn new(
        collector: SocketAddr,
        token: CollectorToken,
        queue_disk_free_bytes: watch::Receiver<u64>,
        notice: Arc<Notify>,
    ) -> Self {
        let channel = Endpoint::from_shared(format!("http://{collector}"))
            .expect("a socket address is a valid URI")
            .connect_timeout(DEADLINE)
            .connect_lazy();
        Self {
            logs: LogsServiceClient::with_interceptor(channel.clone(), token.clone())
                .max_decoding_message_size(COLLECTOR_LIMIT),
            traces: TraceServiceClient::with_interceptor(channel.clone(), token.clone()),
            metrics: MetricsServiceClient::with_interceptor(channel, token),
            in_flight: Arc::new(Semaphore::new(IN_FLIGHT as usize)),
            queue_disk_free_bytes,
            notice,
        }
    }

    /// Forwards `request` in requests of at most 4 MiB, in order. A request the collector
    /// rejects as too large is resent one record at a time, and a record it rejects alone is
    /// sent as a placeholder.
    pub(crate) async fn logs(&self, request: ExportLogsServiceRequest) -> Result<(), ForwardError> {
        for part in split_logs(request, REQUEST_CAP) {
            // The clone keeps the part for the too-large path; a part is at most 4 MiB.
            let Err(error) = self.send_logs(part.clone()).await else {
                continue;
            };
            if !too_large(&error) {
                return Err(error);
            }
            for single in split_logs(part, 0) {
                let Err(error) = self.send_logs(single.clone()).await else {
                    continue;
                };
                if !too_large(&error) {
                    return Err(error);
                }
                self.send_logs(placeholders(single)).await?;
            }
        }
        Ok(())
    }

    /// Forwards a traces request in requests of at most 4 MiB.
    // shortcut: a resource's spans stay in one request, and a request the collector rejects as
    // too large fails back to the harness; split by span when a harness sends larger ones.
    pub(crate) async fn traces(
        &self,
        request: ExportTraceServiceRequest,
    ) -> Result<(), ForwardError> {
        for resource_spans in chunks(request.resource_spans) {
            let request = ExportTraceServiceRequest { resource_spans };
            self.send(
                request.encoded_len(),
                Pause::WhileDiskLow,
                self.traces.clone().export(request),
            )
            .await?;
        }
        Ok(())
    }

    /// Forwards a metrics request in requests of at most 4 MiB.
    // shortcut: as for traces, a resource's metrics stay in one request.
    pub(crate) async fn metrics(
        &self,
        request: ExportMetricsServiceRequest,
    ) -> Result<(), ForwardError> {
        for resource_metrics in chunks(request.resource_metrics) {
            let request = ExportMetricsServiceRequest { resource_metrics };
            self.send(
                request.encoded_len(),
                Pause::WhileDiskLow,
                self.metrics.clone().export(request),
            )
            .await?;
        }
        Ok(())
    }

    /// Sends the agent's own report, a request of a few hundred bytes, within the deadline even
    /// while the collector's disk is low, so the report's reading of that disk still arrives.
    pub(crate) async fn report(
        &self,
        request: ExportMetricsServiceRequest,
    ) -> Result<(), ForwardError> {
        self.send(
            request.encoded_len(),
            Pause::Never,
            self.metrics.clone().export(request),
        )
        .await
    }

    /// Whether the collector's disk is low on space, as the guard last read it.
    fn is_queue_disk_low(&self) -> bool {
        is_low_on_space(*self.queue_disk_free_bytes.borrow())
    }

    async fn send_logs(&self, request: ExportLogsServiceRequest) -> Result<(), ForwardError> {
        self.send(
            request.encoded_len(),
            Pause::WhileDiskLow,
            self.logs.clone().export(request),
        )
        .await
    }

    /// Sends one request of `size` bytes within the deadline, holding every in-flight slot
    /// when it is larger than the cap; with [`Pause::WhileDiskLow`], sends nothing while the
    /// collector's disk is low.
    async fn send<T>(
        &self,
        size: usize,
        pause: Pause,
        export: impl Future<Output = Result<T, Status>>,
    ) -> Result<(), ForwardError> {
        let is_paused = || match pause {
            Pause::WhileDiskLow => self.is_queue_disk_low(),
            Pause::Never => false,
        };
        if is_paused() {
            return Err(ForwardError::DiskLow);
        }
        let slots = if size > REQUEST_CAP { IN_FLIGHT } else { 1 };
        let sent = async {
            let _slots = self
                .in_flight
                .acquire_many(slots)
                .await
                .expect("the semaphore is never closed");
            // The guard may have paused forwarding while this request waited for a slot.
            if is_paused() {
                return Err(ForwardError::DiskLow);
            }
            export.await.map_err(ForwardError::Refused)
        };
        match tokio::time::timeout(DEADLINE, sent).await {
            Ok(Ok(_)) => {
                self.notice.notify_one();
                Ok(())
            }
            Ok(Err(error)) => Err(error),
            Err(_) => Err(ForwardError::Timeout),
        }
    }
}

/// Runs `forward`, failing with a timeout once `deadline` passes, however many requests it
/// sends.
pub(crate) async fn within_deadline(
    deadline: Duration,
    forward: impl Future<Output = Result<(), ForwardError>>,
) -> Result<(), ForwardError> {
    tokio::time::timeout(deadline, forward)
        .await
        .unwrap_or(Err(ForwardError::Timeout))
}

/// The collector answers `RESOURCE_EXHAUSTED` for a request too large.
fn too_large(error: &ForwardError) -> bool {
    matches!(error, ForwardError::Refused(status) if status.code() == Code::ResourceExhausted)
}

/// Splits `request` into requests of at most `cap` encoded bytes, keeping order and each
/// record whole; a cap of 0 puts every record alone. A record larger than the cap goes alone,
/// and one whose own request would exceed the collector's limit becomes a placeholder.
pub(crate) fn split_logs(
    request: ExportLogsServiceRequest,
    cap: usize,
) -> Vec<ExportLogsServiceRequest> {
    let mut parts = Vec::new();
    let mut part = ExportLogsServiceRequest::default();
    let mut size = 0;
    for ResourceLogs {
        resource,
        scope_logs,
        schema_url,
    } in request.resource_logs
    {
        let resource_size = resource.as_ref().map_or(0, Message::encoded_len) + schema_url.len();
        for ScopeLogs {
            scope,
            log_records,
            schema_url: scope_schema_url,
        } in scope_logs
        {
            let shared = resource_size
                + scope.as_ref().map_or(0, Message::encoded_len)
                + scope_schema_url.len()
                + FRAMING;
            let mut open = false;
            for record in log_records {
                let record_bytes = record.encoded_len() + FRAMING;
                let (record, record_bytes) = if shared + record_bytes > COLLECTOR_LIMIT {
                    let placeholder_record = placeholder(record);
                    let placeholder_bytes = placeholder_record.encoded_len() + FRAMING;
                    (placeholder_record, placeholder_bytes)
                } else {
                    (record, record_bytes)
                };
                // A record that opens its resource in this part also brings the resource.
                let opening = if open { 0 } else { shared };
                if size > 0 && size + opening + record_bytes > cap {
                    parts.push(std::mem::take(&mut part));
                    size = 0;
                    open = false;
                }
                if !open {
                    part.resource_logs.push(ResourceLogs {
                        resource: resource.clone(),
                        scope_logs: vec![ScopeLogs {
                            scope: scope.clone(),
                            log_records: Vec::new(),
                            schema_url: scope_schema_url.clone(),
                        }],
                        schema_url: schema_url.clone(),
                    });
                    size += shared;
                    open = true;
                }
                let last = part
                    .resource_logs
                    .last_mut()
                    .expect("a resource was just opened");
                last.scope_logs[0].log_records.push(record);
                size += record_bytes;
            }
        }
    }
    if size > 0 {
        parts.push(part);
    }
    parts
}

/// Protobuf framing per nested message: a tag and a length, at most 1 + 5 bytes each, at
/// three levels. An upper bound keeps the estimate on the safe side of the cap.
const FRAMING: usize = 3 * 6;

/// The same request with every record a placeholder.
fn placeholders(mut request: ExportLogsServiceRequest) -> ExportLogsServiceRequest {
    let records = request
        .resource_logs
        .iter_mut()
        .flat_map(|resource| &mut resource.scope_logs)
        .flat_map(|scope| &mut scope.log_records);
    for record in records {
        *record = placeholder(std::mem::take(record));
    }
    request
}

/// A record the collector can't take: no body, only its `scry.*` attributes (its file and
/// offset among them) and `scry.oversized` with its size.
fn placeholder(mut record: LogRecord) -> LogRecord {
    let size = record.encoded_len();
    record.body = None;
    record
        .attributes
        .retain(|attribute| attribute.key.starts_with(envelope::PREFIX));
    record.attributes.push(int_attribute(
        envelope::OVERSIZED,
        i64::try_from(size).expect("a record's size fits in i64"),
    ));
    record
}

/// Groups `items` in order into lists of at most 4 MiB encoded; an item above that is alone.
fn chunks<T: Message>(items: Vec<T>) -> Vec<Vec<T>> {
    let mut groups: Vec<Vec<T>> = Vec::new();
    let mut size = 0;
    for item in items {
        let item_size = item.encoded_len() + FRAMING;
        match groups.last_mut() {
            Some(group) if size + item_size <= REQUEST_CAP => group.push(item),
            _ => {
                groups.push(vec![item]);
                size = 0;
            }
        }
        size += item_size;
    }
    groups
}

#[cfg(test)]
mod tests {
    use opentelemetry_proto::tonic::common::v1::{AnyValue, any_value};
    use opentelemetry_proto::tonic::metrics::v1::ResourceMetrics;
    use opentelemetry_proto::tonic::resource::v1::Resource;

    use super::*;
    use crate::envelope::string_attribute;

    #[test]
    fn chunks_hold_at_most_4_mib_each_in_order() {
        let mib = 1024 * 1024;
        let resource = |n: usize| ResourceMetrics {
            resource: Some(Resource {
                attributes: vec![string_attribute(&n.to_string(), &"x".repeat(1_500_000))],
                ..Resource::default()
            }),
            ..ResourceMetrics::default()
        };
        let groups = chunks((0..5).map(resource).collect());
        let sizes: Vec<usize> = groups.iter().map(Vec::len).collect();
        assert_eq!(sizes, [2, 2, 1]);
        assert!(
            groups
                .iter()
                .all(|group| { group.iter().map(Message::encoded_len).sum::<usize>() <= 4 * mib })
        );
        let keys: Vec<String> = groups
            .iter()
            .flatten()
            .map(|item| {
                item.resource.as_ref().expect("set").attributes[0]
                    .key
                    .clone()
            })
            .collect();
        assert_eq!(keys, ["0", "1", "2", "3", "4"]);
    }

    #[test]
    fn a_large_resource_counts_against_the_part_it_opens() {
        let resource_logs = |n: usize| ResourceLogs {
            resource: Some(Resource {
                attributes: vec![string_attribute(
                    &format!("k{n}"),
                    &"x".repeat(3 * 1024 * 1024),
                )],
                ..Resource::default()
            }),
            scope_logs: vec![ScopeLogs {
                log_records: vec![LogRecord {
                    body: Some(AnyValue {
                        value: Some(any_value::Value::StringValue("x".to_owned())),
                    }),
                    ..LogRecord::default()
                }],
                ..ScopeLogs::default()
            }],
            ..ResourceLogs::default()
        };
        let request = ExportLogsServiceRequest {
            resource_logs: (0..3).map(resource_logs).collect(),
        };
        let parts = split_logs(request, REQUEST_CAP);
        let sizes: Vec<usize> = parts.iter().map(Message::encoded_len).collect();
        assert_eq!(parts.len(), 3, "{sizes:?}");
        assert!(sizes.iter().all(|size| *size <= REQUEST_CAP), "{sizes:?}");
    }
}
