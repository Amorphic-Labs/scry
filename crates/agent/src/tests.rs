//! The agent end to end against a fake collector, on ephemeral loopback ports.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode, header};
use flate2::Compression;
use flate2::write::GzEncoder;
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_client::LogsServiceClient;
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::{
    LogsService, LogsServiceServer,
};
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_client::MetricsServiceClient;
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_server::{
    MetricsService, MetricsServiceServer,
};
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsServiceRequest, ExportMetricsServiceResponse,
};
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_client::TraceServiceClient;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::{
    TraceService, TraceServiceServer,
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::metrics::v1::{
    ExponentialHistogram, ExponentialHistogramDataPoint, Gauge, Histogram, HistogramDataPoint,
    Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum, Summary, SummaryDataPoint, metric,
    number_data_point,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::span::Event;
use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Span};
use prost::Message;
use rustix::fs::{AtFlags, CWD, StatxFlags, statx};
use scry_pipeline::{
    AgentCursor, Captured, Connector, DatabaseCursor, Detection, FileContext, FileFingerprint,
    Harness, HarnessDef, HookSurface, HostContext, JsonlTail, Linker, NativeIds, Normalizer,
    OtlpSurface, Position, RawRecord, RootSpec, Roots, Source, SourceCtx, SourceDescriptor,
    SourceError, SurfaceSpec, TelemetryPlan, VersionRanges, async_trait, envelope,
};
use scry_sanitizer::{HOST_SECRET, Policy, SecretFingerprint};
use scry_schema::{ExtId, TenantId};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tonic::codec::CompressionEncoding;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;
use tonic::{Code, Request, Response, Status};
use tower::ServiceExt;

use super::*;
use crate::deliver::{HeldRetry, Kept, Queued};
use crate::disk::RECORD_FREE_BYTES_MIN;
use crate::envelope::string_attribute;
use crate::forward::{CollectorToken, DEADLINE, ForwardError, Forwarder, split_logs};
use crate::hook::tests::{file_count, headers};
use crate::receive::{OtlpRequest, SpooledRequest};
use crate::report::{Counts, OtlpSignal, ValuesByRule};
use crate::spool::POLL;
use crate::state::CURSOR_FILE;
use crate::tail::Line;

pub(crate) const TENANT: &str = "0b1d6f5e-3c2a-4f7b-9e8d-1a2b3c4d5e6f";
/// The harness-owned file context key `TestHarness` sets.
pub(crate) const MODE: &str = "test.mode";
/// A synthetic AWS access key id, shaped like the real ones; no account has it.
pub(crate) const SECRET: &str = "AKIAQ3EGXT7RLM2NWJ5P";

/// A harness with one transcript surface (`<home>/transcripts/*.jsonl`) and one OTLP surface.
/// A line `version <v>` sets the file's harness version, and `mode <m>` its harness-owned
/// `test.mode`.
pub(crate) struct TestHarness {
    def: HarnessDef,
    /// Called with each line `file_context` sees, before the line is sent.
    on_line: Box<OnLine>,
}

type OnLine = dyn Fn(&[u8]) + Send + Sync;

impl TestHarness {
    pub(crate) fn new() -> Self {
        Self::with_on_line(|_| {})
    }

    pub(crate) fn with_on_line(on_line: impl Fn(&[u8]) + Send + Sync + 'static) -> Self {
        let def = HarnessDef {
            kind: "test".parse().expect("valid kind"),
            surfaces: Box::new([
                SurfaceSpec::JsonlTail(JsonlTail {
                    stream: "test.transcript".parse().expect("valid stream"),
                    root: RootSpec {
                        env: "SCRY_TEST_ROOT".into(),
                        default: PathBuf::from("transcripts"),
                    },
                    pattern: "*.jsonl".into(),
                }),
                SurfaceSpec::Otlp(OtlpSurface {
                    stream: "test.otel".parse().expect("valid stream"),
                    service_names: Box::new(["test-harness".into()]),
                }),
                SurfaceSpec::Hook(HookSurface {
                    stream: "test.hook".parse().expect("valid stream"),
                }),
            ]),
            binaries: Box::new([]),
            versions: VersionRanges::single(Box::new([])),
        };
        Self {
            def,
            on_line: Box::new(on_line),
        }
    }

    /// The harness with a second transcript surface, `<home>/archive/*.jsonl`, where its
    /// transcripts move once finished, as Codex archives a rollout.
    pub(crate) fn with_archive() -> Self {
        let mut harness = Self::new();
        let mut surfaces = harness.def.surfaces.into_vec();
        surfaces.push(SurfaceSpec::JsonlTail(JsonlTail {
            stream: "test.transcript".parse().expect("valid stream"),
            root: RootSpec {
                env: "SCRY_TEST_ARCHIVE_ROOT".into(),
                default: PathBuf::from("archive"),
            },
            pattern: "*.jsonl".into(),
        }));
        harness.def.surfaces = surfaces.into_boxed_slice();
        harness
    }
}

#[async_trait]
impl Harness for TestHarness {
    fn def(&self) -> &HarnessDef {
        &self.def
    }

    fn file_context(&self, _surface: &JsonlTail, line: &[u8], ctx: &mut FileContext) {
        (self.on_line)(line);
        let version = line
            .strip_prefix(b"version ")
            .and_then(|version| std::str::from_utf8(version).ok()?.parse().ok());
        if let Some(version) = version {
            ctx.set_harness_version(version);
        }
        if let Some(mode) = line.strip_prefix(b"mode ") {
            let key = MODE.parse().expect("a valid key");
            ctx.set(key, String::from_utf8_lossy(mode).into_owned());
        }
    }

    fn ids(&self, _raw: &RawRecord) -> NativeIds {
        NativeIds::default()
    }

    fn sources(&self, _roots: &Roots) -> Vec<Box<dyn Source>> {
        Vec::new()
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        Vec::new()
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        Vec::new()
    }

    async fn detect(&self, _host: &HostContext) -> Detection {
        Detection::default()
    }

    fn telemetry_plan(&self, _host: &HostContext, _detection: &Detection) -> TelemetryPlan {
        TelemetryPlan::default()
    }
}

/// The stream `TestConnector`'s source reads from a database.
const DATABASE_STREAM: &str = "test-db.rows";

/// A connector whose one source emits `rows` from a database, then waits to be stopped. Each
/// run's resume list is kept in `resumed`.
struct TestConnector {
    id: ExtId,
    resumed: Arc<Mutex<Vec<Vec<AgentCursor>>>>,
    collector: Collector,
    /// The rows its source emits, as (body, watermark), one per refused batch.
    rows: &'static [(&'static str, &'static str)],
}

impl Connector for TestConnector {
    fn id(&self) -> &ExtId {
        &self.id
    }

    fn sources(&self, _roots: &Roots) -> Vec<Box<dyn Source>> {
        vec![Box::new(DatabaseRows {
            descriptor: SourceDescriptor {
                streams: Box::new([DATABASE_STREAM.parse().expect("a valid stream")]),
            },
            resumed: Arc::clone(&self.resumed),
            collector: self.collector.clone(),
            rows: self.rows,
        })]
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        Vec::new()
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        Vec::new()
    }
}

struct DatabaseRows {
    descriptor: SourceDescriptor,
    collector: Collector,
    resumed: Arc<Mutex<Vec<Vec<AgentCursor>>>>,
    rows: &'static [(&'static str, &'static str)],
}

#[async_trait]
impl Source for DatabaseRows {
    fn descriptor(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    async fn run(&self, ctx: SourceCtx) -> Result<(), SourceError> {
        self.resumed
            .lock()
            .expect("not poisoned")
            .push(ctx.resume().to_vec());
        for (index, &(body, watermark)) in self.rows.iter().enumerate() {
            if index > 0 {
                // Two rows in one rejected batch would never exercise the next delivery.
                eventually("the preceding refusal", || {
                    self.collector.refused() >= index
                })
                .await;
            }
            let record = Captured {
                stream: DATABASE_STREAM.parse().expect("a valid stream"),
                body: body.as_bytes().into(),
                position: Position::Database {
                    partition: Some("first".into()),
                    watermark: watermark.into(),
                },
                attributes: BTreeMap::new(),
            };
            ctx.emit(record).await.map_err(SourceError::new)?;
        }
        ctx.cancellation().cancelled().await;
        Ok(())
    }
}

/// How the fake collector answers.
#[derive(Clone, Copy, Debug)]
enum Mode {
    Accept,
    /// `UNAVAILABLE`, as under memory pressure.
    Refuse,
    /// Never answers while the mode stays; then answers by the new one.
    Hang,
    /// `RESOURCE_EXHAUSTED` for a request above this many encoded bytes.
    RejectAbove(usize),
    /// `INVALID_ARGUMENT`, which no retry passes, for a logs request holding this text.
    RejectHolding(&'static str),
    /// `UNAVAILABLE` for a logs request holding this text.
    BusyHolding(&'static str),
    /// Accepts after this pause.
    Slow(Duration),
    /// `UNAUTHENTICATED`, as for a token the collector doesn't hold, for a logs request holding
    /// this text.
    RefuseTokenHolding(&'static str),
}

#[derive(Debug, Default)]
struct InFlight {
    now: usize,
    most: usize,
    large: bool,
    /// Whether a request above 4 MiB was ever in flight beside another.
    large_overlapped: bool,
}

#[derive(Debug)]
struct Received {
    mode: watch::Sender<Mode>,
    /// When each refusal was answered.
    refusals: Vec<std::time::Instant>,
    in_flight: InFlight,
    /// Each request's `authorization` header, in arrival order.
    authorizations: Vec<Option<String>>,
    logs: Vec<ExportLogsServiceRequest>,
    traces: Vec<ExportTraceServiceRequest>,
    metrics: Vec<ExportMetricsServiceRequest>,
}

impl Received {
    /// Counts a request of `size` bytes in flight; the mode it is answered by.
    fn enter(&mut self, size: usize) -> Mode {
        let large = size > forward::REQUEST_CAP;
        let in_flight = &mut self.in_flight;
        in_flight.now += 1;
        in_flight.most = in_flight.most.max(in_flight.now);
        in_flight.large_overlapped |= in_flight.now > 1 && (large || in_flight.large);
        in_flight.large |= large;
        *self.mode.borrow()
    }

    fn leave(&mut self, size: usize) {
        self.in_flight.now -= 1;
        if size > forward::REQUEST_CAP {
            self.in_flight.large = false;
        }
    }
}

/// A fake collector that records what it accepted.
#[derive(Clone, Debug)]
struct Collector(Arc<Mutex<Received>>);

impl Collector {
    async fn start(mode: Mode) -> (Self, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        Self::start_on(listener, mode)
    }

    /// A collector answering on `listener`.
    fn start_on(listener: TcpListener, mode: Mode) -> (Self, SocketAddr) {
        let collector = Self(Arc::new(Mutex::new(Received {
            mode: watch::Sender::new(mode),
            refusals: Vec::new(),
            in_flight: InFlight::default(),
            authorizations: Vec::new(),
            logs: Vec::new(),
            traces: Vec::new(),
            metrics: Vec::new(),
        })));
        let address = listener.local_addr().expect("bound");
        // The collector's receiver takes up to 8 MiB.
        let limit = forward::COLLECTOR_LIMIT;
        let server = Server::builder()
            .add_service(LogsServiceServer::new(collector.clone()).max_decoding_message_size(limit))
            .add_service(
                TraceServiceServer::new(collector.clone()).max_decoding_message_size(limit),
            )
            .add_service(
                MetricsServiceServer::new(collector.clone()).max_decoding_message_size(limit),
            )
            .serve_with_incoming(TcpIncoming::from(listener));
        tokio::spawn(server);
        (collector, address)
    }

    fn set(&self, mode: Mode) {
        self.0.lock().expect("not poisoned").mode.send_replace(mode);
    }

    fn refused(&self) -> usize {
        self.0.lock().expect("not poisoned").refusals.len()
    }

    /// Counts a refusal and when it was answered.
    fn refuse(&self) {
        #[expect(
            clippy::disallowed_methods,
            reason = "the tests time the pauses between a held file's retries"
        )]
        let now = std::time::Instant::now();
        self.0.lock().expect("not poisoned").refusals.push(now);
    }

    /// The pauses between consecutive refusals, from the one at `from` on.
    fn pauses_between_refusals(&self, from: usize) -> Vec<Duration> {
        let received = self.0.lock().expect("not poisoned");
        received.refusals[from..]
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .collect()
    }

    /// Notes `request`'s `authorization` header.
    fn note_authorization<T>(&self, request: &Request<T>) {
        let authorization = request
            .metadata()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        self.0
            .lock()
            .expect("not poisoned")
            .authorizations
            .push(authorization);
    }

    fn records(&self) -> Vec<(Resource, LogRecord)> {
        let received = self.0.lock().expect("not poisoned");
        received
            .logs
            .iter()
            .flat_map(|request| &request.resource_logs)
            .flat_map(|resource| {
                let r = resource.resource.clone().unwrap_or_default();
                resource
                    .scope_logs
                    .iter()
                    .flat_map(|scope| &scope.log_records)
                    .map(move |record| (r.clone(), record.clone()))
            })
            .collect()
    }

    fn bodies(&self) -> Vec<String> {
        self.records()
            .iter()
            .map(|(_, record)| body(record).unwrap_or_default())
            .collect()
    }

    /// Answers by the mode, counting the requests in flight; a request that passes is
    /// recorded.
    async fn answer(&self, size: usize, holds: impl Fn(&str) -> bool) -> Result<(), Status> {
        let mode = self.0.lock().expect("not poisoned").enter(size);
        let answer = self.answer_by(mode, size, holds).await;
        self.0.lock().expect("not poisoned").leave(size);
        answer
    }

    async fn answer_by(
        &self,
        mode: Mode,
        size: usize,
        holds: impl Fn(&str) -> bool,
    ) -> Result<(), Status> {
        match mode {
            Mode::Refuse => {
                self.refuse();
                Err(Status::unavailable("busy"))
            }
            Mode::Hang => {
                let mut modes = self.0.lock().expect("not poisoned").mode.subscribe();
                let mode = *modes
                    .wait_for(|mode| !matches!(mode, Mode::Hang))
                    .await
                    .expect("collector still running");
                Box::pin(self.answer_by(mode, size, holds)).await
            }
            Mode::RejectAbove(limit) if size > limit => {
                Err(Status::resource_exhausted("too large"))
            }
            Mode::RejectHolding(text) if holds(text) => {
                self.refuse();
                Err(Status::invalid_argument("rejected"))
            }
            Mode::BusyHolding(text) if holds(text) => {
                self.refuse();
                Err(Status::unavailable("busy"))
            }
            Mode::Slow(pause) => {
                // test-wait: simulate the collector latency the sender measures.
                tokio::time::sleep(pause).await;
                Ok(())
            }
            Mode::RefuseTokenHolding(text) if holds(text) => {
                self.refuse();
                Err(Status::unauthenticated("unknown token"))
            }
            Mode::Accept
            | Mode::RejectAbove(_)
            | Mode::RejectHolding(_)
            | Mode::BusyHolding(_)
            | Mode::RefuseTokenHolding(_) => Ok(()),
        }
    }
}

#[tonic::async_trait]
impl LogsService for Collector {
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        self.note_authorization(&request);
        let request = request.into_inner();
        let holds = |text: &str| {
            request
                .resource_logs
                .iter()
                .flat_map(|resource| &resource.scope_logs)
                .flat_map(|scope| &scope.log_records)
                .filter_map(body)
                .any(|body| body.contains(text))
        };
        self.answer(request.encoded_len(), holds).await?;
        self.0.lock().expect("not poisoned").logs.push(request);
        Ok(Response::new(ExportLogsServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl TraceService for Collector {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        self.note_authorization(&request);
        let request = request.into_inner();
        self.answer(request.encoded_len(), |_| false).await?;
        self.0.lock().expect("not poisoned").traces.push(request);
        Ok(Response::new(ExportTraceServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl MetricsService for Collector {
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        self.note_authorization(&request);
        let request = request.into_inner();
        self.answer(request.encoded_len(), |_| false).await?;
        self.0.lock().expect("not poisoned").metrics.push(request);
        Ok(Response::new(ExportMetricsServiceResponse::default()))
    }
}

/// A running agent and its receivers' addresses.
struct Agent {
    states: Arc<crate::SessionStates>,
    grpc: SocketAddr,
    http: SocketAddr,
    hook: SocketAddr,
    cancel: CancellationToken,
    task: JoinHandle<Result<(), AgentError>>,
}

impl Agent {
    async fn start(collector: SocketAddr, state_dir: &Path, home: &Path) -> Self {
        Self::start_with(collector, state_dir, home, HeldRetry::default()).await
    }

    async fn start_with(
        collector: SocketAddr,
        state_dir: &Path,
        home: &Path,
        held_retry: HeldRetry,
    ) -> Self {
        Self::start_with_harness_and_connectors(
            collector,
            state_dir,
            home,
            held_retry,
            TestHarness::new(),
            Vec::new(),
        )
        .await
    }

    /// An agent whose free-space guard reads `queue_disk`.
    async fn start_with_disk(
        collector: SocketAddr,
        state_dir: &Path,
        home: &Path,
        queue_disk: FreeBytesReader,
    ) -> Self {
        let runtime = Self::runtime(collector, state_dir, home, TestHarness::new(), Vec::new());
        let hook = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        ReceivingAgent::start(runtime, hook)
            .await
            .run_until_forwarding(HeldRetry::default(), Some(queue_disk))
            .await
    }

    async fn start_with_harness_and_connectors(
        collector: SocketAddr,
        state_dir: &Path,
        home: &Path,
        held_retry: HeldRetry,
        harness: TestHarness,
        connectors: Vec<Arc<dyn Connector>>,
    ) -> Self {
        let runtime = Self::runtime(collector, state_dir, home, harness, connectors);
        Self::start_runtime(runtime, held_retry).await
    }

    /// The runtime of an agent whose free-space guards are off, with `state_dir` its state folder
    /// and scry's.
    fn runtime(
        collector: SocketAddr,
        state_dir: &Path,
        home: &Path,
        harness: TestHarness,
        connectors: Vec<Arc<dyn Connector>>,
    ) -> Runtime {
        Runtime {
            collector,
            state_dir: state_dir.to_owned(),
            scry_state_dir: state_dir.to_owned(),
            harnesses: vec![Arc::new(harness)],
            connectors,
            roots: Roots::new(home.to_owned(), |_| None, None),
            receive_limit_bytes: AgentConfig::default().receive_limit_bytes,
            expiry: None,
            deleted_sessions: Arc::default(),
            state_disk: None,
            build: None,
            host_name: None,
        }
    }

    /// An agent serving `runtime` on ephemeral loopback ports, reporting every 100 ms.
    async fn start_runtime(runtime: Runtime, held_retry: HeldRetry) -> Self {
        let hook = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        Self::start_runtime_with_hook(runtime, held_retry, hook).await
    }

    /// An agent serving `runtime` with its hook receiver on `hook` and its other receivers on
    /// ephemeral loopback ports, reporting every 100 ms.
    async fn start_runtime_with_hook(
        runtime: Runtime,
        held_retry: HeldRetry,
        hook: TcpListener,
    ) -> Self {
        ReceivingAgent::start(runtime, hook)
            .await
            .run_until_forwarding(held_retry, None)
            .await
    }

    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.expect("no panic").expect("stops cleanly");
    }
}

/// An agent whose receivers serve before it runs, as while `scry up` starts the stores.
struct ReceivingAgent {
    receiving: Receiving,
    grpc: SocketAddr,
    http: SocketAddr,
    hook: SocketAddr,
    cancel: CancellationToken,
}

impl ReceivingAgent {
    /// The receivers of an agent serving `runtime`, the hook's on `hook` and the others on
    /// ephemeral loopback ports.
    async fn start(runtime: Runtime, hook: TcpListener) -> Self {
        let grpc = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let http = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let grpc_address = grpc.local_addr().expect("bound");
        let http_address = http.local_addr().expect("bound");
        let hook_address = hook.local_addr().expect("bound");
        let cancel = CancellationToken::new();
        let listeners = Listeners { grpc, http, hook };
        let receiving = start(runtime, listeners, &cancel).await.expect("starts");
        Self {
            receiving,
            grpc: grpc_address,
            http: http_address,
            hook: hook_address,
            cancel,
        }
    }

    /// [`Self::run_on_queue_disk`], once its receivers forward.
    async fn run_until_forwarding(
        self,
        held_retry: HeldRetry,
        queue_disk: Option<FreeBytesReader>,
    ) -> Agent {
        let passthrough = Arc::clone(&self.receiving.passthrough);
        let agent = self.run_on_queue_disk(held_retry, queue_disk);
        eventually("the receivers forward", || passthrough.is_forwarding()).await;
        agent
    }

    /// Runs the agent for [`TENANT`] with its queue disk's guard off, reporting every 100 ms.
    fn run(self, held_retry: HeldRetry) -> Agent {
        self.run_on_queue_disk(held_retry, None)
    }

    /// Runs the agent for [`TENANT`], its queue disk's guard reading `queue_disk`, reporting
    /// every 100 ms.
    fn run_on_queue_disk(
        self,
        held_retry: HeldRetry,
        queue_disk: Option<FreeBytesReader>,
    ) -> Agent {
        self.run_under(Policy::local(), held_retry, queue_disk)
    }

    /// Runs the agent for [`TENANT`], tagging secrets under `policy`, its queue disk's guard
    /// reading `queue_disk`, reporting every 100 ms.
    fn run_under(
        self,
        policy: Policy,
        held_retry: HeldRetry,
        queue_disk: Option<FreeBytesReader>,
    ) -> Agent {
        let tenant = TENANT.parse().expect("valid tenant");
        let pacing = Pacing {
            open_files: tail::budget_for(None),
            held_retry,
            cursor_save: Duration::ZERO,
            report_interval: Duration::from_millis(100),
        };
        let states = Arc::clone(self.receiving.states());
        let serving =
            self.receiving
                .serve(tenant, test_token(), Arc::new(policy), queue_disk, pacing);
        Agent {
            states,
            grpc: self.grpc,
            http: self.http,
            hook: self.hook,
            cancel: self.cancel,
            task: tokio::spawn(serving),
        }
    }
}

/// The collector token every test agent shows; no fake collector checks it.
fn test_token() -> CollectorToken {
    CollectorToken::new("test-token").expect("a valid token")
}

/// A forwarder to `collector` whose disk is never low.
pub(crate) fn forwarder(collector: SocketAddr) -> Forwarder {
    forwarder_reading(collector, &watch::Sender::new(u64::MAX))
}

/// A forwarder to `collector` whose disk has `free_bytes` free.
fn forwarder_reading(collector: SocketAddr, free_bytes: &watch::Sender<u64>) -> Forwarder {
    Forwarder::new(
        collector,
        test_token(),
        free_bytes.subscribe(),
        Arc::default(),
    )
}

#[tokio::test]
async fn the_collector_token_never_shows_in_debug_output() {
    // Built at run time, as a token never appears in the source.
    let token = format!("{}-{}", "synthetic", "collector-token");
    let collector_token = CollectorToken::new(&token).expect("a valid token");
    let forwarder = Forwarder::new(
        "127.0.0.1:9".parse().expect("an address"),
        collector_token.clone(),
        watch::Sender::new(u64::MAX).subscribe(),
        Arc::default(),
    );
    for debug in [format!("{collector_token:?}"), format!("{forwarder:?}")] {
        assert!(!debug.contains(&token), "{debug}");
    }
}

/// Waits up to 30 s for `done`.
pub(crate) async fn eventually(what: &str, done: impl Fn() -> bool) {
    for _ in 0..600 {
        if done() {
            return;
        }
        // test-wait: poll the condition for at most 600 attempts.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Waits for every tailer to finish a listing begun after this call.
async fn next_listing(agent: &Agent) {
    let mut listings = agent.states.listings.subscribe();
    let before = listings.borrow().clone();
    // The first completion may belong to a listing already in flight.
    for round in 1..=2 {
        agent.states.relist.send_replace(());
        tokio::time::timeout(
            Duration::from_secs(30),
            listings.wait_for(|counts| {
                !counts.is_empty()
                    && counts.iter().all(|(path, &count)| {
                        count >= before.get(path).copied().unwrap_or_default() + round
                    })
            }),
        )
        .await
        .expect("all tailers listed")
        .expect("the agent is running");
    }
}

fn body(record: &LogRecord) -> Option<String> {
    match record.body.as_ref()?.value.as_ref()? {
        any_value::Value::StringValue(text) => Some(text.clone()),
        _ => None,
    }
}

fn attribute<'a>(attributes: &'a [KeyValue], key: &str) -> Option<&'a any_value::Value> {
    attributes
        .iter()
        .find(|attribute| attribute.key == key)?
        .value
        .as_ref()?
        .value
        .as_ref()
}

/// The string value of the attribute `key`, if it has one.
pub(crate) fn text(attributes: &[KeyValue], key: &str) -> Option<String> {
    match attribute(attributes, key)? {
        any_value::Value::StringValue(text) => Some(text.clone()),
        _ => None,
    }
}

fn int(attributes: &[KeyValue], key: &str) -> Option<i64> {
    match attribute(attributes, key)? {
        any_value::Value::IntValue(value) => Some(*value),
        _ => None,
    }
}

pub(crate) fn log_request(service: &str, bodies: &[&str]) -> ExportLogsServiceRequest {
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![string_attribute("service.name", service)],
                ..Resource::default()
            }),
            scope_logs: vec![ScopeLogs {
                log_records: bodies
                    .iter()
                    .map(|body| LogRecord {
                        body: Some(AnyValue {
                            value: Some(any_value::Value::StringValue((*body).to_owned())),
                        }),
                        ..LogRecord::default()
                    })
                    .collect(),
                ..ScopeLogs::default()
            }],
            ..ResourceLogs::default()
        }],
    }
}

/// The offset the cursor file holds for `file`, if any.
async fn cursor(state_dir: &Path, file: &Path) -> Option<u64> {
    let cursors = CursorFile::load(state_dir).await.expect("readable");
    cursors
        .subscribe_files()
        .borrow()
        .iter()
        .find(|cursor| cursor.path == file)
        .map(|cursor| cursor.offset)
}

fn transcript(home: &Path, name: &str) -> PathBuf {
    let folder = home.join("transcripts");
    std::fs::create_dir_all(&folder).expect("creates");
    folder.join(name)
}

/// `text`, zstd-compressed, as Codex compresses a cold rollout.
pub(crate) fn compress(text: &str) -> Vec<u8> {
    zstd::encode_all(text.as_bytes(), 0).expect("compresses")
}

pub(crate) fn append(path: &Path, text: &str) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("opens");
    file.write_all(text.as_bytes()).expect("writes");
}

#[test]
fn every_key_has_a_default() {
    let config: AgentConfig = toml::from_str("").expect("an empty section parses");
    assert_eq!(config, AgentConfig::default());
    assert_eq!(config.receive_limit_bytes, 16_777_216);
    let config: AgentConfig = toml::from_str("otlp_grpc_port = 14317").expect("parses");
    assert_eq!(config.otlp_grpc_port, 14317);
    assert!(toml::from_str::<AgentConfig>("otlp_port = 1").is_err());
}

#[tokio::test]
async fn a_second_small_batch_waits_a_full_interval_after_a_slow_delivery() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Hang).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    let file = transcript(home.path(), "slow.jsonl");
    append(&file, "first\n");
    eventually("the first export", || {
        collector.0.lock().expect("not poisoned").in_flight.now == 1
    })
    .await;
    append(&file, "second\n");
    // test-wait: hold the first delivery past a full batch interval.
    tokio::time::sleep(Duration::from_millis(1500)).await;

    #[expect(
        clippy::disallowed_methods,
        reason = "time the pause after the collector resumes"
    )]
    let resumed = std::time::Instant::now();
    collector.set(Mode::Accept);
    eventually("both exports", || collector.bodies().len() == 2).await;
    assert!(resumed.elapsed() >= Duration::from_secs(1));
    assert_eq!(collector.bodies(), ["first", "second"]);
    agent.stop().await;
}

#[tokio::test]
async fn cursors_wait_for_the_collector_and_nothing_is_lost() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Refuse).await;
    let receiving = receiving_agent(address, state.path(), home.path()).await;
    let delivered = Arc::clone(receiving.receiving.delivery_notice());
    let agent = receiving
        .run_until_forwarding(HeldRetry::default(), None)
        .await;
    let file = transcript(home.path(), "s-1.jsonl");
    append(&file, "version 2.0.0\nline 1\nline 2\n");

    // While the collector refuses, the cursor stays where it was.
    eventually("a refusal", || collector.refused() >= 1).await;
    assert_eq!(cursor(state.path(), &file).await, None);
    assert!(
        tokio::time::timeout(Duration::ZERO, delivered.notified())
            .await
            .is_err()
    );

    // Once it accepts, every line arrives once, in order, and the cursor reaches the end.
    collector.set(Mode::Accept);
    eventually("the lines", || collector.bodies().len() == 3).await;
    assert_eq!(collector.bodies(), ["version 2.0.0", "line 1", "line 2"]);
    let len = std::fs::metadata(&file).expect("exists").len();
    cursor_reaches(state.path(), &file, len).await;
    tokio::time::timeout(Duration::from_secs(1), delivered.notified())
        .await
        .expect("wakes a scan");

    // Every record carries the envelope, its file, the file's identity, its offset and length,
    // and the read time only.
    let host = std::fs::read_to_string(state.path().join("host-id")).expect("host id");
    let mask = StatxFlags::INO | StatxFlags::BTIME;
    let stat = statx(CWD, &file, AtFlags::empty(), mask).expect("exists");
    let born = stat.stx_btime;
    let file_id = Some(format!(
        "{}:{}{:09}",
        stat.stx_ino, born.tv_sec, born.tv_nsec
    ));
    let records = collector.records();
    for (resource, record) in &records {
        let attributes = &resource.attributes;
        assert_eq!(
            text(attributes, envelope::TENANT_ID).as_deref(),
            Some(TENANT)
        );
        assert_eq!(
            text(attributes, envelope::STREAM).as_deref(),
            Some("test.transcript")
        );
        assert_eq!(text(attributes, envelope::HOST), Some(host.clone()));
        assert_eq!(
            text(attributes, envelope::HARNESS_VERSION).as_deref(),
            Some("2.0.0")
        );
        assert_eq!(
            text(&record.attributes, envelope::FILE),
            Some(file.to_string_lossy().into_owned())
        );
        assert_eq!(text(&record.attributes, envelope::FILE_ID), file_id);
        assert_eq!(record.time_unix_nano, 0);
        // After 2020-01-01: the read time, not a constant.
        assert!(record.observed_time_unix_nano > 1_577_836_800_000_000_000);
    }
    let offsets: Vec<_> = records
        .iter()
        .map(|(_, record)| int(&record.attributes, envelope::OFFSET))
        .collect();
    assert_eq!(offsets, [Some(0), Some(14), Some(21)]);
    let lengths: Vec<_> = records
        .iter()
        .map(|(_, record)| int(&record.attributes, envelope::LENGTH))
        .collect();
    assert_eq!(lengths, [Some(14), Some(7), Some(7)]);
    agent.stop().await;
}

#[tokio::test]
async fn a_source_record_is_forwarded_and_its_cursor_saved_only_once_acknowledged() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Refuse).await;
    let resumed = Arc::new(Mutex::new(Vec::new()));
    let start = || {
        let connector = TestConnector {
            id: "test-db".parse().expect("a valid id"),
            resumed: Arc::clone(&resumed),
            collector: collector.clone(),
            rows: &[("row 1", "w1")],
        };
        Agent::start_with_harness_and_connectors(
            address,
            state.path(),
            home.path(),
            HeldRetry::default(),
            TestHarness::new(),
            vec![Arc::new(connector)],
        )
    };
    let agent = start().await;

    // While the collector refuses, no cursor is saved.
    eventually("a refusal", || collector.refused() >= 1).await;
    let saved = CursorFile::load(state.path()).await.expect("readable");
    assert_eq!(saved.databases(), []);

    // Once it accepts, the record arrives with its stream and watermark, then the cursor.
    collector.set(Mode::Accept);
    eventually("the record", || collector.bodies() == ["row 1"]).await;
    let (resource, record) = &collector.records()[0];
    assert_eq!(
        text(&resource.attributes, envelope::STREAM).as_deref(),
        Some(DATABASE_STREAM)
    );
    assert_eq!(
        text(&record.attributes, envelope::CURSOR).as_deref(),
        Some("w1")
    );
    let acknowledged = DatabaseCursor {
        stream: DATABASE_STREAM.parse().expect("a valid stream"),
        partition: Some("first".into()),
        watermark: "w1".into(),
    };
    database_cursor_reaches(state.path(), &acknowledged).await;
    agent.stop().await;

    // A restart resumes the source from it.
    let agent = start().await;
    eventually("a second run", || {
        resumed.lock().expect("not poisoned").len() == 2
    })
    .await;
    assert_eq!(
        resumed.lock().expect("not poisoned").as_slice(),
        [vec![], vec![AgentCursor::Database(acknowledged)]]
    );
    agent.stop().await;
}

#[tokio::test]
async fn a_source_stream_the_collector_refuses_for_good_keeps_its_cursor_and_sends_nothing_more() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::RejectHolding("row 1")).await;
    let connector = TestConnector {
        id: "test-db".parse().expect("a valid id"),
        resumed: Arc::new(Mutex::new(Vec::new())),
        collector: collector.clone(),
        rows: &[("row 1", "w1"), ("row 2", "w2")],
    };
    let agent = Agent::start_with_harness_and_connectors(
        address,
        state.path(),
        home.path(),
        HeldRetry::default(),
        TestHarness::new(),
        vec![Arc::new(connector)],
    )
    .await;

    // The refused row's stream is given up: the next row is never sent, and no cursor saved.
    eventually("a refusal", || collector.refused() >= 1).await;
    // test-wait: observe that later rows stay unsent across batch intervals.
    tokio::time::sleep(Duration::from_millis(600)).await;
    agent.stop().await;
    assert_eq!(collector.bodies(), Vec::<String>::new());
    let saved = CursorFile::load(state.path()).await.expect("readable");
    assert_eq!(saved.databases(), []);
}

/// Waits up to 5 s for the cursor of `file` to reach `offset`.
async fn cursor_reaches(state_dir: &Path, file: &Path, offset: u64) {
    for _ in 0..100 {
        if cursor(state_dir, file).await == Some(offset) {
            return;
        }
        // test-wait: poll the acknowledged file offset within the bound.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(cursor(state_dir, file).await, Some(offset));
}

/// Waits up to 5 s for the saved database cursors to be `expected` alone.
async fn database_cursor_reaches(state_dir: &Path, expected: &DatabaseCursor) {
    for _ in 0..100 {
        let saved = CursorFile::load(state_dir).await.expect("readable");
        if saved.databases() == std::slice::from_ref(expected) {
            return;
        }
        // test-wait: poll the saved database watermark within the bound.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let saved = CursorFile::load(state_dir).await.expect("readable");
    assert_eq!(saved.databases(), std::slice::from_ref(expected));
}

#[tokio::test]
async fn files_in_one_batch_keep_their_own_resources() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let a = transcript(home.path(), "a.jsonl");
    let b = transcript(home.path(), "b.jsonl");
    append(&a, "version 1.0.0\na 1\n");
    append(&b, "version 2.0.0\nb 1\n");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    eventually("both files", || collector.bodies().len() == 4).await;
    assert_eq!(collector.0.lock().expect("not poisoned").logs.len(), 1);

    // Each record carries its own file's version.
    for (resource, record) in collector.records() {
        let file = text(&record.attributes, envelope::FILE).expect("a file");
        let version = if file == a.to_string_lossy() {
            "1.0.0"
        } else {
            "2.0.0"
        };
        assert_eq!(
            text(&resource.attributes, envelope::HARNESS_VERSION).as_deref(),
            Some(version)
        );
    }
    agent.stop().await;
}

#[tokio::test]
async fn a_file_refused_for_good_is_held_while_the_rest_flows() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::RejectHolding("poison")).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    let held = transcript(home.path(), "held.jsonl");
    let other = transcript(home.path(), "other.jsonl");
    append(&held, "poison 1\n");
    append(&other, "other 1\n");

    // The other file is delivered and acknowledged; the refused one keeps its cursor.
    eventually("the other file", || collector.bodies() == ["other 1"]).await;
    cursor_reaches(state.path(), &other, 8).await;
    assert_eq!(cursor(state.path(), &held).await, None);

    // Later lines of the other file and passthrough OTLP still flow; the held file waits.
    append(&held, "held 2\n");
    append(&other, "other 2\n");
    let mut client = LogsServiceClient::connect(format!("http://{}", agent.grpc))
        .await
        .expect("connects");
    client
        .export(log_request("test-harness", &["passthrough"]))
        .await
        .expect("accepted");
    eventually("the later records", || collector.bodies().len() == 3).await;
    next_listing(&agent).await;
    assert_eq!(collector.bodies().len(), 3);
    assert!(collector.bodies().iter().all(|body| !body.contains("held")));
    assert_eq!(cursor(state.path(), &held).await, None);

    // Once the collector takes it, the held file resumes in order and its cursor advances.
    collector.set(Mode::Accept);
    eventually("the held file", || collector.bodies().len() == 5).await;
    let bodies = collector.bodies();
    assert_eq!(bodies[3..], ["poison 1", "held 2"]);
    cursor_reaches(state.path(), &held, 16).await;
    agent.stop().await;
}

#[tokio::test]
async fn a_file_renamed_while_its_refused_export_is_pending_stays_held() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Hang).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    let file = transcript(home.path(), "a.jsonl");
    append(&file, "poison\n");
    eventually("the export", || {
        collector.0.lock().expect("not poisoned").in_flight.now == 1
    })
    .await;

    // Renamed within the pattern and written to while the export waits, then refused.
    let renamed = transcript(home.path(), "b.jsonl");
    std::fs::rename(&file, &renamed).expect("renames");
    append(&renamed, "later\n");
    next_listing(&agent).await;
    collector.set(Mode::RejectHolding("poison"));

    // The later line waits behind the refused one, and no cursor passes it.
    eventually("the hold", || collector.refused() == 2).await;
    next_listing(&agent).await;
    assert_eq!(collector.bodies(), Vec::<String>::new());
    assert_eq!(cursor(state.path(), &file).await, None);
    assert_eq!(cursor(state.path(), &renamed).await, None);
    agent.stop().await;

    // A restart sends both, in order.
    collector.set(Mode::Accept);
    let agent = Agent::start(address, state.path(), home.path()).await;
    eventually("the file", || collector.bodies().len() == 2).await;
    assert_eq!(collector.bodies(), ["poison", "later"]);
    cursor_reaches(state.path(), &renamed, 13).await;
    agent.stop().await;
}

#[tokio::test]
async fn a_held_file_archived_while_held_is_sent_once_released() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::RejectHolding("poison")).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    let held = transcript(home.path(), "held.jsonl");
    append(&held, "poison 1\n");
    eventually("the hold", || collector.refused() == 2).await;

    // Written to, then moved out of the pattern, as Codex archives a rollout.
    append(&held, "held 2\n");
    std::fs::create_dir_all(home.path().join("archived")).expect("creates");
    std::fs::rename(&held, home.path().join("archived/held.jsonl")).expect("renames");
    next_listing(&agent).await;

    // Once the collector takes it, every line arrives in order.
    collector.set(Mode::Accept);
    eventually("the held file", || collector.bodies().len() == 2).await;
    assert_eq!(collector.bodies(), ["poison 1", "held 2"]);
    cursor_reaches(state.path(), &held, 16).await;
    agent.stop().await;
}

#[tokio::test]
async fn a_file_moved_to_another_surface_while_running_resumes_from_its_acknowledged_cursor() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start_with_harness_and_connectors(
        address,
        state.path(),
        home.path(),
        HeldRetry::default(),
        TestHarness::with_archive(),
        Vec::new(),
    )
    .await;
    let file = transcript(home.path(), "a.jsonl");
    let lines = "one\ntwo\nthree\nfour\nfive\n";
    append(&file, lines);
    eventually("the lines", || collector.bodies().len() == 5).await;
    cursor_reaches(state.path(), &file, lines.len() as u64).await;

    // Archived while the agent runs, as Codex archives a rollout: no line is sent again.
    std::fs::create_dir_all(home.path().join("archive")).expect("creates");
    let archived = home.path().join("archive/a.jsonl");
    std::fs::rename(&file, &archived).expect("moves");
    next_listing(&agent).await;
    assert_eq!(collector.bodies(), ["one", "two", "three", "four", "five"]);

    // The archive's tailer reads it on from there.
    append(&archived, "six\n");
    eventually("the appended line", || collector.bodies().len() == 6).await;
    next_listing(&agent).await;
    assert_eq!(collector.bodies()[5..], ["six"]);
    agent.stop().await;
}

#[tokio::test]
async fn a_compressed_transcript_arrives_in_decompressed_offsets_and_once_across_a_restart() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let file = transcript(home.path(), "s-1.jsonl.zst");
    // Long enough to compress below its own length, so a restart's cursor lies past the
    // file's size.
    let lines = format!("version 2.0.0\nmode fast\n{}\n", "a".repeat(200));
    std::fs::write(&file, compress(&lines)).expect("writes");
    assert!(std::fs::metadata(&file).expect("exists").len() < lines.len() as u64);
    let (collector, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    eventually("the lines", || collector.bodies().len() == 3).await;
    cursor_reaches(state.path(), &file, lines.len() as u64).await;
    agent.stop().await;
    assert_eq!(
        collector.bodies(),
        ["version 2.0.0", "mode fast", &"a".repeat(200)]
    );
    let records = collector.records();
    let offsets: Vec<_> = records
        .iter()
        .map(|(_, record)| int(&record.attributes, envelope::OFFSET))
        .collect();
    assert_eq!(offsets, [Some(0), Some(14), Some(24)]);
    let (resource, _) = records.last().expect("a record");
    assert_eq!(text(&resource.attributes, MODE).as_deref(), Some("fast"));

    // A restart decodes it up to its cursor and sends nothing again.
    let (second, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    next_listing(&agent).await;
    agent.stop().await;
    assert_eq!(second.bodies(), Vec::<String>::new());
}

#[tokio::test]
async fn a_transcript_replaced_by_its_compressed_copy_is_sent_again_whole() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    let plain = transcript(home.path(), "a.jsonl");
    let lines = "one\ntwo\n";
    append(&plain, lines);
    eventually("the lines", || collector.bodies().len() == 2).await;
    cursor_reaches(state.path(), &plain, lines.len() as u64).await;

    // Compressed as Codex compresses a cold rollout: the copy published under its name, then
    // the plain file removed.
    let temporary = plain.with_extension("tmp");
    let compressed = plain.with_extension("jsonl.zst");
    std::fs::write(&temporary, compress(lines)).expect("writes");
    std::fs::rename(&temporary, &compressed).expect("publishes");
    std::fs::remove_file(&plain).expect("removes");

    // Every line again at its own offset, which its rows collapse onto: none is missed.
    eventually("the lines again", || collector.bodies().len() == 4).await;
    cursor_reaches(state.path(), &compressed, lines.len() as u64).await;
    next_listing(&agent).await;
    agent.stop().await;
    assert_eq!(collector.bodies(), ["one", "two", "one", "two"]);
    let offsets: Vec<_> = collector
        .records()
        .iter()
        .map(|(_, record)| int(&record.attributes, envelope::OFFSET))
        .collect();
    assert_eq!(offsets, [Some(0), Some(4), Some(0), Some(4)]);
}

#[tokio::test]
async fn a_held_file_stops_being_retried_after_its_last_retry() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::RejectHolding("poison")).await;
    let retry = HeldRetry {
        first_pause: Duration::from_millis(200),
        retries_max: 3,
    };
    let agent = Agent::start_with(address, state.path(), home.path(), retry).await;
    let held = transcript(home.path(), "held.jsonl");
    let other = transcript(home.path(), "other.jsonl");
    append(&held, "poison 1\n");

    // The batch and the file alone are refused, then 3 retries 200, 400 and 800 ms after the
    // last answer: never early, and at most the first pause late.
    eventually("the last retry", || collector.refused() == 5).await;
    // test-wait: observe a full retry interval without another attempt.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(collector.refused(), 5);
    let pauses = collector.pauses_between_refusals(1);
    assert_eq!(pauses.len(), 3);
    for (pause, expected) in pauses.iter().zip([1, 2, 4]) {
        let expected = retry.first_pause * expected;
        let on_time = expected..expected + retry.first_pause;
        assert!(on_time.contains(pause), "{pauses:?}");
    }

    // The given-up file stays where it was, unread, while the rest keeps flowing.
    append(&held, "held 2\n");
    append(&other, "other 1\n");
    eventually("the other file", || collector.bodies() == ["other 1"]).await;
    next_listing(&agent).await;
    assert_eq!(collector.bodies(), ["other 1"]);
    assert_eq!(collector.refused(), 5);
    assert_eq!(cursor(state.path(), &held).await, None);
    agent.stop().await;

    // A restart tries once more from the cursor.
    collector.set(Mode::Accept);
    let agent = Agent::start(address, state.path(), home.path()).await;
    eventually("the held file", || collector.bodies().len() == 3).await;
    assert_eq!(collector.bodies()[1..], ["poison 1", "held 2"]);
    cursor_reaches(state.path(), &held, 16).await;
    agent.stop().await;
}

#[tokio::test]
async fn a_busy_answer_to_a_held_file_neither_stalls_the_rest_nor_counts() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::RejectHolding("poison")).await;
    let retry = HeldRetry {
        first_pause: Duration::from_millis(100),
        retries_max: 3,
    };
    let agent = Agent::start_with(address, state.path(), home.path(), retry).await;
    let held = transcript(home.path(), "held.jsonl");
    let other = transcript(home.path(), "other.jsonl");
    append(&held, "poison 1\n");

    // Held, then retried against a collector busy for that file only, more often than the
    // file has retries.
    eventually("the hold", || collector.refused() == 2).await;
    collector.set(Mode::BusyHolding("poison"));
    eventually("busy retries", || collector.refused() >= 7).await;
    // Each retry waits its pause after the last answer, busy or not.
    let pauses = collector.pauses_between_refusals(1);
    assert!(
        pauses.iter().all(|pause| *pause >= retry.first_pause),
        "{pauses:?}"
    );

    // Other files keep flowing meanwhile.
    append(&other, "other 1\n");
    eventually("the other file", || collector.bodies() == ["other 1"]).await;

    // Busy answers didn't use up its retries: it arrives once the collector takes it.
    collector.set(Mode::Accept);
    eventually("the held file", || collector.bodies().len() == 2).await;
    assert_eq!(collector.bodies(), ["other 1", "poison 1"]);
    cursor_reaches(state.path(), &held, 9).await;
    agent.stop().await;
}

#[tokio::test]
async fn a_restart_resends_exactly_what_was_not_acknowledged() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let file = transcript(home.path(), "s-1.jsonl");
    let first_lines = "version 2.0.0\nmode fast\na\nb\n";
    append(&file, first_lines);
    let (first, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    eventually("the first lines", || first.bodies().len() == 4).await;
    cursor_reaches(state.path(), &file, first_lines.len() as u64).await;
    agent.stop().await;

    // Lines written while the agent was down go out after the restart, and only they do,
    // with the file's context restored from its cursor.
    append(&file, "c\nd\n");
    let (second, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    eventually("the later lines", || second.bodies().len() == 2).await;
    next_listing(&agent).await;
    assert_eq!(second.bodies(), ["c", "d"]);
    assert_eq!(first.bodies(), ["version 2.0.0", "mode fast", "a", "b"]);
    for (resource, _) in second.records() {
        let attributes = &resource.attributes;
        assert_eq!(
            text(attributes, envelope::HARNESS_VERSION).as_deref(),
            Some("2.0.0")
        );
        assert_eq!(text(attributes, MODE).as_deref(), Some("fast"));
    }
    agent.stop().await;
}

#[tokio::test]
async fn a_silent_collector_is_waited_for_at_most_the_deadline_then_the_request_is_spooled() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (_collector, address) = Collector::start(Mode::Hang).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    let mut client = LogsServiceClient::connect(format!("http://{}", agent.grpc))
        .await
        .expect("connects");
    let export = client.export(log_request("test-harness", &["hello"]));
    // The forward gets 9 s of the deadline and the spool write the rest, so with a quick spool
    // write the answer comes at 9 s, plus a scheduling margin.
    tokio::time::timeout(Duration::from_millis(9_500), export)
        .await
        .expect("the harness waits at most the forward's share of the deadline")
        .expect("spooled and answered with success");
    assert_eq!(file_count(&spool_of(state.path(), agent.hook)), 1);
    agent.stop().await;
}

#[tokio::test]
async fn a_request_the_down_collector_misses_is_answered_with_success_and_arrives_once_it_is_back()
{
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let reserved = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    let address = reserved.local_addr().expect("bound");
    drop(reserved);
    let agent = Agent::start(address, state.path(), home.path()).await;
    let spool = spool_of(state.path(), agent.hook);

    let request = log_request("test-harness", &["while down"]);
    assert_eq!(post_raw(agent.http, &request.encode_to_vec()).await, 200);
    assert_eq!(file_count(&spool), 1);

    let listener = TcpListener::bind(address).await.expect("binds again");
    let (collector, _) = Collector::start_on(listener, Mode::Accept);
    eventually("the spooled request", || {
        collector.bodies() == ["while down"]
    })
    .await;
    eventually("its file deleted", || file_count(&spool) == 0).await;
    agent.stop().await;
}

/// The receivers of an agent forwarding to `collector`, serving before it runs.
async fn receiving_agent(collector: SocketAddr, state_dir: &Path, home: &Path) -> ReceivingAgent {
    let runtime = Agent::runtime(collector, state_dir, home, TestHarness::new(), Vec::new());
    let hook = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    ReceivingAgent::start(runtime, hook).await
}

#[tokio::test]
async fn a_request_received_before_the_agent_runs_is_spooled_then_sent_with_the_tenant() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let receiving = receiving_agent(address, state.path(), home.path()).await;
    let spool = spool_of(state.path(), receiving.hook);

    // Before the agent runs, the request is answered from the spool alone.
    let request = log_request("test-harness", &["before the stores"]);
    assert_eq!(
        post_raw(receiving.http, &request.encode_to_vec()).await,
        200
    );
    assert_eq!(file_count(&spool), 1);
    // test-wait: prove the spool stays untouched for a full reader interval.
    tokio::time::sleep(POLL).await;
    assert_eq!(collector.bodies(), Vec::<String>::new());

    let agent = receiving.run(HeldRetry::default());
    eventually("the spooled request", || {
        collector.bodies() == ["before the stores"]
    })
    .await;
    let (resource, _) = &collector.records()[0];
    assert_eq!(
        text(&resource.attributes, envelope::TENANT_ID).as_deref(),
        Some(TENANT)
    );
    assert_eq!(
        text(&resource.attributes, envelope::STREAM).as_deref(),
        Some("test.otel")
    );
    eventually("its file deleted", || file_count(&spool) == 0).await;
    agent.stop().await;
}

#[tokio::test]
async fn connections_and_requests_across_the_agents_start_are_all_served() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let receiving = receiving_agent(address, state.path(), home.path()).await;
    let mut client = LogsServiceClient::connect(format!("http://{}", receiving.grpc))
        .await
        .expect("connects");
    client
        .export(log_request("test-harness", &["grpc before"]))
        .await
        .expect("answered");

    // Keep the gRPC connection open across the switch from spooling to forwarding.
    let http = receiving.http;
    let send = async |range: std::ops::Range<u8>| {
        for n in range {
            let request = log_request("test-harness", &[&format!("http {n}")]);
            assert_eq!(post_raw(http, &request.encode_to_vec()).await, 200);
        }
    };
    send(0..10).await;
    let (agent, ()) = tokio::join!(
        receiving.run_until_forwarding(HeldRetry::default(), None),
        send(10..15),
    );
    send(15..20).await;
    client
        .export(log_request("test-harness", &["grpc after"]))
        .await
        .expect("the same connection is answered");

    eventually("every request", || collector.bodies().len() == 22).await;
    let mut bodies = collector.bodies();
    bodies.sort();
    let mut expected: Vec<String> = (0..20).map(|n| format!("http {n}")).collect();
    expected.extend(["grpc after".to_owned(), "grpc before".to_owned()]);
    expected.sort();
    assert_eq!(bodies, expected);
    agent.stop().await;
}

/// A synthetic host secret, built at run time so no secret-shaped literal sits in the source.
fn host_secret() -> String {
    SecretFingerprint::of(b"a host secret").to_string()
}

/// The last report's point of `name` for rule [`HOST_SECRET`], if any.
fn last_host_secret_point(collector: &Collector, name: &str) -> Option<i64> {
    agent_metric(collector, name)
        .into_iter()
        .rev()
        .find_map(|(rule, value)| (rule.as_deref() == Some(HOST_SECRET)).then_some(value))
}

/// `serve` counts what its sanitizer tags in passthrough logs and spans under the host's policy,
/// and its report carries the counts.
#[tokio::test]
async fn a_host_secret_the_agent_forwards_is_counted_in_its_report() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let secret = host_secret();
    let receiving = receiving_agent(address, state.path(), home.path()).await;
    let grpc = receiving.grpc;
    let agent = receiving.run_under(
        Policy::local_on_host(&[&secret], &[]),
        HeldRetry::default(),
        None,
    );
    let password = format!("the password {secret}");
    LogsServiceClient::connect(format!("http://{grpc}"))
        .await
        .expect("connects")
        .export(log_request("test-harness", &[&password]))
        .await
        .expect("accepted");
    TraceServiceClient::connect(format!("http://{grpc}"))
        .await
        .expect("connects")
        .export(span_request(
            "test-harness",
            vec![string_attribute("command", &password)],
        ))
        .await
        .expect("accepted");

    // One tag from the log record and one from the span, of one distinct value.
    eventually("both tags reported", || {
        last_host_secret_point(&collector, envelope::AGENT_TAGGED_VALUES) == Some(2)
    })
    .await;
    assert_eq!(
        last_host_secret_point(&collector, envelope::AGENT_DISTINCT_TAGGED_VALUES),
        Some(1)
    );
    agent.stop().await;
}

/// A spooled request the collector refuses twice with an error a retry can pass is scanned on
/// each attempt, and its values count once, when the collector takes it.
#[tokio::test]
async fn a_spooled_request_resent_through_refusals_counts_its_values_once() {
    let state = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Refuse).await;
    let host = state::ensure_host_id(state.path()).await.expect("host id");
    let tenant: TenantId = TENANT.parse().expect("valid");
    let harnesses: Vec<Arc<dyn Harness>> = vec![Arc::new(TestHarness::new())];
    let secret = host_secret();
    let counts = Arc::new(Counts::default());
    let otlp_forwarder = Arc::new(receive::OtlpForwarder {
        envelope: Arc::new(Envelope::new(
            tenant,
            host,
            &harnesses,
            AgentAttributes::default(),
        )),
        sanitizer: Sanitizer::new(Arc::new(Policy::local_on_host(&[&secret], &[]))),
        forwarder: forwarder(address),
        counts: Arc::clone(&counts),
    });
    let (sink, spooled) = mpsc::channel(1);
    let cancel = CancellationToken::new();
    let resending = tokio::spawn(receive::resend(otlp_forwarder, spooled, cancel.clone()));
    sink.send(SpooledRequest {
        path: state.path().join("spooled"),
        request: OtlpRequest::Logs(log_request("test-harness", &[&secret])),
    })
    .await
    .expect("the resender listens");

    eventually("two refusals", || collector.refused() >= 2).await;
    collector.set(Mode::Accept);
    eventually("the counted tag", || {
        counts.values_by_rule().tagged.contains_key(HOST_SECRET)
    })
    .await;
    cancel.cancel();
    resending.await.expect("no panic").expect("stops cleanly");
    let host_secret_count = |count| [(Box::from(HOST_SECRET), count)].into();
    assert_eq!(
        counts.values_by_rule(),
        ValuesByRule {
            tagged: host_secret_count(1),
            distinct_tagged: host_secret_count(1),
            suppressed: BTreeMap::new(),
        }
    );
    assert_eq!(collector.bodies(), [secret]);
}

/// A tailed line scanned in its refused batch, alone, and on each retry of its held file counts
/// once, when the collector takes it, beside a line of another file the collector takes on its
/// first send.
#[tokio::test]
async fn a_held_files_values_count_once_when_the_collector_takes_it() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::RejectHolding("poison")).await;
    let secret = host_secret();
    let retry = HeldRetry {
        first_pause: Duration::from_millis(100),
        retries_max: 10,
    };
    let agent = receiving_agent(address, state.path(), home.path())
        .await
        .run_under(Policy::local_on_host(&[&secret], &[]), retry, None);
    let taken = transcript(home.path(), "taken.jsonl");
    append(&taken, &format!("taken {secret}\n"));
    eventually("the taken file", || collector.bodies().len() == 1).await;
    let held = transcript(home.path(), "held.jsonl");
    append(&held, &format!("poison {secret}\n"));

    // The batch and the file alone are refused, then a retry of the held file.
    eventually("a refused retry", || collector.refused() >= 3).await;
    collector.set(Mode::Accept);
    eventually("the held file", || collector.bodies().len() == 2).await;
    // Several reports after the collector took it: one tag from each file.
    let reports = collector.0.lock().expect("not poisoned").metrics.len();
    eventually("three more reports", || {
        collector.0.lock().expect("not poisoned").metrics.len() >= reports + 3
    })
    .await;
    assert_eq!(
        last_host_secret_point(&collector, envelope::AGENT_TAGGED_VALUES),
        Some(2)
    );
    agent.stop().await;
}

#[tokio::test]
async fn a_spooled_request_refused_for_good_is_counted_held_and_kept_for_the_next_start() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::RejectHolding("poison")).await;
    let receiving = receiving_agent(address, state.path(), home.path()).await;
    let spool = spool_of(state.path(), receiving.hook);
    let request = log_request("test-harness", &["poison", "beside it"]);
    assert_eq!(
        post_raw(receiving.http, &request.encode_to_vec()).await,
        200
    );

    let agent = receiving.run(HeldRetry::default());
    eventually("the held records reported", || {
        agent_metric(&collector, envelope::AGENT_HELD_RECORDS).last() == Some(&(None, 2))
    })
    .await;
    // Not retried before the next start: the wait outlasts the reader's next listing.
    // test-wait: observe the held request across a full spool scan interval.
    tokio::time::sleep(POLL + Duration::from_millis(500)).await;
    assert_eq!(collector.refused(), 1);
    assert_eq!(file_count(&spool), 1);
    agent.stop().await;
}

#[tokio::test]
async fn hooks_go_on_past_spooled_otlp_requests_the_collector_keeps_refusing() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::BusyHolding("poison")).await;
    let agent = Agent::start(address, state.path(), home.path()).await;

    // More spooled requests than the resender and its queue hold, each refused while a retry
    // can pass.
    for n in 0..RESEND_QUEUE + 2 {
        let request = log_request("test-harness", &[&format!("poison {n}")]);
        assert_eq!(post_raw(agent.http, &request.encode_to_vec()).await, 200);
    }
    let payload = r#"{"hook_event_name":"Stop","session_id":"s-1"}"#;
    let status = crate::hook::tests::post(
        agent.hook,
        "/v1/hooks/test",
        &headers("h-1"),
        payload.as_bytes(),
    )
    .await;
    assert_eq!(status, 202);

    eventually("the hook record", || collector.bodies() == [payload]).await;
    agent.stop().await;
}

#[tokio::test]
async fn a_request_the_spool_cannot_take_is_answered_unavailable_and_counted_by_its_records() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    // Busy for harness logs, so each forward fails in a way a retry can pass, and the agent's
    // reports go through.
    let (collector, address) = Collector::start(Mode::BusyHolding("full")).await;
    let runtime = Runtime {
        state_disk: Some(Arc::new(|| Ok(DISK_FREE_BYTES_MIN - 1))),
        ..Agent::runtime(
            address,
            state.path(),
            home.path(),
            TestHarness::new(),
            Vec::new(),
        )
    };
    let hook = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    let receiving = ReceivingAgent::start(runtime, hook).await;
    let (grpc, http) = (receiving.grpc, receiving.http);
    let send_both = || async move {
        let request = log_request("test-harness", &["full 1", "full 2", "full 3"]);
        let http = post_raw(http, &request.encode_to_vec()).await;
        let mut client = LogsServiceClient::connect(format!("http://{grpc}"))
            .await
            .expect("connects");
        let grpc = client.export(request).await.expect_err("not kept").code();
        (http, grpc)
    };

    // Before the agent runs, and once it forwards.
    assert_eq!(send_both().await, (503, Code::Unavailable));
    let agent = receiving.run(HeldRetry::default());
    assert_eq!(send_both().await, (503, Code::Unavailable));

    let total = (Some("state_disk_full".to_owned()), 12);
    eventually("the drops reported", || {
        agent_metric(&collector, "scry.agent.dropped_records").last() == Some(&total)
    })
    .await;
    assert_eq!(file_count(&spool_of(state.path(), agent.hook)), 0);
    agent.stop().await;
}

#[tokio::test]
async fn a_hook_is_answered_at_once_while_forwarding_hangs_and_arrives_with_its_id() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Hang).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    let payload = r#"{"hook_event_name":"Stop","session_id":"s-1"}"#;

    #[expect(clippy::disallowed_methods, reason = "times the answer")]
    let started = std::time::Instant::now();
    let status = crate::hook::tests::post(
        agent.hook,
        "/v1/hooks/test",
        &headers("h-1"),
        payload.as_bytes(),
    )
    .await;
    assert_eq!(status, 202);
    assert!(started.elapsed() < Duration::from_millis(100));

    collector.set(Mode::Accept);
    eventually("the hook record", || collector.bodies() == [payload]).await;
    let (resource, record) = &collector.records()[0];
    assert_eq!(
        text(&resource.attributes, envelope::STREAM).as_deref(),
        Some("test.hook")
    );
    assert_eq!(
        text(&record.attributes, envelope::HOOK_ID).as_deref(),
        Some("h-1")
    );
    agent.stop().await;
}

#[tokio::test]
async fn only_the_agents_report_is_forwarded_while_the_collectors_disk_is_low_and_nothing_is_lost()
{
    use std::sync::atomic::{AtomicU64, Ordering};

    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    // A collector that takes everything, as a full one does before losing it.
    let (collector, address) = Collector::start(Mode::Accept).await;
    let free_bytes = Arc::new(AtomicU64::new(0));
    let reading = Arc::clone(&free_bytes);
    let checks = Arc::new(AtomicU64::new(0));
    let checked = Arc::clone(&checks);
    let agent = Agent::start_with_disk(
        address,
        state.path(),
        home.path(),
        Arc::new(move || {
            checked.fetch_add(1, Ordering::Relaxed);
            Ok(reading.load(Ordering::Relaxed))
        }),
    )
    .await;
    let file = transcript(home.path(), "s-1.jsonl");
    append(&file, "line 1\nline 2\n");

    // While the disk is low, passthrough is refused with the status exporters retry, on both
    // protocols, and a hook is still answered at once.
    let request = log_request("test-harness", &["passthrough"]);
    assert_eq!(post_raw(agent.http, &request.encode_to_vec()).await, 503);
    let mut client = LogsServiceClient::connect(format!("http://{}", agent.grpc))
        .await
        .expect("connects");
    let status = client.export(request).await.expect_err("refused");
    assert_eq!(status.code(), Code::Unavailable);
    let hook = crate::hook::tests::post(agent.hook, "/v1/hooks/test", &headers("h-1"), b"{}").await;
    assert_eq!(hook, 202);

    // The agent's own report still arrives, with the disk's reading and the two refused records.
    eventually("the agent's report while the disk is low", || {
        agent_metric(&collector, "scry.agent.data_disk_free_bytes").contains(&(None, 0))
            && agent_metric(&collector, "scry.agent.refused_records")
                .contains(&(Some("logs".to_owned()), 2))
    })
    .await;

    // Over several of the guard's checks, nothing reaches the collector and the cursor stays.
    let before = checks.load(Ordering::Relaxed);
    eventually("three disk checks", || {
        checks.load(Ordering::Relaxed) >= before + 3
    })
    .await;
    assert_eq!(collector.records(), []);
    assert_eq!(cursor(state.path(), &file).await, None);

    // Once the disk has space, the hook and the lines arrive once each and the cursor moves.
    free_bytes.store(DISK_FREE_BYTES_MIN, Ordering::Relaxed);
    eventually("the lines and the hook", || collector.bodies().len() == 3).await;
    let mut bodies = collector.bodies();
    bodies.sort();
    assert_eq!(bodies, ["line 1", "line 2", "{}"]);
    let len = std::fs::metadata(&file).expect("exists").len();
    cursor_reaches(state.path(), &file, len).await;
    agent.stop().await;
}

const LIVE_STREAM: &str = "test-live.samples";

/// A connector whose one source emits one live record on its first run, as Codex's quota poll
/// does, then waits to be stopped.
struct LiveConnector {
    id: ExtId,
    is_emitted: Arc<AtomicBool>,
}

impl Connector for LiveConnector {
    fn id(&self) -> &ExtId {
        &self.id
    }

    fn sources(&self, _roots: &Roots) -> Vec<Box<dyn Source>> {
        vec![Box::new(LiveSample {
            descriptor: SourceDescriptor {
                streams: Box::new([LIVE_STREAM.parse().expect("a valid stream")]),
            },
            is_emitted: Arc::clone(&self.is_emitted),
        })]
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        Vec::new()
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        Vec::new()
    }
}

struct LiveSample {
    descriptor: SourceDescriptor,
    is_emitted: Arc<AtomicBool>,
}

#[async_trait]
impl Source for LiveSample {
    fn descriptor(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    async fn run(&self, ctx: SourceCtx) -> Result<(), SourceError> {
        // A program a source starts finds no project's settings where the agent has it run.
        let empty_folder = ctx.empty_folder();
        assert_ne!(empty_folder, Path::new("/"), "the agent's own folder");
        let held = std::fs::read_dir(empty_folder).expect("a folder").count();
        assert_eq!(held, 0);
        if !self.is_emitted.swap(true, Ordering::Relaxed) {
            let record = Captured {
                stream: LIVE_STREAM.parse().expect("a valid stream"),
                body: b"sample 1".as_slice().into(),
                position: Position::Live,
                attributes: BTreeMap::new(),
            };
            ctx.emit(record).await.map_err(SourceError::new)?;
        }
        ctx.cancellation().cancelled().await;
        Ok(())
    }
}

/// The spool of the agent whose state folder, and scry's, is `state_dir`.
fn spool_of(state_dir: &Path, agent_hook: SocketAddr) -> PathBuf {
    spool_dir(state_dir, agent_hook.port())
}

/// Every data point of the agent's own metric `name` the collector took, as its one attribute's
/// value (its `reason` or `signal`) and its value.
fn agent_metric(collector: &Collector, name: &str) -> Vec<(Option<String>, i64)> {
    let received = collector.0.lock().expect("not poisoned");
    received
        .metrics
        .iter()
        .flat_map(|request| &request.resource_metrics)
        .filter(|resource| {
            let attributes = resource.resource.as_ref().map(|r| r.attributes.as_slice());
            text(attributes.unwrap_or_default(), envelope::STREAM).as_deref()
                == Some(envelope::AGENT_STREAM)
        })
        .flat_map(|resource| &resource.scope_metrics)
        .flat_map(|scope| &scope.metrics)
        .filter(|metric| metric.name == name)
        .flat_map(|metric| match &metric.data {
            Some(metric::Data::Gauge(gauge)) => gauge.data_points.clone(),
            Some(metric::Data::Sum(sum)) => sum.data_points.clone(),
            _ => Vec::new(),
        })
        .map(|point| {
            let Some(number_data_point::Value::AsInt(value)) = point.value else {
                panic!("an integer point");
            };
            let attribute = point.attributes.first();
            (
                attribute.and_then(|a| text(&point.attributes, &a.key)),
                value,
            )
        })
        .collect()
}

#[tokio::test]
async fn a_hook_spooled_while_the_agent_was_down_arrives_once_it_is_back_at_its_receive_time() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let hook = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    let spool = spool_of(state.path(), hook.local_addr().expect("bound"));
    let payload = r#"{"hook_event_name":"Stop","session_id":"s-1"}"#;

    // `scry hook` found no agent on the port and spooled the payload into that port's spool.
    spool_hook(
        &spool,
        "test".parse().expect("a valid kind"),
        "h-1".parse().expect("a valid id"),
        7,
        payload.as_bytes(),
    );

    let (collector, address) = Collector::start(Mode::Accept).await;
    let runtime = Agent::runtime(
        address,
        state.path(),
        home.path(),
        TestHarness::new(),
        Vec::new(),
    );
    let agent = Agent::start_runtime_with_hook(runtime, HeldRetry::default(), hook).await;

    eventually("the spooled hook", || collector.bodies() == [payload]).await;
    let (resource, record) = &collector.records()[0];
    assert_eq!(
        text(&resource.attributes, envelope::STREAM).as_deref(),
        Some("test.hook")
    );
    assert_eq!(
        text(&record.attributes, envelope::HOOK_ID).as_deref(),
        Some("h-1")
    );
    assert_eq!(record.observed_time_unix_nano, 7);
    eventually("the acknowledged file deleted", || file_count(&spool) == 0).await;

    // Delivery finishes any cursor save for the first batch before sending the next.
    let hook = crate::hook::tests::post(agent.hook, "/v1/hooks/test", &headers("h-2"), b"{}").await;
    assert_eq!(hook, 202);
    eventually("the next batch", || collector.bodies() == [payload, "{}"]).await;
    agent.stop().await;
    assert!(
        !tokio::fs::try_exists(state.path().join(CURSOR_FILE))
            .await
            .expect("can check the cursor file")
    );
}

#[tokio::test]
async fn an_agent_restarted_before_the_collector_acknowledged_resends_every_spooled_record() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Refuse).await;
    let is_emitted = Arc::new(AtomicBool::new(false));
    let start = |hook| {
        let connector = LiveConnector {
            id: "test-live".parse().expect("a valid id"),
            is_emitted: Arc::clone(&is_emitted),
        };
        let runtime = Agent::runtime(
            address,
            state.path(),
            home.path(),
            TestHarness::new(),
            vec![Arc::new(connector)],
        );
        Agent::start_runtime_with_hook(runtime, HeldRetry::default(), hook)
    };

    // A hook and a live record wait in the spool while the collector refuses them.
    let agent = start(TcpListener::bind("127.0.0.1:0").await.expect("binds")).await;
    let spool = spool_of(state.path(), agent.hook);
    let hook = crate::hook::tests::post(agent.hook, "/v1/hooks/test", &headers("h-1"), b"{}").await;
    assert_eq!(hook, 202);
    eventually("both spooled and refused", || {
        file_count(&spool) == 2 && collector.refused() >= 1
    })
    .await;
    let hook_address = agent.hook;
    agent.stop().await;

    // The agent restarted on the same hook port sends both, once each, and clears the spool.
    collector.set(Mode::Accept);
    let agent = start(TcpListener::bind(hook_address).await.expect("binds")).await;
    eventually("both records", || collector.bodies().len() == 2).await;
    let mut bodies = collector.bodies();
    bodies.sort();
    assert_eq!(bodies, ["sample 1", "{}"]);
    eventually("the spool cleared", || file_count(&spool) == 0).await;
    agent.stop().await;
    assert_eq!(collector.bodies().len(), 2, "nothing sent twice");
}

#[tokio::test]
async fn a_spooled_record_refused_for_good_waits_in_the_spool_for_the_next_start() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let hook = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    let hook_address = hook.local_addr().expect("bound");
    let spool = spool_of(state.path(), hook_address);
    for (id, payload) in [("h-1", "good 1"), ("h-2", "poison"), ("h-3", "good 3")] {
        let id = id.parse().expect("a valid id");
        spool_hook(
            &spool,
            "test".parse().expect("a valid kind"),
            id,
            0,
            payload.as_bytes(),
        );
    }

    let (collector, address) = Collector::start(Mode::RejectHolding("poison")).await;
    let start = |hook| {
        let runtime = Agent::runtime(
            address,
            state.path(),
            home.path(),
            TestHarness::new(),
            Vec::new(),
        );
        Agent::start_runtime_with_hook(runtime, HeldRetry::default(), hook)
    };

    // The refused record stays in the spool, and is not sent again until the next start: the
    // wait outlasts the reader's next listing of the spool.
    let agent = start(hook).await;
    eventually("the others sent and deleted", || {
        file_count(&spool) == 1 && collector.bodies().len() == 2
    })
    .await;
    // test-wait: observe the held record across a full spool scan interval.
    tokio::time::sleep(POLL + Duration::from_millis(500)).await;
    assert_eq!(collector.bodies(), ["good 1", "good 3"]);
    assert_eq!(collector.refused(), 2, "refused in its batch, then alone");
    assert_eq!(file_count(&spool), 1);
    eventually("the held record reported", || {
        agent_metric(&collector, envelope::AGENT_HELD_RECORDS).last() == Some(&(None, 1))
    })
    .await;
    agent.stop().await;

    // The next start sends it again, and the collector now takes it.
    collector.set(Mode::Accept);
    let agent = start(TcpListener::bind(hook_address).await.expect("binds")).await;
    eventually("the spool cleared", || file_count(&spool) == 0).await;
    assert_eq!(collector.bodies(), ["good 1", "good 3", "poison"]);
    agent.stop().await;
}

/// A connector with two sources, as Claude Code's and Codex's quota polls are: one emits
/// database rows until the agent takes no more, the other one live record once the first is
/// waiting, keeping when it emitted it.
struct BusyConnector {
    id: ExtId,
    sampled_unix_nanos: Arc<std::sync::atomic::AtomicU64>,
    emit: Arc<tokio::sync::Notify>,
}

impl Connector for BusyConnector {
    fn id(&self) -> &ExtId {
        &self.id
    }

    fn sources(&self, _roots: &Roots) -> Vec<Box<dyn Source>> {
        vec![
            Box::new(DatabaseFlood {
                descriptor: SourceDescriptor {
                    streams: Box::new([DATABASE_STREAM.parse().expect("a valid stream")]),
                },
            }),
            Box::new(LateSample {
                descriptor: SourceDescriptor {
                    streams: Box::new([LIVE_STREAM.parse().expect("a valid stream")]),
                },
                sampled_unix_nanos: Arc::clone(&self.sampled_unix_nanos),
                emit: Arc::clone(&self.emit),
            }),
        ]
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        Vec::new()
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        Vec::new()
    }
}

struct DatabaseFlood {
    descriptor: SourceDescriptor,
}

#[async_trait]
impl Source for DatabaseFlood {
    fn descriptor(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    async fn run(&self, ctx: SourceCtx) -> Result<(), SourceError> {
        for watermark in 0_u64.. {
            let record = Captured {
                stream: DATABASE_STREAM.parse().expect("a valid stream"),
                body: b"row".as_slice().into(),
                position: Position::Database {
                    partition: None,
                    watermark: watermark.to_string().into(),
                },
                attributes: BTreeMap::new(),
            };
            ctx.emit(record).await.map_err(SourceError::new)?;
        }
        Ok(())
    }
}

struct LateSample {
    descriptor: SourceDescriptor,
    sampled_unix_nanos: Arc<std::sync::atomic::AtomicU64>,
    emit: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Source for LateSample {
    fn descriptor(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    async fn run(&self, ctx: SourceCtx) -> Result<(), SourceError> {
        self.emit.notified().await;
        let record = Captured {
            stream: LIVE_STREAM.parse().expect("a valid stream"),
            body: b"sample 1".as_slice().into(),
            position: Position::Live,
            attributes: BTreeMap::new(),
        };
        self.sampled_unix_nanos
            .store(tail::unix_nanos_now(), Ordering::Relaxed);
        ctx.emit(record).await.map_err(SourceError::new)?;
        ctx.cancellation().cancelled().await;
        Ok(())
    }
}

#[tokio::test]
async fn a_live_record_is_spooled_at_its_receive_time_while_another_source_waits_on_delivery() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    // Only a database row can trigger the refusal, even if a report arrives first.
    let (collector, address) = Collector::start(Mode::BusyHolding("row")).await;
    let emit = Arc::new(tokio::sync::Notify::new());
    let sampled_unix_nanos = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let connector = BusyConnector {
        id: "test-busy".parse().expect("a valid id"),
        sampled_unix_nanos: Arc::clone(&sampled_unix_nanos),
        emit: Arc::clone(&emit),
    };
    let runtime = Agent::runtime(
        address,
        state.path(),
        home.path(),
        TestHarness::new(),
        vec![Arc::new(connector)],
    );
    let agent = Agent::start_runtime(runtime, HeldRetry::default()).await;
    let spool = spool_of(state.path(), agent.hook);

    eventually("the database export refused", || collector.refused() > 0).await;
    emit.notify_one();
    // A temporary file also counts as one entry, but can disappear between listing and read.
    eventually("the sample published", || {
        std::fs::read_dir(&spool).expect("listed").any(|entry| {
            let name = entry.expect("an entry").file_name();
            !name.as_encoded_bytes().starts_with(b".")
                && name.as_encoded_bytes().ends_with(b".record")
        })
    })
    .await;
    assert_eq!(file_count(&spool), 1);
    let entry = std::fs::read_dir(&spool)
        .expect("listed")
        .next()
        .expect("one file")
        .expect("an entry");
    let file = std::fs::read(entry.path()).expect("read");
    let line = file.split(|byte| *byte == b'\n').next().expect("a line");
    let header: serde_json::Value = serde_json::from_slice(line).expect("a JSON header");
    let observed = header["observed_unix_nanos"].as_u64().expect("a time");
    let sampled = sampled_unix_nanos.load(Ordering::Relaxed);
    assert!(
        (sampled..sampled + 100_000_000).contains(&observed),
        "observed {observed}, emitted at {sampled}"
    );
    agent.stop().await;
}

#[tokio::test]
async fn a_full_state_disk_refuses_spool_writes_and_reports_them_with_the_reading() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let runtime = Runtime {
        state_disk: Some(Arc::new(|| Ok(RECORD_FREE_BYTES_MIN - 1))),
        ..Agent::runtime(
            address,
            state.path(),
            home.path(),
            TestHarness::new(),
            Vec::new(),
        )
    };
    let agent = Agent::start_runtime(runtime, HeldRetry::default()).await;

    let hook = crate::hook::tests::post(agent.hook, "/v1/hooks/test", &headers("h-1"), b"{}").await;

    assert_eq!(hook, 503);
    assert_eq!(file_count(&spool_of(state.path(), agent.hook)), 0);
    eventually("the drop reported", || {
        !agent_metric(&collector, "scry.agent.dropped_records").is_empty()
    })
    .await;
    // Each report states the total since start, so every point is the one drop.
    let drops = agent_metric(&collector, "scry.agent.dropped_records");
    let drop = (Some("state_disk_full".to_owned()), 1);
    assert!(drops.iter().all(|point| *point == drop), "{drops:?}");
    let readings = agent_metric(&collector, "scry.agent.state_disk_free_bytes");
    let expected = i64::try_from(RECORD_FREE_BYTES_MIN - 1).expect("fits");
    assert!(
        !readings.is_empty(),
        "the drop's report carries the reading"
    );
    assert!(readings.iter().all(|reading| *reading == (None, expected)));
    assert_eq!(collector.records(), []);
    agent.stop().await;
}

/// An agent can be killed at any moment between counting the drops and reporting them.
#[tokio::test]
async fn drops_a_hook_left_stay_on_disk_until_a_report_of_them_arrived() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Refuse).await;
    let start = || Agent::start(address, state.path(), home.path());
    let agent = start().await;
    let spool = spool_of(state.path(), agent.hook);
    for _ in 0..3 {
        crate::mark_too_large(&spool);
    }
    let counted = spool.join("hooks-counted.too_large.dropped");
    eventually("the drops are counted", || counted.exists()).await;
    crate::mark_too_large(&spool);
    agent.stop().await;
    assert_eq!(agent_metric(&collector, "scry.agent.dropped_records"), []);

    collector.set(Mode::Accept);
    let agent = start().await;
    let next = spool_of(state.path(), agent.hook);
    for entry in std::fs::read_dir(&spool).expect("the first agent's spool") {
        let path = entry.expect("an entry").path();
        std::fs::rename(&path, next.join(path.file_name().expect("a name"))).expect("moved");
    }
    let drops = (Some("too_large".to_owned()), 4);
    eventually("every drop is reported", || {
        agent_metric(&collector, "scry.agent.dropped_records").contains(&drops)
    })
    .await;
    eventually("their files are gone", || file_count(&next) == 0).await;
    agent.stop().await;
}

#[tokio::test]
async fn a_hook_is_spooled_and_sent_from_a_state_disk_too_low_for_an_otlp_request() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let runtime = Runtime {
        state_disk: Some(Arc::new(|| Ok(RECORD_FREE_BYTES_MIN))),
        ..Agent::runtime(
            address,
            state.path(),
            home.path(),
            TestHarness::new(),
            Vec::new(),
        )
    };
    let agent = Agent::start_runtime(runtime, HeldRetry::default()).await;

    let hook = crate::hook::tests::post(agent.hook, "/v1/hooks/test", &headers("h-1"), b"{}").await;

    assert_eq!(hook, 202);
    eventually("the hook record", || collector.bodies() == ["{}"]).await;
    agent.stop().await;
}

#[tokio::test]
async fn the_agents_own_metrics_state_the_hostname_it_was_given() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    // A state disk reading, so each report has a point to send.
    let runtime = Runtime {
        state_disk: Some(Arc::new(|| Ok(DISK_FREE_BYTES_MIN))),
        host_name: Some("host-a".parse().expect("a host name")),
        ..Agent::runtime(
            address,
            state.path(),
            home.path(),
            TestHarness::new(),
            Vec::new(),
        )
    };
    let agent = Agent::start_runtime(runtime, HeldRetry::default()).await;

    let host_names = || -> Vec<Option<String>> {
        let received = collector.0.lock().expect("not poisoned");
        received
            .metrics
            .iter()
            .flat_map(|request| &request.resource_metrics)
            .filter_map(|resource| resource.resource.as_ref())
            .filter(|resource| {
                text(&resource.attributes, envelope::STREAM).as_deref()
                    == Some(envelope::AGENT_STREAM)
            })
            .map(|resource| text(&resource.attributes, envelope::HOST_NAME))
            .collect()
    };
    eventually("the agent reports", || !host_names().is_empty()).await;
    let names = host_names();
    assert!(
        names.iter().all(|name| name.as_deref() == Some("host-a")),
        "{names:?}"
    );
    agent.stop().await;
}

#[tokio::test]
async fn a_drop_report_states_the_total_since_start_so_a_report_lost_or_resent_counts_once() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Refuse).await;
    let runtime = Runtime {
        state_disk: Some(Arc::new(|| Ok(RECORD_FREE_BYTES_MIN - 1))),
        ..Agent::runtime(
            address,
            state.path(),
            home.path(),
            TestHarness::new(),
            Vec::new(),
        )
    };
    let agent = Agent::start_runtime(runtime, HeldRetry::default()).await;
    let drops = || agent_metric(&collector, "scry.agent.dropped_records");

    // A drop whose first reports the collector refuses.
    let hook = crate::hook::tests::post(agent.hook, "/v1/hooks/test", &headers("h-1"), b"{}").await;
    assert_eq!(hook, 503);
    eventually("a refused report", || collector.refused() >= 2).await;
    collector.set(Mode::Accept);
    eventually("the drop reported", || !drops().is_empty()).await;

    // A second drop: every later report states both, however many reports came before.
    let hook = crate::hook::tests::post(agent.hook, "/v1/hooks/test", &headers("h-2"), b"{}").await;
    assert_eq!(hook, 503);
    let total = (Some("state_disk_full".to_owned()), 2);
    eventually("the total reported", || drops().last() == Some(&total)).await;
    let reported: Vec<i64> = drops().into_iter().map(|(_, count)| count).collect();
    assert!(reported.is_sorted() && reported.iter().all(|count| (1..=2).contains(count)));
    agent.stop().await;
}

/// Keeps a folder read-only, as a full disk fails its writes, until dropped, so a failed
/// assertion still leaves it writable for its `TempDir` to delete.
#[must_use]
struct ReadOnly<'a>(&'a Path);

impl<'a> ReadOnly<'a> {
    fn new(folder: &'a Path) -> Self {
        set_mode(folder, 0o555);
        Self(folder)
    }
}

impl Drop for ReadOnly<'_> {
    fn drop(&mut self) {
        set_mode(self.0, 0o755);
    }
}

fn set_mode(folder: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    let permissions = std::fs::Permissions::from_mode(mode);
    std::fs::set_permissions(folder, permissions).expect("sets the folder's permissions");
}

#[tokio::test]
async fn a_failing_cursor_save_keeps_the_agent_running_and_logs_each_run_once() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let log = tempfile::NamedTempFile::new().expect("a log file");
    // The test runtime has one thread, so the agent's tasks log to this subscriber.
    let _logs = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(Mutex::new(log.reopen().expect("reopens")))
            .finish(),
    );
    let (collector, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    let file = transcript(home.path(), "s-1.jsonl");
    append(&file, "line 1\n");
    let saved_len = std::fs::metadata(&file).expect("exists").len();
    cursor_reaches(state.path(), &file, saved_len).await;

    // A read-only state folder fails every save, as a full disk does; delivery and the hook
    // receiver go on, and the file keeps the last saved cursor.
    let read_only = ReadOnly::new(state.path());
    append(&file, "line 2\n");
    eventually("line 2", || collector.bodies().len() == 2).await;
    append(&file, "line 3\n");
    eventually("line 3", || collector.bodies().len() == 3).await;
    let hook = crate::hook::tests::post(agent.hook, "/v1/hooks/test", &headers("h-1"), b"{}").await;
    assert_eq!(hook, 202);
    eventually("the hook", || collector.bodies().len() == 4).await;
    assert_eq!(cursor(state.path(), &file).await, Some(saved_len));
    assert!(!agent.task.is_finished(), "the agent stopped");
    // Each failed save is counted, the first of a run and the later ones alike.
    let failures = || {
        let reported = agent_metric(&collector, "scry.agent.cursor_save_failures");
        reported.last().map(|(_, count)| *count)
    };
    eventually("the failed saves reported", || failures() >= Some(3)).await;

    // Once saves succeed again, the file holds the newest acknowledged cursor, and a later
    // save logs nothing more.
    drop(read_only);
    for line in ["line 4\n", "line 5\n"] {
        append(&file, line);
        let len = std::fs::metadata(&file).expect("exists").len();
        cursor_reaches(state.path(), &file, len).await;
    }

    // Saves that fail again log again.
    let error_count = || {
        let logged = std::fs::read_to_string(log.path()).expect("reads the log");
        logged.matches("cannot save the cursors").count()
    };
    let _read_only = ReadOnly::new(state.path());
    append(&file, "line 6\n");
    eventually("the second failure", || error_count() == 2).await;
    agent.stop().await;

    // One line each time saves start failing and one when they resume, not one per save.
    let logged = std::fs::read_to_string(log.path()).expect("reads the log");
    assert_eq!(error_count(), 2, "{logged}");
    assert_eq!(
        logged.matches("cursor saves resumed").count(),
        1,
        "{logged}"
    );
}

#[tokio::test]
async fn acknowledged_cursors_wait_out_the_save_interval_unless_one_moves_back_or_the_agent_stops()
{
    let state = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let host = state::ensure_host_id(state.path()).await.expect("host id");
    let harnesses: Vec<Arc<dyn Harness>> = vec![Arc::new(TestHarness::new())];
    let (tailed, lines) = mpsc::channel(1);
    let (_captured_sink, captured) = mpsc::channel(1);
    let cursors = CursorFile::load(state.path()).await.expect("readable");
    let mut acknowledged = cursors.subscribe_files();
    let delivery = Delivery::new(
        lines,
        watch::Sender::new(1).subscribe(),
        Arc::new(Envelope::new(
            TENANT.parse().expect("valid"),
            host,
            &harnesses,
            AgentAttributes::default(),
        )),
        Sanitizer::new(Arc::new(Policy::local())),
        forwarder(address),
        cursors,
        watch::Sender::default(),
        HeldRetry::default(),
        Duration::from_hours(1),
        Arc::default(),
    );
    let cancel = CancellationToken::new();
    let delivering = tokio::spawn(delivery.run(captured, cancel.clone()));
    let file = Path::new("/transcripts/a.jsonl");
    let mut deliver_up_to = async |end: u64, saved: u64| {
        let line = Line {
            stream: "test.transcript".parse().expect("a valid stream"),
            path: file.to_owned(),
            fingerprint: FileFingerprint {
                device: 1,
                inode: 2,
                birth_unix_nanos: None,
            },
            number: 1,
            start: end - 1,
            end,
            body: end.to_string().into_bytes(),
            context: FileContext::default(),
            read_at_unix_nanos: 1,
        };
        tailed.send(line).await.expect("delivering");
        eventually("the line", || {
            collector.bodies().last() == Some(&end.to_string())
        })
        .await;
        acknowledged
            .changed()
            .await
            .expect("the line was acknowledged");
        cursor_reaches(state.path(), file, saved).await;
        cursor(state.path(), file).await
    };

    assert_eq!(deliver_up_to(20, 20).await, Some(20));
    assert_eq!(deliver_up_to(30, 20).await, Some(20));
    // The file was truncated and read again from its start.
    assert_eq!(deliver_up_to(5, 5).await, Some(5));
    assert_eq!(deliver_up_to(9, 5).await, Some(5));

    cancel.cancel();
    delivering.await.expect("no panic").expect("never fails");
    assert_eq!(cursor(state.path(), file).await, Some(9));
}

#[tokio::test]
async fn an_opened_feed_sends_the_lines_and_captured_records_that_wait_for_one() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let receiving = receiving_agent(address, state.path(), home.path()).await;
    let open_feeds = receiving.receiving.open_feeds().clone();
    let agent = receiving.run(HeldRetry::default());
    let file = transcript(home.path(), "s-1.jsonl");
    let hook = async |id: &str| {
        crate::hook::tests::post(agent.hook, "/v1/hooks/test", &headers(id), b"{}").await
    };

    // With no feed open, the first of each goes at once and the next waits.
    open_feeds.send_replace(0);
    append(&file, "line 1\n");
    assert_eq!(hook("h-1").await, 202);
    eventually("the first records", || collector.bodies().len() == 2).await;
    append(&file, "line 2\n");
    assert_eq!(hook("h-2").await, 202);
    // test-wait: measure a full idle interval without premature delivery.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(collector.bodies().len(), 2);

    open_feeds.send_replace(1);
    eventually("the waiting records", || collector.bodies().len() == 4).await;
    agent.stop().await;
}

#[tokio::test]
async fn delivery_goes_on_after_one_queue_closes_and_returns_once_both_have() {
    let state = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let host = state::ensure_host_id(state.path()).await.expect("host id");
    let tenant: TenantId = TENANT.parse().expect("valid");
    let harnesses: Vec<Arc<dyn Harness>> = vec![Arc::new(TestHarness::new())];
    let (lines_sink, lines) = mpsc::channel(1);
    let (captured_sink, captured) = mpsc::channel(1);
    let delivery = Delivery::new(
        lines,
        watch::Sender::new(1).subscribe(),
        Arc::new(Envelope::new(
            tenant,
            host,
            &harnesses,
            AgentAttributes::default(),
        )),
        Sanitizer::new(Arc::new(Policy::local())),
        forwarder(address),
        CursorFile::load(state.path()).await.expect("readable"),
        watch::Sender::default(),
        HeldRetry::default(),
        Duration::ZERO,
        Arc::default(),
    );
    drop(lines_sink);
    let delivering = tokio::spawn(delivery.run(captured, CancellationToken::new()));
    // The test runtime has one thread, so the delivery sees the tailed queue closed here.
    tokio::task::yield_now().await;

    let record = Captured {
        stream: "test.hook".parse().expect("a valid stream"),
        body: b"after the lines".as_slice().into(),
        position: Position::Live,
        attributes: BTreeMap::new(),
    };
    let queued = Queued {
        record,
        observed_unix_nanos: 1,
        kept: Kept::Spool(state.path().join("unwritten.record")),
    };
    captured_sink.send(queued).await.expect("still delivering");
    eventually("the captured record", || collector.bodies().len() == 1).await;

    drop(captured_sink);
    tokio::time::timeout(Duration::from_secs(10), delivering)
        .await
        .expect("returns once both queues closed")
        .expect("no panic")
        .expect("never fails");
}

#[tokio::test]
async fn captured_records_already_queued_go_in_batches_of_at_most_1000() {
    let state = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let host = state::ensure_host_id(state.path()).await.expect("host id");
    let tenant: TenantId = TENANT.parse().expect("valid");
    let harnesses: Vec<Arc<dyn Harness>> = vec![Arc::new(TestHarness::new())];
    let (_lines_sink, lines) = mpsc::channel(1);
    let (captured_sink, captured) = mpsc::channel(1001);
    for index in 0..1001 {
        let record = Captured {
            stream: "test.hook".parse().expect("a valid stream"),
            body: format!("record {index}").into_bytes().into(),
            position: Position::Live,
            attributes: BTreeMap::new(),
        };
        let queued = Queued {
            record,
            observed_unix_nanos: 1,
            kept: Kept::Spool(state.path().join("unwritten.record")),
        };
        captured_sink
            .try_send(queued)
            .expect("room for every record");
    }
    let delivery = Delivery::new(
        lines,
        watch::Sender::new(1).subscribe(),
        Arc::new(Envelope::new(
            tenant,
            host,
            &harnesses,
            AgentAttributes::default(),
        )),
        Sanitizer::new(Arc::new(Policy::local())),
        forwarder(address),
        CursorFile::load(state.path()).await.expect("readable"),
        watch::Sender::default(),
        HeldRetry::default(),
        Duration::ZERO,
        Arc::default(),
    );
    let cancel = CancellationToken::new();
    let delivering = tokio::spawn(delivery.run(captured, cancel.clone()));

    eventually("every record", || collector.bodies().len() == 1001).await;
    let record_counts: Vec<usize> = {
        let received = collector.0.lock().expect("not poisoned");
        received
            .logs
            .iter()
            .map(|request| {
                request
                    .resource_logs
                    .iter()
                    .flat_map(|resource| &resource.scope_logs)
                    .map(|scope| scope.log_records.len())
                    .sum()
            })
            .collect()
    };
    assert_eq!(record_counts, [1000, 1]);
    cancel.cancel();
    delivering.await.expect("no panic").expect("never fails");
}

fn queued(stream: &str, body: &str, position: Position, kept: Kept) -> Queued {
    Queued {
        record: Captured {
            stream: stream.parse().expect("a valid stream"),
            body: body.as_bytes().into(),
            position,
            attributes: BTreeMap::new(),
        },
        observed_unix_nanos: 1,
        kept,
    }
}

fn queued_row(stream: &str, partition: Option<&str>, body: &str, watermark: &str) -> Queued {
    let cursor = DatabaseCursor {
        stream: stream.parse().expect("a valid stream"),
        partition: partition.map(Into::into),
        watermark: watermark.into(),
    };
    let position = Position::Database {
        partition: cursor.partition.clone(),
        watermark: cursor.watermark.clone(),
    };
    queued(stream, body, position, Kept::Database(cursor))
}

#[tokio::test]
async fn a_captured_record_refused_for_good_holds_only_its_database_sequence() {
    let state = tempfile::tempdir().expect("tempdir");
    let spool = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::RejectHolding("poison")).await;
    let host = state::ensure_host_id(state.path()).await.expect("host id");
    let tenant: TenantId = TENANT.parse().expect("valid");
    let harnesses: Vec<Arc<dyn Harness>> = vec![Arc::new(TestHarness::new())];
    let counts = Arc::new(Counts::default());
    let delivery = Delivery::new(
        mpsc::channel(1).1,
        watch::Sender::new(1).subscribe(),
        Arc::new(Envelope::new(
            tenant,
            host,
            &harnesses,
            AgentAttributes::default(),
        )),
        Sanitizer::new(Arc::new(Policy::local())),
        forwarder(address),
        CursorFile::load(state.path()).await.expect("readable"),
        watch::Sender::default(),
        HeldRetry::default(),
        Duration::ZERO,
        Arc::clone(&counts),
    );

    // One batch includes stores sharing a stream and sources without partitions.
    let spooled = |body: &str| {
        let file = spool.path().join(body);
        std::fs::write(&file, body).expect("spooled");
        let hook_id = "h-1".parse().expect("a valid id");
        queued(
            "test.hook",
            body,
            Position::Hook { hook_id },
            Kept::Spool(file),
        )
    };
    let sdk = |store, body, watermark| queued_row("grok-build.sdk", Some(store), body, watermark);
    let (captured_sink, captured) = mpsc::channel(16);
    for record in [
        spooled("good 1"),
        spooled("poison"),
        spooled("good 3"),
        queued_row("test-db.a", None, "a 1", "1"),
        queued_row("test-db.b", None, "poison b", "1"),
        queued_row("test-db.a", None, "a 2", "2"),
        queued_row("test-db.b", None, "b 2", "2"),
        sdk("first", "first 1", "1"),
        sdk("first", "poison first", "2"),
        sdk("first", "first 3", "3"),
        sdk("second", "second 1", "1"),
    ] {
        captured_sink.send(record).await.expect("queued");
    }
    let delivering = tokio::spawn(delivery.run(captured, CancellationToken::new()));
    // The next batch must respect the same hold as the per-record retries.
    eventually("the three refusals", || counts.held() == 3).await;
    for record in [sdk("first", "first 4", "4"), sdk("second", "second 2", "2")] {
        captured_sink.send(record).await.expect("queued");
    }
    drop(captured_sink);
    delivering.await.expect("no panic").expect("never fails");

    assert_eq!(
        collector.bodies(),
        [
            "good 1", "good 3", "a 1", "a 2", "first 1", "second 1", "second 2"
        ]
    );
    assert_eq!(
        file_count(spool.path()),
        1,
        "only the refused file stays, for the next start"
    );
    assert_eq!(counts.dropped(), BTreeMap::new());
    assert_eq!(
        counts.held(),
        3,
        "the refused file and the two refused rows"
    );
    let cursors = CursorFile::load(state.path()).await.expect("readable");
    let watermarks: Vec<_> = cursors
        .databases()
        .iter()
        .map(|cursor| {
            (
                cursor.stream.as_str(),
                cursor.partition.as_deref(),
                &*cursor.watermark,
            )
        })
        .collect();
    assert_eq!(
        watermarks,
        [
            ("test-db.a", None, "2"),
            ("grok-build.sdk", Some("first"), "1"),
            ("grok-build.sdk", Some("second"), "2"),
        ],
        "only acknowledged rows advance each stream and partition"
    );
}

#[test]
fn the_deadline_covers_sanitizing() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let state = tempfile::tempdir().expect("tempdir");
        let (_collector, address) = Collector::start(Mode::Hang).await;
        let limit = AgentConfig::default().receive_limit_bytes;
        let sanitizer = Sanitizer::new(Arc::new(Policy::local()));
        let router = http_router_with(state.path(), address, limit, None, sanitizer.clone()).await;
        // The scan thread stays busy past the deadline, so sanitizing waits for it, and the one
        // blocking thread too, for which the spool write after the forward times out waits.
        // test-wait: keep the blocking pool occupied past the forwarding deadline.
        let keep_busy = || std::thread::sleep(DEADLINE + Duration::from_secs(5));
        tokio::time::timeout(Duration::from_millis(100), sanitizer.scan(keep_busy))
            .await
            .expect_err("the scan runs past its caller's wait");
        tokio::task::spawn_blocking(keep_busy);
        let body = log_request("test-harness", &["hello"]).encode_to_vec();
        let export = post_otlp(router, "/v1/logs", "application/x-protobuf", body);
        let (status, _) = tokio::time::timeout(DEADLINE + Duration::from_millis(500), export)
            .await
            .expect("the harness waits at most the deadline");
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    });
    runtime.shutdown_background();
}

#[tokio::test]
async fn passthrough_gets_the_envelope_and_its_stream() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;

    // A known sender over gzipped gRPC, trying to choose its own tenant.
    let mut spoofed = log_request("test-harness", &["from the harness"]);
    let resource = spoofed.resource_logs[0].resource.as_mut().expect("set");
    resource.attributes.push(string_attribute(
        envelope::TENANT_ID,
        "11111111-1111-4111-8111-111111111111",
    ));
    let mut client = LogsServiceClient::connect(format!("http://{}", agent.grpc))
        .await
        .expect("connects")
        .send_compressed(CompressionEncoding::Gzip);
    client.export(spoofed).await.expect("accepted");

    // An unknown sender over OTLP/HTTP protobuf, and one over OTLP/HTTP JSON.
    let limit = AgentConfig::default().receive_limit_bytes;
    let http = http_router(state.path(), address, limit).await;
    let unknown = log_request("someone-else", &["from elsewhere"]).encode_to_vec();
    let answer = post_otlp(http.clone(), "/v1/logs", "application/x-protobuf", unknown).await;
    assert_eq!(
        answer,
        (StatusCode::OK, Some("application/x-protobuf".to_owned()))
    );
    let json = br#"{"resourceLogs":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"test-harness"}}]},"scopeLogs":[{"logRecords":[{"body":{"stringValue":"as json"}}]}]}]}"#;
    let answer = post_otlp(http, "/v1/logs", "application/json", json.to_vec()).await;
    assert_eq!(
        answer,
        (StatusCode::OK, Some("application/json".to_owned()))
    );

    // The collector's and the server's own metrics.
    let mut metrics = MetricsServiceClient::connect(format!("http://{}", agent.grpc))
        .await
        .expect("connects");
    for service in [envelope::COLLECTOR_STREAM, envelope::SERVER_STREAM] {
        metrics
            .export(ExportMetricsServiceRequest {
                resource_metrics: vec![ResourceMetrics {
                    resource: Some(Resource {
                        attributes: vec![string_attribute("service.name", service)],
                        ..Resource::default()
                    }),
                    ..ResourceMetrics::default()
                }],
            })
            .await
            .expect("accepted");
    }

    // The envelope's keys appear once each, with the agent's values.
    let host = std::fs::read_to_string(state.path().join("host-id")).expect("host id");
    let stamped = |attributes: &[KeyValue]| {
        for (key, value) in [(envelope::TENANT_ID, TENANT), (envelope::HOST, &host)] {
            let count = attributes.iter().filter(|kv| kv.key == key).count();
            assert_eq!(count, 1, "{key}");
            assert_eq!(text(attributes, key).as_deref(), Some(value), "{key}");
        }
    };
    let streams: Vec<_> = collector
        .records()
        .iter()
        .map(|(resource, record)| {
            stamped(&resource.attributes);
            (
                body(record).unwrap_or_default(),
                text(&resource.attributes, envelope::STREAM).unwrap_or_default(),
            )
        })
        .collect();
    let expected = [
        ("from the harness", "test.otel"),
        ("from elsewhere", envelope::UNKNOWN_OTLP_STREAM),
        ("as json", "test.otel"),
    ];
    assert_eq!(
        streams,
        expected.map(|(body, stream)| (body.to_owned(), stream.to_owned()))
    );
    let metrics = collector.0.lock().expect("not poisoned").metrics.clone();
    let metric_streams: Vec<String> = metrics
        .iter()
        .flat_map(|request| &request.resource_metrics)
        .filter_map(|resource| resource.resource.as_ref())
        .filter(|resource| {
            text(&resource.attributes, envelope::STREAM).as_deref() != Some(envelope::AGENT_STREAM)
        })
        .map(|resource| {
            stamped(&resource.attributes);
            text(&resource.attributes, envelope::STREAM).unwrap_or_default()
        })
        .collect();
    assert_eq!(
        metric_streams,
        [envelope::COLLECTOR_STREAM, envelope::SERVER_STREAM]
    );
    agent.stop().await;
}

#[tokio::test]
async fn spans_and_the_http_port_get_the_same_passthrough() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;

    // The agent's own HTTP port answers too.
    let empty = ExportLogsServiceRequest::default().encode_to_vec();
    assert_eq!(post_raw(agent.http, &empty).await, 200);

    // A span from the known sender.
    let mut traces = TraceServiceClient::connect(format!("http://{}", agent.grpc))
        .await
        .expect("connects");
    traces
        .export(span_request("test-harness", vec![]))
        .await
        .expect("accepted");

    let traces = collector.0.lock().expect("not poisoned").traces.clone();
    let resource = traces[0].resource_spans[0].resource.as_ref().expect("set");
    assert_eq!(
        text(&resource.attributes, envelope::STREAM).as_deref(),
        Some("test.otel")
    );
    assert_eq!(
        text(&resource.attributes, envelope::TENANT_ID).as_deref(),
        Some(TENANT)
    );
    let host = std::fs::read_to_string(state.path().join("host-id")).expect("host id");
    assert_eq!(text(&resource.attributes, envelope::HOST), Some(host));
    agent.stop().await;
}

#[tokio::test]
async fn every_request_to_the_collector_shows_the_token() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    let request = log_request("test-harness", &["hello"]);
    assert_eq!(post_raw(agent.http, &request.encode_to_vec()).await, 200);
    let grpc = format!("http://{}", agent.grpc);
    TraceServiceClient::connect(grpc.clone())
        .await
        .expect("connects")
        .export(span_request("test-harness", vec![]))
        .await
        .expect("accepted");
    MetricsServiceClient::connect(grpc)
        .await
        .expect("connects")
        .export(gauge_request("test-harness", vec![]))
        .await
        .expect("accepted");
    {
        let received = collector.0.lock().expect("not poisoned");
        let counts = [
            received.logs.len(),
            received.traces.len(),
            received.metrics.len(),
        ];
        assert_eq!(counts, [1, 1, 1], "a request of each signal");
        assert_eq!(
            received.authorizations,
            ["Bearer test-token"; 3].map(|token| Some(token.to_owned()))
        );
    }
    agent.stop().await;
}

#[tokio::test]
async fn a_request_whose_token_the_collector_refuses_is_held_in_the_spool() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::RefuseTokenHolding("token")).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    let spool = spool_of(state.path(), agent.hook);
    // The exporter would drop a refused batch; the agent keeps it for a start whose token fits.
    let request = log_request("test-harness", &["while the token is wrong"]);
    assert_eq!(post_raw(agent.http, &request.encode_to_vec()).await, 200);
    eventually("the held records reported", || {
        agent_metric(&collector, envelope::AGENT_HELD_RECORDS).last() == Some(&(None, 1))
    })
    .await;
    // Not retried before the next start: the wait outlasts the reader's next listing.
    // test-wait: observe the refusal across a full spool scan interval.
    tokio::time::sleep(POLL + Duration::from_millis(500)).await;
    assert_eq!(collector.refused(), 2, "refused live, then once resent");
    assert_eq!(file_count(&spool), 1);
    agent.stop().await;
}

/// One span from `service` with `attributes`.
pub(crate) fn span_request(service: &str, attributes: Vec<KeyValue>) -> ExportTraceServiceRequest {
    ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![string_attribute("service.name", service)],
                ..Resource::default()
            }),
            scope_spans: vec![ScopeSpans {
                spans: vec![Span {
                    name: "call".to_owned(),
                    attributes,
                    ..Span::default()
                }],
                ..ScopeSpans::default()
            }],
            ..ResourceSpans::default()
        }],
    }
}

/// One gauge data point from `service` with `attributes`.
pub(crate) fn gauge_request(
    service: &str,
    attributes: Vec<KeyValue>,
) -> ExportMetricsServiceRequest {
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(Resource {
                attributes: vec![string_attribute("service.name", service)],
                ..Resource::default()
            }),
            scope_metrics: vec![ScopeMetrics {
                metrics: vec![Metric {
                    name: "runs".to_owned(),
                    data: Some(metric::Data::Gauge(Gauge {
                        data_points: vec![NumberDataPoint {
                            attributes,
                            ..NumberDataPoint::default()
                        }],
                    })),
                    ..Metric::default()
                }],
                ..ScopeMetrics::default()
            }],
            ..ResourceMetrics::default()
        }],
    }
}

/// Posts protobuf to `/v1/logs` on a listening agent over plain HTTP/1.1; the status code.
async fn post_raw(address: SocketAddr, body: &[u8]) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("connects");
    let head = format!(
        "POST /v1/logs HTTP/1.1\r\nhost: localhost\r\ncontent-type: application/x-protobuf\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.expect("writes");
    stream.write_all(body).await.expect("writes");
    let mut response = String::new();
    stream.read_to_string(&mut response).await.expect("reads");
    response
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("a status line")
}

/// The OTLP/HTTP router of an agent with `state_dir`, forwarding to `collector`, with a
/// receive limit.
async fn http_router(state_dir: &Path, collector: SocketAddr, limit_bytes: usize) -> axum::Router {
    http_router_on_state_disk(state_dir, collector, limit_bytes, None).await
}

/// [`http_router`] whose spool reads the state disk's free space from `state_disk_free_bytes`.
async fn http_router_on_state_disk(
    state_dir: &Path,
    collector: SocketAddr,
    limit_bytes: usize,
    state_disk_free_bytes: Option<watch::Receiver<u64>>,
) -> axum::Router {
    let sanitizer = Sanitizer::new(Arc::new(Policy::local()));
    http_router_with(
        state_dir,
        collector,
        limit_bytes,
        state_disk_free_bytes,
        sanitizer,
    )
    .await
}

/// [`http_router_on_state_disk`] that scans with `sanitizer`.
async fn http_router_with(
    state_dir: &Path,
    collector: SocketAddr,
    limit_bytes: usize,
    state_disk_free_bytes: Option<watch::Receiver<u64>>,
    sanitizer: Sanitizer,
) -> axum::Router {
    let host = state::ensure_host_id(state_dir).await.expect("host id");
    let tenant: TenantId = TENANT.parse().expect("valid");
    let harnesses: Vec<Arc<dyn Harness>> = vec![Arc::new(TestHarness::new())];
    let counts = Arc::new(Counts::default());
    let spool = Spool::new(
        spool_dir(state_dir, 0),
        state_disk_free_bytes,
        Arc::clone(&counts),
    );
    let passthrough = Arc::new(receive::Passthrough::new(spool, Arc::clone(&counts)));
    passthrough.start_forwarding(Arc::new(receive::OtlpForwarder {
        envelope: Arc::new(Envelope::new(
            tenant,
            host,
            &harnesses,
            AgentAttributes::default(),
        )),
        sanitizer,
        forwarder: forwarder(collector),
        counts,
    }));
    receive::router(passthrough, limit_bytes, 0)
}

#[tokio::test]
async fn while_the_collectors_disk_is_low_harness_records_count_as_refused_and_the_report_goes() {
    let state = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let host = state::ensure_host_id(state.path()).await.expect("host id");
    let tenant: TenantId = TENANT.parse().expect("valid");
    let harnesses: Vec<Arc<dyn Harness>> = vec![Arc::new(TestHarness::new())];
    let envelope = Arc::new(Envelope::new(
        tenant,
        host,
        &harnesses,
        AgentAttributes::default(),
    ));
    let queue_disk_free_bytes = watch::Sender::new(0);
    let forwarder = forwarder_reading(address, &queue_disk_free_bytes);
    let counts = Arc::new(Counts::default());
    let spool_folder = spool_dir(state.path(), 0);
    let spool = Spool::new(spool_folder.clone(), None, Arc::clone(&counts));
    spool.create().await;
    let passthrough = Arc::new(receive::Passthrough::new(spool, Arc::clone(&counts)));
    passthrough.start_forwarding(Arc::new(receive::OtlpForwarder {
        envelope: Arc::clone(&envelope),
        sanitizer: Sanitizer::new(Arc::new(Policy::local())),
        forwarder: forwarder.clone(),
        counts: Arc::clone(&counts),
    }));
    let http = receive::router(passthrough, AgentConfig::default().receive_limit_bytes, 0);

    // Each sender is told to retry. The collector's and the server's own reports, which
    // neither resends, count nothing.
    for stream in [envelope::COLLECTOR_STREAM, envelope::SERVER_STREAM] {
        let body = gauge_request(stream, Vec::new()).encode_to_vec();
        let (status, _) =
            post_otlp(http.clone(), "/v1/metrics", "application/x-protobuf", body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{stream}");
    }
    assert_eq!(counts.refused(), BTreeMap::new());

    // A harness's 2 log records, 3 spans, and 15 data points of every metric kind; its resource
    // naming a relayed report's stream in an attribute other than the stream keeps them the harness's.
    let mut spans = span_request("test-harness", Vec::new());
    spans.resource_spans[0].scope_spans[0].spans = vec![Span::default(); 3];
    let mut points = gauge_request("test-harness", Vec::new());
    points.resource_metrics[0]
        .resource
        .as_mut()
        .expect("a resource")
        .attributes
        .push(string_attribute(
            "service.namespace",
            envelope::SERVER_STREAM,
        ));
    let metric = |data| Metric {
        name: "runs".to_owned(),
        data: Some(data),
        ..Metric::default()
    };
    points.resource_metrics[0].scope_metrics[0].metrics = vec![
        metric(metric::Data::Gauge(Gauge {
            data_points: vec![NumberDataPoint::default()],
        })),
        metric(metric::Data::Sum(Sum {
            data_points: vec![NumberDataPoint::default(); 2],
            ..Sum::default()
        })),
        metric(metric::Data::Histogram(Histogram {
            data_points: vec![HistogramDataPoint::default(); 3],
            ..Histogram::default()
        })),
        metric(metric::Data::ExponentialHistogram(ExponentialHistogram {
            data_points: vec![ExponentialHistogramDataPoint::default(); 4],
            ..ExponentialHistogram::default()
        })),
        metric(metric::Data::Summary(Summary {
            data_points: vec![SummaryDataPoint::default(); 5],
        })),
    ];
    let requests = [
        (
            "/v1/logs",
            log_request("test-harness", &["one", "two"]).encode_to_vec(),
        ),
        ("/v1/traces", spans.encode_to_vec()),
        ("/v1/metrics", points.encode_to_vec()),
    ];
    for (path, body) in requests {
        let (status, _) = post_otlp(http.clone(), path, "application/x-protobuf", body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
    }
    assert_eq!(
        counts.refused(),
        BTreeMap::from([
            (OtlpSignal::Logs, 2),
            (OtlpSignal::Traces, 3),
            (OtlpSignal::Metrics, 15)
        ])
    );
    assert_eq!(file_count(&spool_folder), 0, "refused, not spooled");

    // The agent's own report still reaches the collector.
    forwarder
        .report(envelope.agent_metrics(Vec::new()))
        .await
        .expect("accepted");
    assert_eq!(collector.0.lock().expect("not poisoned").metrics.len(), 1);
    assert_eq!(collector.bodies(), Vec::<String>::new());
}

/// Posts `body` to the OTLP/HTTP route `path`; the status and the answer's content type.
async fn post_otlp(
    router: axum::Router,
    path: &str,
    content_type: &str,
    body: Vec<u8>,
) -> (StatusCode, Option<String>) {
    let request = HttpRequest::post(path)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .expect("a request");
    let response = router.oneshot(request).await.expect("answers");
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    (response.status(), content_type)
}

#[tokio::test]
async fn a_web_pages_export_is_refused_and_reaches_no_collector() {
    let state = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let limit_bytes = AgentConfig::default().receive_limit_bytes;
    let http = http_router(state.path(), address, limit_bytes).await;

    // What a page's cross-site `fetch` may send without asking: a plain-text body.
    for path in ["/v1/logs", "/v1/traces", "/v1/metrics"] {
        let request = HttpRequest::post(path)
            .header(header::ORIGIN, "https://site.example")
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from(
                log_request("test-harness", &["made up"]).encode_to_vec(),
            ))
            .expect("a request");
        let answer = http.clone().oneshot(request).await.expect("answers");
        assert_eq!(answer.status(), StatusCode::FORBIDDEN, "{path}");
    }
    assert_eq!(collector.bodies(), Vec::<String>::new());
    assert_eq!(file_count(&spool_dir(state.path(), 0)), 0);
}

#[tokio::test]
async fn large_and_gzipped_requests_reach_the_collector() {
    const MIB: usize = 1024 * 1024;
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;
    let five = "x".repeat(5 * MIB);

    // Above tonic's 4 MiB and axum's 2 MiB defaults, over gRPC and OTLP/HTTP.
    let mut client = LogsServiceClient::connect(format!("http://{}", agent.grpc))
        .await
        .expect("connects");
    client
        .export(log_request("test-harness", &[&five]))
        .await
        .expect("accepted");
    let limit = AgentConfig::default().receive_limit_bytes;
    let http = http_router(state.path(), address, limit).await;
    let body = log_request("test-harness", &[&five]).encode_to_vec();
    let (status, _) = post_otlp(
        http.clone(),
        "/v1/logs",
        "application/x-protobuf",
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The agent's own HTTP port takes it too, with the configured limit.
    assert_eq!(post_raw(agent.http, &body).await, 200);

    // A gzipped OTLP/HTTP body.
    let zipped = "z".repeat(100_000);
    let request = HttpRequest::post("/v1/logs")
        .header(header::CONTENT_TYPE, "application/x-protobuf")
        .header(header::CONTENT_ENCODING, "gzip")
        .body(Body::from(gzip(
            &log_request("test-harness", &[&zipped]).encode_to_vec(),
        )))
        .expect("a request");
    let response = http.oneshot(request).await.expect("answers");
    assert_eq!(response.status(), StatusCode::OK);

    let bodies = collector.bodies();
    assert_eq!(bodies, [five.clone(), five.clone(), five, zipped]);
    agent.stop().await;
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).expect("writes to memory");
    encoder.finish().expect("writes to memory")
}

#[tokio::test]
async fn a_request_above_the_receive_limit_is_refused() {
    let state = tempfile::tempdir().expect("tempdir");
    let (_collector, address) = Collector::start(Mode::Accept).await;
    let router = http_router(state.path(), address, 1024).await;
    let (status, _) = post_otlp(router, "/v1/logs", "application/x-protobuf", vec![0; 2048]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

fn secret_tags(attributes: &[KeyValue]) -> Vec<String> {
    attributes
        .iter()
        .filter(|attribute| attribute.key.starts_with(envelope::SECRET_PREFIX))
        .map(|attribute| text(std::slice::from_ref(attribute), &attribute.key).unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn secrets_are_tagged_and_bodies_unchanged() {
    let state = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let (collector, address) = Collector::start(Mode::Accept).await;
    let agent = Agent::start(address, state.path(), home.path()).await;

    // A tailed line in text, one that isn't UTF-8, a passthrough body and attribute, a span and a
    // metric.
    let line = format!("{{\"key\":\"{SECRET}\"}}");
    let file = transcript(home.path(), "s-1.jsonl");
    append(&file, &format!("{line}\n"));
    let mut binary = b"\xff ".to_vec();
    binary.extend_from_slice(SECRET.as_bytes());
    let mut handle = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .expect("opens");
    std::io::Write::write_all(&mut handle, &[binary.as_slice(), b"\n"].concat()).expect("writes");
    let passthrough = format!("token {SECRET}");
    let mut request = log_request("test-harness", &[&passthrough, "plain"]);
    request.resource_logs[0].scope_logs[0].log_records[1]
        .attributes
        .push(string_attribute("prompt", SECRET));
    let mut client = LogsServiceClient::connect(format!("http://{}", agent.grpc))
        .await
        .expect("connects");
    client.export(request).await.expect("accepted");
    let mut traces = TraceServiceClient::connect(format!("http://{}", agent.grpc))
        .await
        .expect("connects");
    let mut spans = span_request("test-harness", vec![string_attribute("command", SECRET)]);
    spans.resource_spans[0].scope_spans[0].spans[0]
        .events
        .push(Event {
            name: "output".to_owned(),
            attributes: vec![string_attribute("output", SECRET)],
            ..Event::default()
        });
    traces.export(spans).await.expect("accepted");
    let mut gauge = gauge_request("test-harness", vec![string_attribute("command", SECRET)]);
    let resource = gauge.resource_metrics[0].resource.as_mut();
    resource
        .expect("a resource")
        .attributes
        .push(string_attribute("process.command", SECRET));
    MetricsServiceClient::connect(format!("http://{}", agent.grpc))
        .await
        .expect("connects")
        .export(gauge.clone())
        .await
        .expect("accepted");
    eventually("every record", || collector.records().len() == 4).await;

    // Each record, the span and its event carry one tag that holds no part of the secret.
    let mut bodies = Vec::new();
    for (_, record) in collector.records() {
        let tags = secret_tags(&record.attributes);
        assert_eq!(tags.len(), 1, "one tag on {:?}", record.body);
        assert!(tags.iter().all(|tag| !tag.contains(SECRET)));
        bodies.push(match record.body.and_then(|body| body.value) {
            Some(any_value::Value::StringValue(text)) => text.into_bytes(),
            Some(any_value::Value::BytesValue(bytes)) => bytes,
            other => panic!("unexpected body {other:?}"),
        });
    }
    bodies.sort();
    let mut expected = vec![
        line.into_bytes(),
        binary,
        passthrough.into_bytes(),
        b"plain".to_vec(),
    ];
    expected.sort();
    assert_eq!(bodies, expected);
    let traces = collector.0.lock().expect("not poisoned").traces.clone();
    let span = &traces[0].resource_spans[0].scope_spans[0].spans[0];
    assert_eq!(secret_tags(&span.attributes).len(), 1);
    assert_eq!(text(&span.attributes, "command").as_deref(), Some(SECRET));
    let event = &span.events[0];
    assert_eq!(secret_tags(&event.attributes).len(), 1);
    assert_eq!(text(&event.attributes, "output").as_deref(), Some(SECRET));
    // A metric's resource is tagged, and its data points never: a new attribute would change their
    // series.
    // An agent report can arrive before the submitted gauge.
    let metrics = collector.0.lock().expect("not poisoned").metrics.clone();
    let submitted = metrics
        .iter()
        .flat_map(|request| &request.resource_metrics)
        .find(|resource| {
            resource
                .scope_metrics
                .iter()
                .any(|scope| scope.metrics.iter().any(|metric| metric.name == "runs"))
        })
        .expect("the submitted gauge");
    let resource = submitted.resource.as_ref();
    let attributes = &resource.expect("a resource").attributes;
    assert_eq!(secret_tags(attributes).len(), 1);
    assert_eq!(
        submitted.scope_metrics,
        gauge.resource_metrics[0].scope_metrics
    );
    agent.stop().await;
}

#[tokio::test]
async fn a_record_the_collector_rejects_alone_becomes_a_placeholder() {
    let (collector, address) = Collector::start(Mode::RejectAbove(2_000)).await;
    let big = "x".repeat(5_000);
    let mut request = log_request("test-harness", &["small 1", &big, "small 2"]);
    request.resource_logs[0].scope_logs[0].log_records[1]
        .attributes
        .extend([
            KeyValue {
                key: envelope::OFFSET.to_owned(),
                value: Some(AnyValue {
                    value: Some(any_value::Value::IntValue(42)),
                }),
                ..KeyValue::default()
            },
            string_attribute("other", "dropped"),
        ]);
    forwarder(address).logs(request).await.expect("forwarded");

    let records = collector.records();
    let bodies: Vec<_> = records.iter().map(|(_, record)| body(record)).collect();
    assert_eq!(
        bodies,
        [Some("small 1".to_owned()), None, Some("small 2".to_owned())]
    );
    let placeholder = &records[1].1.attributes;
    assert_eq!(int(placeholder, envelope::OFFSET), Some(42));
    assert!(int(placeholder, envelope::OVERSIZED).is_some_and(|size| size > 5_000));
    assert_eq!(text(placeholder, "other"), None);
}

#[test]
fn splitting_keeps_order_and_the_cap() {
    let bodies: Vec<String> = (0..50).map(|n| format!("{n:0>100}")).collect();
    let refs: Vec<&str> = bodies.iter().map(String::as_str).collect();
    let mut request = log_request("test-harness", &refs);
    // A large resource, so its share of each part counts against the cap.
    let resource = request.resource_logs[0].resource.as_mut().expect("set");
    resource
        .attributes
        .push(string_attribute("host.name", &"h".repeat(300)));
    let parts = split_logs(request, 1_000);
    assert!(parts.iter().all(|part| part.encoded_len() <= 1_000));
    // Each part but the last is filled to within one record of the cap.
    let (last, full) = parts.split_last().expect("parts");
    assert!(full.iter().all(|part| part.encoded_len() > 1_000 - 150));
    assert!(last.encoded_len() > 0);
    let rejoined: Vec<String> = parts
        .iter()
        .flat_map(|part| &part.resource_logs)
        .flat_map(|resource| &resource.scope_logs)
        .flat_map(|scope| &scope.log_records)
        .filter_map(body)
        .collect();
    assert_eq!(rejoined, bodies);
    assert_eq!(
        split_logs(ExportLogsServiceRequest::default(), 1_000).len(),
        0
    );
}

#[test]
fn records_above_4_mib_go_alone_and_above_8_mib_never() {
    const MIB: usize = 1024 * 1024;
    let five = "x".repeat(5 * MIB);
    let nine = "x".repeat(9 * MIB);
    let parts = split_logs(
        log_request("test-harness", &["a", "b", &five, "c", &nine]),
        forward::REQUEST_CAP,
    );
    let shapes: Vec<Vec<Option<usize>>> = parts
        .iter()
        .map(|part| {
            part.resource_logs
                .iter()
                .flat_map(|resource| &resource.scope_logs)
                .flat_map(|scope| &scope.log_records)
                .map(|record| body(record).map(|body| body.len()))
                .collect()
        })
        .collect();
    assert_eq!(
        shapes,
        [
            vec![Some(1), Some(1)],
            vec![Some(5 * MIB)],
            vec![Some(1), None]
        ]
    );
    let placeholder = &parts[2].resource_logs[0].scope_logs[0].log_records[1];
    assert!(
        int(&placeholder.attributes, envelope::OVERSIZED)
            .is_some_and(|size| size > 9 * 1024 * 1024)
    );
    assert!(parts[0].encoded_len() <= 4 * MIB && parts[2].encoded_len() <= 4 * MIB);
}

#[tokio::test]
async fn at_most_4_requests_are_in_flight_and_a_large_one_goes_alone() {
    let (collector, address) = Collector::start(Mode::Slow(Duration::from_millis(200))).await;
    let forwarder = forwarder(address);
    let mib = "x".repeat(1024 * 1024);
    let five = "x".repeat(5 * 1024 * 1024);
    // Six 1 MiB requests at once, then one of 5 MiB behind them.
    let mut sends = tokio::task::JoinSet::new();
    for body in std::iter::repeat_n(&mib, 6).chain([&five]) {
        let forwarder = forwarder.clone();
        let request = log_request("test-harness", &[body]);
        sends.spawn(async move { forwarder.logs(request).await });
    }
    while let Some(sent) = sends.join_next().await {
        sent.expect("no panic").expect("accepted");
    }
    let (requests, in_flight) = {
        let mut received = collector.0.lock().expect("not poisoned");
        (received.logs.len(), std::mem::take(&mut received.in_flight))
    };
    assert_eq!(requests, 7);
    assert_eq!(in_flight.most, 4);
    assert!(!in_flight.large_overlapped);
}

#[tokio::test]
async fn a_request_waiting_for_a_slot_when_forwarding_pauses_is_not_sent() {
    let (collector, address) = Collector::start(Mode::Hang).await;
    let queue_disk_free_bytes = watch::Sender::new(u64::MAX);
    let forwarder = forwarder_reading(address, &queue_disk_free_bytes);
    let mut sends = tokio::task::JoinSet::new();
    let mut send = |body: &'static str| {
        let forwarder = forwarder.clone();
        let request = log_request("test-harness", &[body]);
        sends.spawn(async move { (body, forwarder.logs(request).await) });
    };

    // Four requests the collector holds take every slot, so a fifth waits behind them.
    for body in ["1", "2", "3", "4"] {
        send(body);
    }
    let in_flight = || collector.0.lock().expect("not poisoned").in_flight.now;
    eventually("four requests in flight", || in_flight() == 4).await;
    let request = log_request("test-harness", &["5"]);
    let mut fifth = Box::pin(async move { ("5", forwarder.logs(request).await) });
    assert!(
        fifth
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
            .is_pending()
    );
    sends.spawn(fifth);

    // The pause starts while the fifth waits; the four in flight still complete.
    queue_disk_free_bytes.send_replace(0);
    collector.set(Mode::Accept);
    let mut refused = Vec::new();
    while let Some(sent) = sends.join_next().await {
        match sent.expect("no panic") {
            (_, Ok(())) => {}
            (body, Err(ForwardError::DiskLow)) => refused.push(body),
            (body, Err(error)) => panic!("{body}: {error}"),
        }
    }
    assert_eq!(refused, ["5"]);
    let mut bodies = collector.bodies();
    bodies.sort();
    assert_eq!(bodies, ["1", "2", "3", "4"]);
}

#[test]
fn only_busy_unreachable_or_slow_refusals_are_retried() {
    let refused = |code| ForwardError::Refused(Status::new(code, "x"));
    assert!(ForwardError::Timeout.is_retryable());
    assert!(ForwardError::DiskLow.is_retryable());
    for code in [
        Code::Unavailable,
        Code::Cancelled,
        Code::DeadlineExceeded,
        Code::Unknown,
    ] {
        assert!(refused(code).is_retryable(), "{code:?}");
    }
    for code in [
        Code::InvalidArgument,
        Code::ResourceExhausted,
        Code::Internal,
    ] {
        assert!(!refused(code).is_retryable(), "{code:?}");
    }
}

#[tokio::test]
async fn a_connection_dropped_mid_request_is_retried() {
    use tokio::io::AsyncReadExt;
    // A collector that takes the request's first bytes, then drops the connection.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
    let address = listener.local_addr().expect("bound");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buffer = [0; 1024];
            let _ = stream.read(&mut buffer).await;
        }
    });
    let error = forwarder(address)
        .logs(log_request("test-harness", &["hello"]))
        .await
        .expect_err("the connection drops");
    assert!(error.is_retryable(), "{:?}", error.code());
}
