//! The OTLP receivers on loopback: gRPC (tonic) and HTTP (axum), both accepting gzip and
//! requests up to the configured limit. They serve from before `scry up` starts the stores: until
//! the agent runs, each request is spooled and answered with success. Once it runs, each request
//! is stamped, sanitized and forwarded before the harness gets its answer. A forward that fails
//! with an error a retry can pass, other than the collector's low disk, spools the request and
//! answers success, since a harness's exporter drops a batch it can't send at once; the resender
//! forwards it from the spool. So does a refusal of the agent's token, which the resender holds
//! for the next start. A low disk and any other refusal no retry passes still answer the harness
//! with an error.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Request as HttpRequest, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use backon::Retryable;
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::{
    LogsService, LogsServiceServer,
};
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_server::{
    MetricsService, MetricsServiceServer,
};
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsServiceRequest, ExportMetricsServiceResponse,
};
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::{
    TraceService, TraceServiceServer,
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use opentelemetry_proto::tonic::metrics::v1::{Metric, metric};
use prost::Message;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tonic::codec::CompressionEncoding;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;
use tonic::{Code, Request, Response as GrpcResponse, Status};
use tower_http::decompression::RequestDecompressionLayer;
use tracing::{debug, error, instrument};

use crate::AgentError;
use crate::deliver;
use crate::envelope::{Envelope, is_relayed_report};
use crate::forward::{DEADLINE, ForwardError, Forwarder, is_retryable_code, within_deadline};
use crate::report::{Counts, OtlpSignal};
use crate::sanitize::Sanitizer;
use crate::spool::{self, Spool};

/// One OTLP export request, of any signal.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OtlpRequest {
    Logs(ExportLogsServiceRequest),
    Traces(ExportTraceServiceRequest),
    Metrics(ExportMetricsServiceRequest),
}

impl OtlpRequest {
    /// The request of `signal` whose protobuf encoding is `body`.
    pub(crate) fn decode(signal: OtlpSignal, body: &[u8]) -> Result<Self, prost::DecodeError> {
        Ok(match signal {
            OtlpSignal::Logs => Self::Logs(Message::decode(body)?),
            OtlpSignal::Traces => Self::Traces(Message::decode(body)?),
            OtlpSignal::Metrics => Self::Metrics(Message::decode(body)?),
        })
    }

    pub(crate) const fn signal(&self) -> OtlpSignal {
        match self {
            Self::Logs(_) => OtlpSignal::Logs,
            Self::Traces(_) => OtlpSignal::Traces,
            Self::Metrics(_) => OtlpSignal::Metrics,
        }
    }

    pub(crate) fn encode_to_vec(&self) -> Vec<u8> {
        match self {
            Self::Logs(request) => request.encode_to_vec(),
            Self::Traces(request) => request.encode_to_vec(),
            Self::Metrics(request) => request.encode_to_vec(),
        }
    }

    /// The harness records the request holds: log records, spans or data points. The
    /// collector's and the server's own reports count none, since neither resends one.
    pub(crate) fn record_count(&self) -> u64 {
        let count: usize = match self {
            Self::Logs(request) => request
                .resource_logs
                .iter()
                .flat_map(|resource| &resource.scope_logs)
                .map(|scope| scope.log_records.len())
                .sum(),
            Self::Traces(request) => request
                .resource_spans
                .iter()
                .flat_map(|resource| &resource.scope_spans)
                .map(|scope| scope.spans.len())
                .sum(),
            Self::Metrics(request) => request
                .resource_metrics
                .iter()
                .filter(|resource| !is_relayed_report(resource))
                .flat_map(|resource| &resource.scope_metrics)
                .flat_map(|scope| &scope.metrics)
                .map(data_point_count)
                .sum(),
        };
        u64::try_from(count).unwrap_or(u64::MAX)
    }
}

/// An OTLP request the spool's reader hands to the resender, with the spool file it waits in.
#[derive(Debug)]
pub(crate) struct SpooledRequest {
    pub(crate) path: PathBuf,
    pub(crate) request: OtlpRequest,
}

/// How long a passthrough request's spool write may take once its forward failed.
const SPOOL_WRITE_TIME_MAX: Duration = Duration::from_secs(1);

/// How long a passthrough request's forward may take: the rest of [`DEADLINE`], so with the spool
/// write the harness never waits longer.
const FORWARD_TIME_MAX: Duration = DEADLINE.saturating_sub(SPOOL_WRITE_TIME_MAX);

/// Why the agent answered an OTLP request with an error.
#[derive(Debug, Error)]
enum ExportError {
    /// The collector's disk is low, so nothing was sent.
    #[error("the collector's disk is low on free space")]
    DiskLow,
    /// The collector refused the request with a status no retry passes.
    #[error("the collector refused the request")]
    Refused(#[source] Status),
    /// The request couldn't be forwarded, and the spool couldn't keep it in time.
    #[error("the agent cannot keep the request")]
    Unspooled,
}

impl ExportError {
    /// The status a gRPC exporter gets: `UNAVAILABLE`, which exporters retry, unless the
    /// collector refused for good, whose code it keeps; never the collector's message, which may
    /// quote a record.
    fn grpc_status(&self) -> Status {
        let code = match self {
            Self::DiskLow | Self::Unspooled => Code::Unavailable,
            Self::Refused(status) => status.code(),
        };
        // The message is this error's own, which never formats the collector's status.
        Status::new(code, self.to_string())
    }

    /// The status an HTTP exporter gets. OTLP/HTTP exporters retry 429, 502, 503 and 504 and drop
    /// on other errors, so only an error a retry can pass answers one of those.
    fn http_status(&self) -> StatusCode {
        match self {
            Self::DiskLow | Self::Unspooled => StatusCode::SERVICE_UNAVAILABLE,
            Self::Refused(status) => match status.code() {
                Code::ResourceExhausted => StatusCode::PAYLOAD_TOO_LARGE,
                Code::InvalidArgument => StatusCode::BAD_REQUEST,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            },
        }
    }
}

/// Answers passthrough OTLP: spools each request until the agent runs, then forwards it,
/// spooling one whose forward failed with an error a retry can pass or a refusal of the agent's
/// token, and counting the harness records it refuses while the collector's disk is low.
#[derive(Debug)]
pub(crate) struct Passthrough {
    /// Unset until the agent runs.
    forwarder: OnceLock<Arc<OtlpForwarder>>,
    spool: Spool,
    counts: Arc<Counts>,
}

impl Passthrough {
    pub(crate) const fn new(spool: Spool, counts: Arc<Counts>) -> Self {
        Self {
            forwarder: OnceLock::new(),
            spool,
            counts,
        }
    }

    /// Forwards every request from now on, through `forwarder`.
    pub(crate) fn start_forwarding(&self, forwarder: Arc<OtlpForwarder>) {
        self.forwarder
            .set(forwarder)
            .expect("the agent starts forwarding once");
    }

    /// Whether requests are forwarded yet.
    #[cfg(test)]
    pub(crate) fn is_forwarding(&self) -> bool {
        self.forwarder.get().is_some()
    }

    /// Answers within [`DEADLINE`], spool write included.
    #[instrument(name = "export", skip_all, fields(signal = request.signal().as_str()))]
    async fn export(&self, request: OtlpRequest) -> Result<(), ExportError> {
        let signal = request.signal();
        let records = request.record_count();
        // Encoded before the forward stamps and sanitizes it, so a spooled request is as received.
        let body = request.encode_to_vec();
        let Some(forwarder) = self.forwarder.get() else {
            return self.spool(signal, records, body, DEADLINE).await;
        };
        match forwarder.forward(request, FORWARD_TIME_MAX).await {
            Ok(()) => Ok(()),
            // A request the disk stopped partway counts whole, since the sender retries it whole.
            Err(ForwardError::DiskLow) => {
                self.counts.count_refusals(signal, records);
                Err(ExportError::DiskLow)
            }
            // A refused token is held, not returned: the exporter would drop the batch, and the
            // next start, reading the same `secrets.env` on both sides, sends it.
            Err(error) if error.is_token_refused() => {
                self.spool(signal, records, body, SPOOL_WRITE_TIME_MAX)
                    .await
            }
            Err(ForwardError::Refused(status)) if !is_retryable_code(status.code()) => {
                Err(ExportError::Refused(status))
            }
            Err(ForwardError::Refused(_) | ForwardError::Timeout) => {
                self.spool(signal, records, body, SPOOL_WRITE_TIME_MAX)
                    .await
            }
        }
    }

    /// Spools the request within `time_max`.
    async fn spool(
        &self,
        signal: OtlpSignal,
        records: u64,
        body: Vec<u8>,
        time_max: Duration,
    ) -> Result<(), ExportError> {
        // A write past the limit goes on in its own task and counts itself if it fails; one that
        // lands late is resent from the spool beside the exporter's retry, a duplicate raw drops.
        let spool = self.spool.clone();
        let writing = tokio::spawn(async move { spool.write_otlp(signal, records, body).await });
        match tokio::time::timeout(time_max, writing).await {
            Ok(written) => written
                .expect("a spool write doesn't panic")
                .map_err(|_| ExportError::Unspooled),
            Err(_) => Err(ExportError::Unspooled),
        }
    }
}

/// Stamps, sanitizes and forwards passthrough OTLP once the agent runs, counting the values of
/// each request the collector takes and the records of each spooled one it refuses for good.
#[derive(Debug)]
pub(crate) struct OtlpForwarder {
    pub(crate) envelope: Arc<Envelope>,
    pub(crate) sanitizer: Sanitizer,
    pub(crate) forwarder: Forwarder,
    pub(crate) counts: Arc<Counts>,
}

impl OtlpForwarder {
    /// Stamps, sanitizes and forwards `request`, all within `deadline`.
    async fn forward(&self, request: OtlpRequest, deadline: Duration) -> Result<(), ForwardError> {
        match request {
            OtlpRequest::Logs(mut request) => {
                within_deadline(deadline, async {
                    self.envelope.stamp_logs(&mut request);
                    self.sanitizer
                        .logs(request)
                        .await
                        .send(&self.counts, |request| self.forwarder.logs(request))
                        .await
                })
                .await
            }
            OtlpRequest::Traces(mut request) => {
                within_deadline(deadline, async {
                    self.envelope.stamp_traces(&mut request);
                    self.sanitizer
                        .traces(request)
                        .await
                        .send(&self.counts, |request| self.forwarder.traces(request))
                        .await
                })
                .await
            }
            OtlpRequest::Metrics(mut request) => {
                within_deadline(deadline, async {
                    self.envelope.stamp_metrics(&mut request);
                    self.sanitizer
                        .metrics(request)
                        .await
                        .send(&self.counts, |request| self.forwarder.metrics(request))
                        .await
                })
                .await
            }
        }
    }
}

/// Forwards each spooled OTLP request on `spooled`, oldest first, until cancelled or until the
/// spool's reader stops. Each is retried with the delivery's backoff while a retry can pass and
/// its file deleted once the collector takes it; one the collector refuses for good stays in its
/// file for the next start, which sends it again, and its records are counted held.
pub(crate) async fn resend(
    forwarder: Arc<OtlpForwarder>,
    mut spooled: mpsc::Receiver<SpooledRequest>,
    cancel: CancellationToken,
) -> Result<(), AgentError> {
    loop {
        let next = tokio::select! {
            () = cancel.cancelled() => return Ok(()),
            next = spooled.recv() => next,
        };
        let Some(SpooledRequest { path, request }) = next else {
            return Ok(());
        };
        // Each attempt sends a copy, because the forward stamps and sanitizes it in place.
        let resending = (|| forwarder.forward(request.clone(), DEADLINE))
            .retry(deliver::backoff())
            .when(ForwardError::is_retryable);
        let resent = tokio::select! {
            () = cancel.cancelled() => return Ok(()),
            resent = resending => resent,
        };
        match resent {
            Ok(()) => {
                spool::remove(&path).await;
            }
            Err(error) => {
                forwarder.counts.count_held(request.record_count());
                // Only the path and the status: a refused record's content never reaches a log.
                error!(
                    path = %path.display(),
                    code = ?error.code(),
                    "the collector refused a spooled OTLP request for good; kept until the agent \
                     restarts"
                );
            }
        }
    }
}

/// The data points of `metric`, each a record in raw.
fn data_point_count(metric: &Metric) -> usize {
    match &metric.data {
        Some(metric::Data::Gauge(gauge)) => gauge.data_points.len(),
        Some(metric::Data::Sum(sum)) => sum.data_points.len(),
        Some(metric::Data::Histogram(histogram)) => histogram.data_points.len(),
        Some(metric::Data::ExponentialHistogram(histogram)) => histogram.data_points.len(),
        Some(metric::Data::Summary(summary)) => summary.data_points.len(),
        None => 0,
    }
}

/// Serves OTLP/gRPC on `listener` until cancelled.
pub(crate) async fn grpc(
    listener: TcpListener,
    passthrough: Arc<Passthrough>,
    limit_bytes: usize,
    cancel: CancellationToken,
) -> Result<(), AgentError> {
    let port = listener.local_addr().map_or(0, |address| address.port());
    let receiver = Grpc(passthrough);
    // shortcut: tonic refuses a request above `limit_bytes` before the handler runs, so gRPC
    // refusals aren't logged; count them with a tower layer when pipeline-health shows them.
    Server::builder()
        .add_service(
            LogsServiceServer::new(receiver.clone())
                .accept_compressed(CompressionEncoding::Gzip)
                .max_decoding_message_size(limit_bytes),
        )
        .add_service(
            TraceServiceServer::new(receiver.clone())
                .accept_compressed(CompressionEncoding::Gzip)
                .max_decoding_message_size(limit_bytes),
        )
        .add_service(
            MetricsServiceServer::new(receiver)
                .accept_compressed(CompressionEncoding::Gzip)
                .max_decoding_message_size(limit_bytes),
        )
        .serve_with_incoming_shutdown(TcpIncoming::from(listener), cancel.cancelled_owned())
        .await
        .map_err(|source| AgentError::Serve {
            port,
            source: source.into(),
        })
}

#[derive(Clone, Debug)]
struct Grpc(Arc<Passthrough>);

#[tonic::async_trait]
impl LogsService for Grpc {
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<GrpcResponse<ExportLogsServiceResponse>, Status> {
        self.0
            .export(OtlpRequest::Logs(request.into_inner()))
            .await
            .map_err(|error| error.grpc_status())?;
        Ok(GrpcResponse::new(ExportLogsServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl TraceService for Grpc {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<GrpcResponse<ExportTraceServiceResponse>, Status> {
        self.0
            .export(OtlpRequest::Traces(request.into_inner()))
            .await
            .map_err(|error| error.grpc_status())?;
        Ok(GrpcResponse::new(ExportTraceServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl MetricsService for Grpc {
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<GrpcResponse<ExportMetricsServiceResponse>, Status> {
        self.0
            .export(OtlpRequest::Metrics(request.into_inner()))
            .await
            .map_err(|error| error.grpc_status())?;
        Ok(GrpcResponse::new(ExportMetricsServiceResponse::default()))
    }
}

/// Serves OTLP/HTTP (protobuf or JSON) on `listener` until cancelled.
pub(crate) async fn http(
    listener: TcpListener,
    passthrough: Arc<Passthrough>,
    limit_bytes: usize,
    cancel: CancellationToken,
) -> Result<(), AgentError> {
    let port = listener.local_addr().map_or(0, |address| address.port());
    axum::serve(listener, router(passthrough, limit_bytes, port))
        .with_graceful_shutdown(cancel.cancelled_owned())
        .await
        .map_err(|source| AgentError::Serve {
            port,
            source: source.into(),
        })
}

#[derive(Clone)]
struct HttpState {
    passthrough: Arc<Passthrough>,
    port: u16,
}

pub(crate) fn router(passthrough: Arc<Passthrough>, limit_bytes: usize, port: u16) -> Router {
    Router::new()
        .route(
            "/v1/logs",
            post(
                |State(state): State<HttpState>, headers: HeaderMap, body| async move {
                    export(&state, &headers, body, |request| {
                        state.passthrough.export(OtlpRequest::Logs(request))
                    })
                    .await
                },
            ),
        )
        .route(
            "/v1/traces",
            post(
                |State(state): State<HttpState>, headers: HeaderMap, body| async move {
                    export(&state, &headers, body, |request| {
                        state.passthrough.export(OtlpRequest::Traces(request))
                    })
                    .await
                },
            ),
        )
        .route(
            "/v1/metrics",
            post(
                |State(state): State<HttpState>, headers: HeaderMap, body| async move {
                    export(&state, &headers, body, |request| {
                        state.passthrough.export(OtlpRequest::Metrics(request))
                    })
                    .await
                },
            ),
        )
        .layer(DefaultBodyLimit::max(limit_bytes))
        // Outside the limit, so the limit applies to the decompressed body.
        .layer(RequestDecompressionLayer::new())
        .layer(middleware::from_fn(refuse_web_page))
        .with_state(HttpState { passthrough, port })
}

/// Refuses a request with an `Origin` header, which a browser adds to every POST a web page sends
/// and no harness does: a site open in the user's browser could otherwise store made-up records,
/// since a page may post to this machine without reading the answer.
pub(crate) async fn refuse_web_page(request: HttpRequest, next: Next) -> Response {
    if request.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

/// Decodes one OTLP/HTTP request, exports it and answers in the request's encoding.
async fn export<T, F>(
    state: &HttpState,
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
    forward: impl FnOnce(T) -> F,
) -> Response
where
    T: Message + Default + DeserializeOwned,
    F: Future<Output = Result<(), ExportError>>,
{
    let body = match body {
        Ok(body) => body,
        Err(rejection) => {
            let status = rejection.status();
            if status == StatusCode::PAYLOAD_TOO_LARGE {
                debug!(port = state.port, "OTLP request refused as too large");
            }
            return status.into_response();
        }
    };
    let json = headers
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"application/json"));
    let request = if json {
        serde_json::from_slice::<T>(&body).ok()
    } else {
        T::decode(body).ok()
    };
    let Some(request) = request else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match forward(request).await {
        // Every export response is empty: zero protobuf bytes, or `{}`.
        Ok(()) if json => ([(header::CONTENT_TYPE, "application/json")], "{}").into_response(),
        Ok(()) => ([(header::CONTENT_TYPE, "application/x-protobuf")], "").into_response(),
        Err(error) => error.http_status().into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exporters_get_unavailable_for_what_a_retry_can_pass_and_never_the_collectors_message() {
        use crate::tests::SECRET;
        let refused =
            |code| ExportError::Refused(Status::new(code, format!("bad record {SECRET}")));
        // Each class: the collector's low disk, a full spool, too large, malformed, and any other
        // refusal for good.
        let cases = [
            (
                ExportError::DiskLow,
                Code::Unavailable,
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                ExportError::Unspooled,
                Code::Unavailable,
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                refused(Code::ResourceExhausted),
                Code::ResourceExhausted,
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            (
                refused(Code::InvalidArgument),
                Code::InvalidArgument,
                StatusCode::BAD_REQUEST,
            ),
            (
                refused(Code::Internal),
                Code::Internal,
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                refused(Code::PermissionDenied),
                Code::PermissionDenied,
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                refused(Code::Unimplemented),
                Code::Unimplemented,
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        ];
        for (error, code, http) in cases {
            let status = error.grpc_status();
            assert_eq!(
                (status.code(), error.http_status()),
                (code, http),
                "{error:?}"
            );
            assert!(!status.message().contains(SECRET), "{error:?}");
        }
    }
}
