//! Per-host agent: receives harness OTLP and hook payloads, tails harness transcripts, runs the
//! harnesses' and connectors' own sources, tags secrets and forwards everything to the
//! collector, advancing its cursors and deleting spooled records only after the collector
//! acknowledges. It reports its own drops and its state disk's free space.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rustc_hash::FxHashMap;
use scry_pipeline::envelope::Build;
use scry_pipeline::{
    AgentCursor, Connector, DatabaseCursor, DeletedSessions, Harness, Roots, SessionExpiry, Source,
    SourceCtx, UnreadPaths,
};
use scry_sanitizer::{Policy, SecretFingerprint};
use scry_schema::{HarnessKind, HostId, HostName, Person, StreamName, TenantId};
use serde::Deserialize;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, debug_span, error};

mod deliver;
mod disk;
mod envelope;
mod forward;
mod hook;
mod hook_states;
mod receive;
mod report;
mod sanitize;
mod spool;
mod state;
mod states;
pub use states::{LiveSession, SessionStates, StateTable};
mod stored_text;
mod tail;
pub use tail::{HistoryFile, HistoryFiles, HistoryLine, HistoryPosition, HistoryRead};
mod withheld;

#[cfg(test)]
mod tests;

use deliver::{Delivery, HeldRetry};
pub use disk::DISK_FREE_BYTES_MIN;
pub use disk::FreeBytesReader;
pub use disk::free_bytes_on;
pub use disk::is_low_on_space;
use disk::{Disk, DiskGuard};
use envelope::{AgentAttributes, Envelope};
use forward::Forwarder;
pub use forward::{CollectorToken, InvalidCollectorTokenError};
pub use hook::HOOK_PAYLOAD_LIMIT_BYTES;
use hook_states::HookStates;
use receive::{OtlpForwarder, Passthrough};
use report::{Counts, REPORT_INTERVAL, Reporter};
use sanitize::Sanitizer;
pub use spool::HookBacklog;
use spool::Spool;
pub use spool::SpoolAction;
pub use spool::check_spool_format;
pub use spool::hook_backlog;
pub use spool::mark_too_large;
pub use spool::spool_dir;
pub use spool::spool_hook;
use state::CursorFile;
pub use state::StateError;
use tail::Tailer;
use withheld::Withheld;

/// The agent's section of `config.toml`. Every key has a default, so the section is
/// optional.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "snake_case")]
pub struct AgentConfig {
    /// The OTLP/gRPC receiver's port on 127.0.0.1.
    pub otlp_grpc_port: u16,
    /// The OTLP/HTTP receiver's port on 127.0.0.1.
    pub otlp_http_port: u16,
    /// The hook receiver's port on 127.0.0.1, which also names the spool `scry hook` writes to.
    pub hook_port: u16,
    /// The largest request either receiver accepts, in bytes. Above axum's 2 MiB and tonic's
    /// 4 MiB defaults, so a record up to the collector's 8 MiB arrives and a larger one
    /// becomes a placeholder instead of an error to the harness.
    pub receive_limit_bytes: usize,
    /// The person whose usage this host's records are, an email, unless an account's or a
    /// session's own person says otherwise; unset takes `git config user.email` at each start.
    /// Trimmed; an empty value is refused at load.
    pub person: Option<Person>,
    /// The secret fingerprints of values that aren't secrets, which `scry fingerprint` prints: a
    /// match of one is counted suppressed and not tagged.
    pub ignored_secrets: Box<[SecretFingerprint]>,
    /// Whether the harnesses may ask their providers for the logins' quota, by starting `claude`
    /// and `codex`. Off by default, since each check contacts the provider.
    #[serde(rename = "check_quota")]
    pub can_check_quota: bool,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            otlp_grpc_port: 4317,
            otlp_http_port: 4318,
            hook_port: 4319,
            receive_limit_bytes: 16 * 1024 * 1024,
            person: None,
            ignored_secrets: Box::default(),
            can_check_quota: false,
        }
    }
}

/// What the agent runs with besides its tenant: where to forward, where to keep its state, which
/// harnesses' and connectors' data it captures, and the receivers' size limit from its config
/// section.
pub struct Runtime {
    /// The collector's OTLP/gRPC receiver.
    pub collector: SocketAddr,
    /// The folder holding the host id and the cursor file.
    pub state_dir: PathBuf,
    /// scry's state folder, which holds every site's agent folder and spool. Hook and live
    /// records, and OTLP requests not yet forwarded, wait until the collector acknowledges them
    /// in [`spool_dir`] of it and the hook port the agent bound, where `scry hook` finds them; the
    /// agent creates it at start.
    pub scry_state_dir: PathBuf,
    /// The harnesses whose surfaces the agent reads.
    pub harnesses: Vec<Arc<dyn Harness>>,
    /// The connectors whose sources the agent runs.
    pub connectors: Vec<Arc<dyn Connector>>,
    /// Where the harnesses' and connectors' folders are on this site.
    pub roots: Roots,
    /// The largest request the OTLP receivers accept, in bytes: [`AgentConfig`]'s.
    pub receive_limit_bytes: usize,
    /// When sessions expire, as the server deletes them: the agent reads no session file without
    /// a write since the cutoff. `None` reads every one.
    pub expiry: Option<SessionExpiry>,
    /// The deleted sessions, whose records the agent reads and doesn't send. An expired one that its
    /// harness writes to again comes off the list.
    pub deleted_sessions: Arc<DeletedSessions>,
    /// Reads the free space on the disk that holds scry's state folder, with the agent's state
    /// folder and the spool in it; `scry up` reads scry's state folder. The agent spools no OTLP
    /// request while it reads less than [`DISK_FREE_BYTES_MIN`] and no hook or live record while it
    /// reads less than 64 MiB, and reports the reading; `None` turns the guard and the reading off.
    pub state_disk: Option<FreeBytesReader>,
    /// The agent's build, which its own metrics state as `service.version`; `None` states none.
    pub build: Option<Build>,
    /// This machine's hostname, which the agent's own metrics state as `host.name` beside its host
    /// id; `None` states none.
    pub host_name: Option<HostName>,
}

/// The agent stopped on an error it can't recover from.
#[derive(Debug, Error)]
pub enum AgentError {
    /// A record arrived from a newer writer.
    #[error(transparent)]
    NewerFormat(#[from] scry_pipeline::NewerFormatError),
    /// A receiver stopped serving.
    #[error("the OTLP receiver on port {port} stopped")]
    Serve {
        /// The port.
        port: u16,
        /// The cause.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

/// The receivers' sockets on 127.0.0.1, bound or taken over by the caller.
pub struct Listeners {
    /// The OTLP/gRPC receiver's.
    pub grpc: TcpListener,
    /// The OTLP/HTTP receiver's.
    pub http: TcpListener,
    /// The hook receiver's, whose port names the spool.
    pub hook: TcpListener,
}

/// The bounded queue between the tailers and the delivery: a tailer waits while it is full.
const TAILED_QUEUE: usize = 1024;

/// The bounded queues from each source to its router and from the routers and the spool's
/// reader to the delivery: a sender waits while one is full.
const CAPTURED_QUEUE: usize = 1024;

/// The bounded queue from the spool's reader to the resender, short since each request may hold
/// up to the receive limit: the reader waits while it is full.
const RESEND_QUEUE: usize = 4;

/// Starts the agent's receivers on `listeners`, before its tenant is known.
///
/// Until [`Receiving::run`], each OTLP request is spooled and answered with success, and each
/// hook payload spooled, as always. It also loads the host id and the cursors and starts the
/// state disk's free-space guard. Everything stops once `cancel` fires or the [`Receiving`]
/// drops. Fails when the state folder can't be used.
pub async fn start(
    runtime: Runtime,
    listeners: Listeners,
    cancel: &CancellationToken,
) -> Result<Receiving, StateError> {
    let Runtime {
        collector,
        state_dir,
        scry_state_dir,
        harnesses,
        connectors,
        roots,
        receive_limit_bytes,
        expiry,
        deleted_sessions,
        state_disk,
        build,
        host_name,
    } = runtime;

    // Load the host id and the acknowledged cursors, and guard the state disk; once running, the
    // first task to fail stops the rest.
    let host = state::ensure_host_id(&state_dir).await?;
    let cursors = CursorFile::load(&state_dir).await?;
    let empty_folder = state::ensure_empty_folder(&state_dir).await?;
    let cancel = cancel.child_token();
    // JoinSet, not TaskTracker: `serve` needs each task's result, and a panic must surface.
    let mut tasks = JoinSet::new();
    let state_disk_free_bytes = guard_disk(Disk::State, state_disk, &mut tasks, &cancel).await;
    let counts = Arc::new(Counts::default());
    // The port bound, not the one asked for, which a test leaves to the system.
    let hook_port = listeners
        .hook
        .local_addr()
        .expect("a bound listener has an address")
        .port();
    let spool = Spool::new(
        spool_dir(&scry_state_dir, hook_port),
        state_disk_free_bytes.clone(),
        Arc::clone(&counts),
    );
    spool.create().await;

    // Start the receivers.
    let passthrough = Arc::new(Passthrough::new(spool.clone(), Arc::clone(&counts)));
    tasks.spawn(
        receive::grpc(
            listeners.grpc,
            Arc::clone(&passthrough),
            receive_limit_bytes,
            cancel.clone(),
        )
        .instrument(debug_span!("receive", protocol = "grpc")),
    );
    tasks.spawn(
        receive::http(
            listeners.http,
            Arc::clone(&passthrough),
            receive_limit_bytes,
            cancel.clone(),
        )
        .instrument(debug_span!("receive", protocol = "http")),
    );
    let streams = hook::declared_streams(&harnesses);
    let kinds: Arc<[_]> = harnesses.clone().into();
    let mut states = SessionStates::awaiting_seed();
    states.deleted = Arc::clone(&deleted_sessions);
    let states = Arc::new(states);
    let serving = hook::serve(
        listeners.hook,
        streams.clone(),
        Arc::clone(&kinds),
        Arc::clone(&states),
        spool.clone(),
        cancel.clone(),
    );
    tasks.spawn(serving.instrument(debug_span!("hook")));
    let hook_states = Arc::new(HookStates::new(kinds, Arc::clone(&states)));
    let watching = Arc::clone(&hook_states).watch(spool.clone(), cancel.clone());
    tasks.spawn(watching.instrument(debug_span!("hook_states")));

    Ok(Receiving {
        states,
        hook_states,
        delivery_notice: Arc::default(),
        unread_paths: UnreadPaths::default(),
        open_feeds: watch::Sender::new(1),
        agent: AgentAttributes { build, host_name },
        withheld: Withheld::new(deleted_sessions, &harnesses, &connectors),
        harnesses,
        connectors,
        roots,
        empty_folder,
        expiry,
        host,
        cursors,
        collector,
        counts,
        spool,
        passthrough,
        streams,
        state_disk_free_bytes,
        tasks,
        cancel,
    })
}

/// An agent whose receivers serve while it waits for its tenant, which [`Receiving::run`] takes
/// to start the rest.
#[must_use = "dropping it stops the receivers"]
pub struct Receiving {
    states: Arc<SessionStates>,
    hook_states: Arc<HookStates>,
    delivery_notice: Arc<Notify>,
    unread_paths: UnreadPaths,
    open_feeds: watch::Sender<usize>,
    agent: AgentAttributes,
    harnesses: Vec<Arc<dyn Harness>>,
    connectors: Vec<Arc<dyn Connector>>,
    roots: Roots,
    /// Where the sources start the harnesses' own programs.
    empty_folder: PathBuf,
    expiry: Option<SessionExpiry>,
    withheld: Withheld,
    host: HostId,
    cursors: CursorFile,
    collector: SocketAddr,
    counts: Arc<Counts>,
    spool: Spool,
    passthrough: Arc<Passthrough>,
    /// Each harness kind's declared hook stream.
    streams: FxHashMap<HarnessKind, StreamName>,
    state_disk_free_bytes: Option<watch::Receiver<u64>>,
    tasks: JoinSet<Result<(), AgentError>>,
    cancel: CancellationToken,
}

impl Receiving {
    /// States shared with the server, including hooks received before delivery starts.
    pub const fn states(&self) -> &Arc<SessionStates> {
        &self.states
    }

    /// The single waiter's signal that the collector took a request of any kind. A wake can cover
    /// several requests, and the collector can still be writing them to raw storage.
    pub const fn delivery_notice(&self) -> &Arc<Notify> {
        &self.delivery_notice
    }

    /// The files and folders the agent can't read now, kept current by each listing.
    pub const fn unread_paths(&self) -> &UnreadPaths {
        &self.unread_paths
    }

    /// The number of open live feeds: 1 until a server in this process counts them in a clone.
    /// While it is 0 the agent sends tailed lines and captured records at most every 5 s.
    pub const fn open_feeds(&self) -> &watch::Sender<usize> {
        &self.open_feeds
    }

    /// This host's id, which [`start`] loaded or created.
    pub const fn host(&self) -> HostId {
        self.host
    }

    /// Where the harnesses' and connectors' folders are on this site, as [`Runtime`] gave them.
    pub const fn roots(&self) -> &Roots {
        &self.roots
    }

    /// Runs the agent for `tenant`, from `TenantResolver`, showing the collector `token` with
    /// every request and tagging secrets under `policy`, until the `cancel` given to [`start`]
    /// fires.
    ///
    /// The receivers forward from now on, and the spool's OTLP requests are resent. It also runs
    /// a tailer per declared JSONL surface, a task per harness's and connector's source, the
    /// spool, the delivery of tailed and captured records and the agent's own report, first
    /// raising the process's open-file soft limit to `min(hard, 1024)` for the tailers' handles.
    /// `queue_disk` reads the free space on the disk that holds the collector's queue (`scry up`
    /// reads Docker's data folder): the agent stops forwarding while it reads less than
    /// [`DISK_FREE_BYTES_MIN`], and `None` turns that guard off. Fails when a part stops on its
    /// own.
    pub async fn run(
        self,
        tenant: TenantId,
        token: CollectorToken,
        policy: Arc<Policy>,
        queue_disk: Option<FreeBytesReader>,
    ) -> Result<(), AgentError> {
        let pacing = Pacing {
            open_files: tail::budget_for(tail::raise_open_file_limit()),
            held_retry: HeldRetry::default(),
            cursor_save: Duration::from_secs(30),
            report_interval: REPORT_INTERVAL,
        };
        self.serve(tenant, token, policy, queue_disk, pacing).await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one list of the parts to start, each after the ones it reads from"
    )]
    async fn serve(
        self,
        tenant: TenantId,
        token: CollectorToken,
        policy: Arc<Policy>,
        queue_disk: Option<FreeBytesReader>,
        pacing: Pacing,
    ) -> Result<(), AgentError> {
        let Self {
            states,
            hook_states,
            agent,
            harnesses,
            connectors,
            roots,
            empty_folder,
            expiry,
            withheld,
            host,
            cursors,
            collector,
            counts,
            spool,
            passthrough,
            streams,
            state_disk_free_bytes,
            mut tasks,
            delivery_notice,
            unread_paths,
            open_feeds,
            cancel,
        } = self;

        // Guard the collector's queue disk before anything forwards; without a guard, forwarding
        // never pauses.
        let queue_disk_free_bytes =
            guard_disk(Disk::CollectorQueue, queue_disk, &mut tasks, &cancel).await;
        let free = queue_disk_free_bytes
            .clone()
            .unwrap_or_else(|| watch::Sender::new(u64::MAX).subscribe());
        let forwarder = Forwarder::new(collector, token, free, delivery_notice);

        // The receivers forward from now on, and the resender sends what they spooled.
        let sanitizer = Sanitizer::new(Arc::clone(&policy)).withholding(withheld);
        let envelope = Arc::new(Envelope::new(tenant, host, &harnesses, agent));
        let otlp_forwarder = otlp_forwarder(&envelope, &sanitizer, &forwarder, &counts);
        passthrough.start_forwarding(Arc::clone(&otlp_forwarder));
        let (resend_sink, spooled) = mpsc::channel(RESEND_QUEUE);
        let resending = receive::resend(otlp_forwarder, spooled, cancel.clone());
        tasks.spawn(resending.instrument(debug_span!("resend")));

        // Start the tailers, the spool's reader and routers, the sources and the delivery.
        let (sink, tailed) = mpsc::channel(TAILED_QUEUE);
        let (held_sender, held) = watch::channel(deliver::Held::default());
        let tailers = Tailer::for_harnesses(
            &harnesses,
            &roots,
            &cursors.subscribe_files(),
            &sink,
            &held,
            &tail::Options {
                open_files: pacing.open_files,
                expiry,
                states: Arc::clone(&states),
            },
        );
        // Register every initial listing before the first snapshot can be published.
        states.start(&mut tasks, &harnesses, &roots, policy, &cancel);
        for tailer in tailers {
            let tailer = tailer.reporting_to(unread_paths.clone());
            tasks.spawn(tailer.run(cancel.clone()).instrument(debug_span!("tail")));
        }
        drop(sink);

        // Each source sends what it captures to a router of its own, so a source waiting on a
        // full delivery queue holds up no other's live records; the spool's reader and the
        // routers feed the delivery's second queue.
        let (queued_sink, queued) = mpsc::channel(CAPTURED_QUEUE);
        let reader = spool
            .reader(streams, queued_sink.clone(), resend_sink)
            .after(hook_states);
        tasks.spawn(reader.run(cancel.clone()).instrument(debug_span!("spool")));
        for source in sources_of(&harnesses, &connectors, &roots) {
            let resume = resume_for(source.as_ref(), cursors.databases());
            let (captured_sink, captured) = mpsc::channel(CAPTURED_QUEUE);
            let ctx = SourceCtx::new(resume, captured_sink, cancel.clone())
                .with_expiry(expiry)
                .with_empty_folder(empty_folder.clone());
            tasks.spawn(run_source(source, ctx).instrument(debug_span!("source")));
            let routing = spool
                .clone()
                .route(captured, queued_sink.clone(), cancel.clone());
            tasks.spawn(routing.instrument(debug_span!("spool")));
        }
        drop(queued_sink);

        let reporter = Reporter {
            envelope: Arc::clone(&envelope),
            forwarder: forwarder.clone(),
            counts: Arc::clone(&counts),
            state_disk_free_bytes,
            queue_disk_free_bytes,
            interval: pacing.report_interval,
        };
        let reporting = reporter.run(cancel.clone());
        tasks.spawn(reporting.instrument(debug_span!("report")));
        tasks.spawn(
            Delivery::new(
                tailed,
                open_feeds.subscribe(),
                envelope,
                sanitizer,
                forwarder,
                cursors,
                held_sender,
                pacing.held_retry,
                pacing.cursor_save,
                counts,
            )
            .run(queued, cancel.clone())
            .instrument(debug_span!("deliver")),
        );
        first_error(tasks, &cancel).await
    }
}

fn otlp_forwarder(
    envelope: &Arc<Envelope>,
    sanitizer: &Sanitizer,
    forwarder: &Forwarder,
    counts: &Arc<Counts>,
) -> Arc<OtlpForwarder> {
    Arc::new(OtlpForwarder {
        envelope: Arc::clone(envelope),
        sanitizer: sanitizer.clone(),
        forwarder: forwarder.clone(),
        counts: Arc::clone(counts),
    })
}

/// How the agent paces its parts: the open files its tailers may hold, how a held file is
/// retried, the least time between two cursor saves and how often it reports; a test shortens
/// them.
#[derive(Clone, Copy, Debug)]
struct Pacing {
    open_files: usize,
    held_retry: HeldRetry,
    cursor_save: Duration,
    report_interval: Duration,
}

/// Starts the free-space guard on `disk` in `tasks` once it has read `reader` once; its readings,
/// or `None` while the guard is off.
async fn guard_disk(
    disk: Disk,
    reader: Option<FreeBytesReader>,
    tasks: &mut JoinSet<Result<(), AgentError>>,
    cancel: &CancellationToken,
) -> Option<watch::Receiver<u64>> {
    let guard = DiskGuard::start(disk, reader).await?;
    let free_bytes = guard.subscribe();
    tasks.spawn(
        guard
            .run(cancel.clone())
            .instrument(debug_span!("disk_guard")),
    );
    Some(free_bytes)
}

/// Waits for every task in `tasks`; the first to fail cancels the rest, and its error is the
/// result.
async fn first_error(
    mut tasks: JoinSet<Result<(), AgentError>>,
    cancel: &CancellationToken,
) -> Result<(), AgentError> {
    let mut outcome = Ok(());
    while let Some(joined) = tasks.join_next().await {
        let result = joined.expect("agent tasks don't panic");
        if let Err(error) = result {
            cancel.cancel();
            if outcome.is_ok() {
                outcome = Err(error);
            }
        }
    }
    outcome
}

/// The acknowledged cursors of the streams `source` emits on, which it resumes from.
fn resume_for(source: &dyn Source, databases: &[DatabaseCursor]) -> Box<[AgentCursor]> {
    let streams = &source.descriptor().streams;
    databases
        .iter()
        .filter(|cursor| streams.contains(&cursor.stream))
        .cloned()
        .map(AgentCursor::Database)
        .collect()
}

/// Every source of `harnesses` and `connectors`, which read their folders under `roots`.
fn sources_of(
    harnesses: &[Arc<dyn Harness>],
    connectors: &[Arc<dyn Connector>],
    roots: &Roots,
) -> Vec<Box<dyn Source>> {
    let harness_sources = harnesses.iter().flat_map(|harness| harness.sources(roots));
    let connector_sources = connectors
        .iter()
        .flat_map(|connector| connector.sources(roots));
    harness_sources.chain(connector_sources).collect()
}

/// Runs one source until it ends. A source that stops on an error is logged and leaves the
/// rest running: its records wait for the next start, which resumes it from its cursors.
async fn run_source(source: Box<dyn Source>, ctx: SourceCtx) -> Result<(), AgentError> {
    if let Err(error) = source.run(ctx).await {
        let streams = &source.descriptor().streams;
        error!(
            error = &error as &dyn std::error::Error,
            ?streams,
            "a source stopped"
        );
    }
    Ok(())
}
