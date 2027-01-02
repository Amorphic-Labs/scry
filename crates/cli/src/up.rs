//! `scry up` and `scry down`.

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead, IsTerminal as _, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::AsFd as _;
use std::path::PathBuf;
use std::pin::{Pin, pin};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use backon::Retryable;
use listenfd::ListenFd;
use scry_agent::{AgentConfig, FreeBytesReader, Receiving, Runtime, SpoolAction, StateError};
use scry_connector_scry::Scry;
use scry_connector_t3code::T3Code;
use scry_harness_antigravity::Antigravity;
use scry_harness_claude_code::ClaudeCode;
use scry_harness_codex::Codex;
use scry_harness_grok_build::GrokBuild;
use scry_harness_synthetic::Synthetic;
use scry_pipeline::{Connector, DeletedSessions, Harness, HostContext, Roots};
use scry_platform::SingleTenant;
use scry_schema::{HostName, Person, TenantId};
use scry_server::{ContainerId, ContainerIds, HostPerson, Listeners, Roles, ServerConfig, Stores};
use scry_store::{
    CheckInstallIdError, ClickHouse, ClickHouseConfig, InstallId, Postgres, PostgresConfig,
    StoredInstallId, WorktreeSlug, migrate_clickhouse, prepare_migrations,
};
use sd_notify::NotifyState;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::backup;
use crate::config::{Config, home_dir};
use crate::docker::{self, Compose, ComposeLimit, ContainerState, Part, Volume};
use crate::files;
use crate::port_holder::PortHolder;
use crate::secrets::Secrets;
use crate::site::Site;
use crate::status::answers_http_ok;
use crate::terminal::{AtPath as _, Failure, Next, ShellPath, is_confirmed};
use crate::{deletion_list, restore, upkeep};

/// How often `scry up` checks its containers.
const SUPERVISE_EVERY: Duration = Duration::from_secs(15);

/// How long a holder of down's lock waits for every `scry up` to end: `scry down` before it ends
/// or drops a worktree's databases, and a starting `up` before it clears down's mark.
// Well past a supervision tick plus the server's shutdown, and a starting `up`'s migrations.
const UPS_END_WITHIN: Duration = Duration::from_secs(120);

/// The file in the run folder that `scry down` holds an exclusive lock on while it runs. The
/// kernel releases the lock however down ends, a kill included, so it leaves nothing stale.
const DOWN_LOCK: &str = "down.lock";

/// The file `scry down` writes into the run folder once it has removed the containers, and `up`
/// removes under down's lock when it starts, so supervision tells down's removing from a failure.
const DOWN_MARK: &str = "down";

/// The file in the run folder that every `scry up` holds a shared lock on for its whole life, so
/// `scry restore` can tell that one runs, and `scry down --delete-data` and a starting `up` that
/// finds down's mark can wait for each to end.
/// Like down's, the kernel releases it however `up` ends.
const UP_LOCK: &str = "up.lock";

/// Older versions refuse to open the stores while this file exists. Keep it until the new
/// server has actually finished repeating the deletions.
pub(crate) const RESTORE_MARK: &str = "restoring";

pub(crate) const CHECKING_DELETIONS: &[u8] = b"checking deletions";

/// Both stores were restored. A start can check their list, but a backup must still wait.
pub(crate) fn is_checking_deletions(site: &Site) -> anyhow::Result<bool> {
    let path = site.run_dir().join(RESTORE_MARK);
    match fs::read(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        read => Ok(read.at("cannot read", &path)? == CHECKING_DELETIONS),
    }
}

// Taking the locks creates files and clearing the stop mark deletes one. Check first.
async fn check_formats(site: &Site, action: SpoolAction) -> anyhow::Result<()> {
    let spool = site.spool_dir();
    let deleted = site.deleted_sessions_path();
    tokio::task::spawn_blocking(move || {
        match scry_agent::check_spool_format(&spool, action) {
            Err(StateError::NewerFormat(newer)) if action == SpoolAction::Delete => {
                let format = newer.format.clone();
                let next = Next::NewerScry {
                    found: format.found,
                    discard: Some(spool),
                };
                let failure = Failure::of(newer, next);
                return Err(anyhow::Error::from(format).context(failure));
            }
            checked => checked?,
        }
        DeletedSessions::check_format(&deleted)?;
        Ok(())
    })
    .await?
}

/// Waits for any running `scry down` to end, and for an `up` that a finished down stopped to end,
/// starts the agent's receivers on the listeners
/// systemd `kept` or new ones, which spool what they receive meanwhile, waits for Docker, starts
/// the stores until healthy, runs the migrations, starts the collector, then the rest of the agent
/// and the server, and restarts any container that stops, in the same order, until a signal or
/// `scry down` removes the containers. The agent or server stopping on its own fails `up`. A
/// worktree starts only its own collector against the dev stores, which `just services-up`
/// starts.
pub(crate) async fn up(site: &Site, mut kept: Vec<KeptListener>) -> anyhow::Result<()> {
    check_formats(site, SpoolAction::Read).await?;
    let _running = take_up_lock_clearing_downs_mark(site).await?;
    let ran = async {
        // Closed first, so a port the config now gives another role is free for its check and
        // its bind.
        remove_stored(take_leftover(&mut kept, &site.config().agent));

        // The receivers serve from here on, before Docker answers, so a harness's OTel waits in
        // the spool while Docker and the stores start.
        check_ports(site, own_ports(site.config(), &kept)).await?;
        let cancel = CancellationToken::new();
        let deleted_sessions = Arc::new(site.deleted_sessions()?);
        let agent = start_agent(site, kept, &deleted_sessions, &cancel).await?;

        // Everything the compose commands need, before any container starts.
        docker::wait_for_docker().await?;
        check_ports(site, container_ports(site).await?).await?;
        let secrets = ensure_secrets(site).await?;
        files::write(site)?;

        // Stores until healthy, then migrations, then the collector, whose exporter reads the raw
        // tables' columns once at startup.
        let roles = Roles {
            harnesses: harnesses_on(site),
            connectors: connectors().into(),
        };
        let started = async {
            start_stores(site, &secrets).await?;
            let prepared = prepare_stores(site, &secrets, &deleted_sessions).await?;
            start_collector(site, &secrets).await?;
            Ok(prepared)
        }
        .await;
        let Flow::Continue((stores, tenant)) = settle(site, started).await? else {
            return Ok(());
        };
        // Boxed: the stores' clients make `run`'s future too large to hold inline.
        let services = serve(
            site,
            stores,
            tenant,
            &secrets,
            roles,
            agent,
            deleted_sessions,
            &cancel,
        );
        Box::pin(run(site, &secrets, services, &cancel)).await
    }
    .await;
    yield_to_down(site, ran).await
}

/// Takes a starting `up`'s lock under down's, so `up` starts nothing while a down removes
/// containers, drops databases or a restore replaces data, and clears down's mark once every
/// other `up` has ended, waiting up to [`UPS_END_WITHIN`] for them; past that it fails and keeps
/// the mark.
async fn take_up_lock_clearing_downs_mark(site: &Site) -> anyhow::Result<UpLock> {
    let lock = DownLock::take(site).await?;
    if !is_checking_deletions(site)? || !deletion_list::is_restore_pending(site)? {
        lock.refuse_unfinished_restore()?;
    }
    // An `up` that a finished down stopped stops only once it reads the mark; cleared earlier, it
    // would restart the containers down removed.
    if lock.mark.exists() {
        lock.wait_for_ups_to_end()
            .await
            .context("a `scry up` that `scry down` stopped hasn't ended")?;
    }
    lock.clear_mark()?;
    lock.take_up_lock()
}

/// `up`'s result, unless a `scry down` finished meanwhile: then down wins over any failure, which
/// is logged, and `up` ends with exit 0, which systemd leaves down. A failure would restart `up`,
/// whose first step clears down's mark and starts the containers again.
async fn yield_to_down(site: &Site, ran: anyhow::Result<()>) -> anyhow::Result<()> {
    match ran {
        Err(error) if matches!(down_finished(site).await, Ok(true)) => {
            tracing::error!(
                error = %format_args!("{error:#}"),
                "scry down finished meanwhile; up stops"
            );
            Ok(())
        }
        ran => ran,
    }
}

/// A port scry listens on at 127.0.0.1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OwnedPort {
    port: u16,
    /// What listens on it, as an error names it.
    role: &'static str,
    /// The key of `config.toml` that sets it.
    key: &'static str,
}

/// The ports this process binds: the agent's, except an OTLP port whose listener systemd `kept`,
/// and the server's.
fn own_ports(config: &Config, kept: &[KeptListener]) -> Vec<OwnedPort> {
    let is_kept = |port| kept.iter().any(|kept| kept.port() == Some(port));
    let otlp = [
        OwnedPort {
            port: config.agent.otlp_grpc_port,
            role: "the agent's OTLP/gRPC port",
            key: "agent.otlp_grpc_port",
        },
        OwnedPort {
            port: config.agent.otlp_http_port,
            role: "the agent's OTLP/HTTP port",
            key: "agent.otlp_http_port",
        },
    ];
    otlp.into_iter()
        .filter(|owned| !is_kept(owned.port))
        .chain([
            OwnedPort {
                port: config.agent.hook_port,
                role: "the agent's hook port",
                key: "agent.hook_port",
            },
            OwnedPort {
                port: config.server.port,
                role: "the server's port",
                key: "server.port",
            },
            OwnedPort {
                port: config.server.admin_port,
                role: "the server's admin port",
                key: "server.admin_port",
            },
        ])
        .collect()
}

/// The ports of the containers this site starts, less those of a container that already runs.
async fn container_ports(site: &Site) -> anyhow::Result<Vec<OwnedPort>> {
    // The install's collector project is the stores' project, so one read covers all three.
    let containers = site.collector().fetch_containers().await?;
    Ok(ports_to_start(
        site.config(),
        site.worktree().is_none(),
        &containers,
    ))
}

/// The collector's ports and, where the site `starts_stores`, the stores', less those of a part
/// that already runs among `containers`.
fn ports_to_start(
    config: &Config,
    starts_stores: bool,
    containers: &[(Part, ContainerState)],
) -> Vec<OwnedPort> {
    let collector = [
        OwnedPort {
            port: config.collector.otlp_grpc_port,
            role: "the collector's OTLP/gRPC port",
            key: "collector.otlp_grpc_port",
        },
        OwnedPort {
            port: config.collector.health_port,
            role: "the collector's health check port",
            key: "collector.health_port",
        },
    ];
    let clickhouse = [
        OwnedPort {
            port: config.stores.clickhouse_http_port,
            role: "ClickHouse's HTTP port",
            key: "stores.clickhouse_http_port",
        },
        OwnedPort {
            port: config.stores.clickhouse_native_port,
            role: "ClickHouse's native port",
            key: "stores.clickhouse_native_port",
        },
    ];
    let postgres = [OwnedPort {
        port: config.stores.postgres_port,
        role: "Postgres's port",
        key: "stores.postgres_port",
    }];
    let parts: [(Part, &[OwnedPort]); 3] = [
        (Part::Collector, &collector),
        (Part::ClickHouse, &clickhouse),
        (Part::Postgres, &postgres),
    ];
    parts
        .into_iter()
        .filter(|&(part, _)| starts_stores || part == Part::Collector)
        .filter(|&(part, _)| {
            !containers
                .iter()
                .any(|&(listed, state)| listed == part && state != ContainerState::Stopped)
        })
        .flat_map(|(_, ports)| ports.iter().copied())
        .collect()
}

/// That a process holds a port `scry up` needs: which one, what it is for and the holder.
#[derive(Debug, thiserror::Error)]
enum TakenPortError {
    #[error(
        "port {port}, {role} in worktree {}'s port block, is held by {holder}: stop it, or rename \
         the worktree, whose name sets its block",
        worktree.as_str()
    )]
    InWorktree {
        port: u16,
        role: &'static str,
        worktree: WorktreeSlug,
        holder: PortHolder,
    },
    #[error("scry already runs: port {port}, {role}, is held by {holder}")]
    ByScry {
        port: u16,
        role: &'static str,
        holder: PortHolder,
    },
    #[error(
        "port {port}, {role}, is held by {holder}: stop it, or set `{key}` to a free port in \
         scry's config.toml, in ~/.config/scry unless you moved it"
    )]
    ByAnother {
        port: u16,
        role: &'static str,
        /// The config key that moves it.
        key: &'static str,
        holder: PortHolder,
    },
}

/// Fails, before they are bound, when another process holds one of `ports`, naming its role, the
/// holder and the config key that moves it.
async fn check_ports(site: &Site, ports: Vec<OwnedPort>) -> anyhow::Result<()> {
    let Some(OwnedPort { port, role, key }) = ports.into_iter().find(|owned| is_taken(owned.port))
    else {
        return Ok(());
    };
    // It reads every process's fds, so off the runtime.
    let holder = tokio::task::spawn_blocking(move || PortHolder::find(port)).await?;
    match site.worktree() {
        Some(worktree) => bail!(Failure::of(
            TakenPortError::InWorktree {
                port,
                role,
                worktree: worktree.clone(),
                holder,
            },
            Next::run("once the port is free, run ", "scry up", " again"),
        )),
        None if holder.is_scry() => bail!(Failure::of(
            TakenPortError::ByScry { port, role, holder },
            Next::run(
                "",
                "scry open",
                " opens the one that runs, and `scry down` stops it",
            ),
        )),
        None => bail!(Failure::of(
            TakenPortError::ByAnother {
                port,
                role,
                key,
                holder,
            },
            Next::run(
                "once the port is free or another is set, run ",
                "scry up",
                " again",
            ),
        )),
    }
}

/// Whether something already listens on `port` at 127.0.0.1. A port below 1024, which this user
/// may not bind, counts as free: Docker binds a store's as root.
fn is_taken(port: u16) -> bool {
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .is_err_and(|error| error.kind() == io::ErrorKind::AddrInUse)
}

#[derive(Debug, thiserror::Error)]
enum SecretsGoneError {
    #[error("{} doesn't exist", path.display())]
    InWorktree { path: PathBuf },
    #[error("the store volumes exist but {} doesn't", path.display())]
    BesideVolumes { path: PathBuf },
}

/// Reads the passwords, creating them on the install's first start, which the store volumes
/// decide: volumes without `secrets.env` would reject new passwords, so `up` stops and names the
/// two ways out. An older file gains the passwords it lacks; a worktree only reads the file.
async fn ensure_secrets(site: &Site) -> anyhow::Result<Secrets> {
    let path = site.secrets_path();
    if !path.exists() {
        if site.worktree().is_some() {
            bail!(Failure::of(
                SecretsGoneError::InWorktree { path },
                Next::run("start the dev stores with ", "just services-up", "")
            ));
        }
        if docker::volume_exists(&site.stores().volume(Volume::PostgresData)).await? {
            bail!(Failure::of(
                SecretsGoneError::BesideVolumes { path },
                Next::run(
                    "restore the file from a backup, or delete the stores' data with ",
                    "scry down --delete-data",
                    "",
                ),
            ));
        }
        files::create_private_dir(site.state_dir())?;
        Secrets::create(&path)?;
    } else if site.worktree().is_none() {
        Secrets::add_missing(&path)?;
    }
    Secrets::read(&path)
}

/// The install starts its stores and waits for their health checks; a worktree waits for the
/// dev stores to be healthy.
async fn start_stores(site: &Site, secrets: &Secrets) -> anyhow::Result<()> {
    let stores = site.stores();
    if site.worktree().is_none() {
        docker::ensure_network().await?;
        return stores
            .run(
                &["up", "--detach", "--wait", "clickhouse", "postgres"],
                secrets,
            )
            .await;
    }
    // A failed `docker ps` can't pass by waiting, so only unhealthy stores are retried.
    (|| async {
        let containers = stores.fetch_containers().await?;
        Ok(check_stores_healthy(&containers)?)
    })
    .retry(docker::backoff(10))
    .when(is_unhealthy_stores)
    .await
}

/// The dev stores' containers aren't all running and healthy.
#[derive(Debug, thiserror::Error)]
#[error("the dev stores are not healthy: run `just services-up`")]
struct UnhealthyStoresError;

fn is_unhealthy_stores(error: &anyhow::Error) -> bool {
    error.is::<UnhealthyStoresError>()
}

/// Fails unless every store's container is running and healthy.
fn check_stores_healthy(containers: &[(Part, ContainerState)]) -> Result<(), UnhealthyStoresError> {
    if Part::STORES
        .iter()
        .all(|&part| containers.contains(&(part, ContainerState::Running)))
    {
        Ok(())
    } else {
        Err(UnhealthyStoresError)
    }
}

/// Connects the stores and checks that they hold one install id, and no restored sessions that may
/// have been deleted since ([`deletion_list::check_restored`]). On the install, when stores that
/// have migrated before have a migration pending, it takes a snapshot first; with none pending,
/// it frees the snapshots someone deleted from the backups folder. Then it runs Postgres
/// migrations, then ClickHouse's, whose readers read the install's tenant, records the install id
/// in a store that lacks it, and returns the stores with that tenant, which the first run draws
/// and stores in Postgres.
///
/// Last it checks that `deleted_sessions` lost nothing ([`deletion_list::check_complete`]).
async fn prepare_stores(
    site: &Site,
    secrets: &Secrets,
    deleted_sessions: &DeletedSessions,
) -> anyhow::Result<(Stores, TenantId)> {
    let database = site.database();
    let config = postgres_config(site, secrets);
    let postgres = Postgres::connect(&config, database.clone()).await?;
    let clickhouse = ClickHouse::new(&clickhouse_config(site, secrets), database);
    let sets = scry_server::migration_sets();
    let stored_id = match StoredInstallId::check(&clickhouse, &postgres).await {
        Err(mismatch @ CheckInstallIdError::Mismatch { .. }) => {
            bail!(Failure::of(mismatch, mismatch_way_out(site)))
        }
        checked => checked?,
    };
    deletion_list::check_restored(site, &config, deleted_sessions, &clickhouse).await?;
    if let StoredInstallId::Agreed(install) = stored_id {
        deletion_list::witness_first(deleted_sessions, install)?;
    }
    if site.worktree().is_none() && postgres.has_migrated().await? {
        let pending = prepare_migrations(&clickhouse, &postgres, &sets).await?;
        if pending.is_empty() {
            if let Err(error) = backup::free_deleted_snapshots(site).await {
                tracing::warn!(
                    error = %format_args!("{error:#}"),
                    "cannot free deleted snapshots; the next start tries again"
                );
            }
        } else {
            backup::snapshot_before_migrating(site, secrets, &clickhouse, &pending)
                .await
                .context("cannot take the snapshot before migrating")?;
        }
    }
    let (tenant, install) = backup::while_migrating(site, async {
        postgres.migrate().await?;
        #[expect(
            clippy::disallowed_methods,
            reason = "the install's tenant is drawn once and then read back from Postgres"
        )]
        let drawn = TenantId::from_uuid(Uuid::new_v4());
        let tenant = postgres.install_tenant(drawn).await?;
        migrate_clickhouse(&clickhouse, &postgres, &sets, tenant).await?;
        #[expect(
            clippy::disallowed_methods,
            reason = "a new install's id is drawn once and then read back from the stores"
        )]
        let install = stored_id
            .record(&clickhouse, &postgres, || {
                InstallId::from_uuid(Uuid::new_v4())
            })
            .await?;
        Ok((tenant, install))
    })
    .await?;
    let stores = Stores {
        clickhouse,
        postgres,
    };
    deletion_list::check_complete(site, deleted_sessions, &stores, tenant, install).await?;
    Ok((stores, tenant))
}

/// How to get out of stores that hold different install ids: the install restores both from one
/// backup; a worktree, whose dev stores take no restore, drops its two databases.
fn mismatch_way_out(site: &Site) -> Next {
    match site.worktree() {
        None => Next::run(
            "",
            format!("ls {}", ShellPath(&backup::backups_dir(site))),
            " lists the backups; restore both stores from one with `scry restore <name>`",
        ),
        Some(_) => Next::run(
            "drop this worktree's two databases with ",
            "scry down --delete-data",
            "",
        ),
    }
}

/// The built-in harnesses, checking their quota only when `agent` says they may.
pub(crate) fn harnesses(agent: &AgentConfig) -> [Arc<dyn Harness>; 4] {
    let can_check_quota = agent.can_check_quota;
    [
        Arc::new(ClaudeCode { can_check_quota }),
        Arc::new(Codex { can_check_quota }),
        Arc::new(Antigravity),
        Arc::new(GrokBuild),
    ]
}

/// The harnesses `up` runs on `site`: the built-in ones and, in a worktree, the synthetic one the
/// end-to-end test drives.
pub(crate) fn harnesses_on(site: &Site) -> Vec<Arc<dyn Harness>> {
    let mut running = Vec::from(harnesses(&site.config().agent));
    if site.worktree().is_some() {
        running.push(Arc::new(Synthetic));
    }
    running
}

/// The connectors `up` runs.
fn connectors() -> [Box<dyn Connector>; 2] {
    [Box::new(Scry), Box::new(T3Code)]
}

/// How many listeners systemd's file descriptor store keeps, the OTLP gRPC and HTTP ones: the unit's
/// `FileDescriptorStoreMax`.
pub(crate) const STORED_LISTENERS: usize = 2;

/// A listener systemd's file descriptor store kept across a restart, with the name it was stored
/// under.
pub(crate) struct KeptListener {
    name: String,
    listener: std::net::TcpListener,
}

impl KeptListener {
    /// The port it listens on; `None` when the socket can't say.
    fn port(&self) -> Option<u16> {
        Some(self.listener.local_addr().ok()?.port())
    }
}

/// The listeners systemd's file descriptor store kept across a restart, which it passes in
/// `LISTEN_FDS` and names in `LISTEN_FDNAMES`; none outside systemd. Taking them removes
/// `LISTEN_FDS` and `LISTEN_PID` from the environment, which is sound only while no other thread
/// runs, so `main` takes them before it starts the runtime.
pub(crate) fn kept_listeners() -> Vec<KeptListener> {
    let names = std::env::var("LISTEN_FDNAMES").unwrap_or_default();
    let mut fds = ListenFd::from_env();
    // Only `store_listener` fills the store, with TCP listeners.
    (0..fds.len())
        .zip(names.split(':'))
        .filter_map(|(index, name)| {
            let listener = fds.take_tcp_listener(index).ok().flatten()?;
            Some(KeptListener {
                name: name.to_owned(),
                listener,
            })
        })
        .collect()
}

/// The listeners among `kept` whose port the agent's `config` no longer gives OTLP, or that can't
/// say their port, taken out of it.
fn take_leftover(kept: &mut Vec<KeptListener>, config: &AgentConfig) -> Vec<KeptListener> {
    let otlp_ports = [config.otlp_grpc_port, config.otlp_http_port];
    kept.extract_if(.., |kept| {
        !kept.port().is_some_and(|port| otlp_ports.contains(&port))
    })
    .collect()
}

/// The listener among `kept` on `port`, taken out of it.
fn take_kept(kept: &mut Vec<KeptListener>, port: u16) -> Option<std::net::TcpListener> {
    let index = kept.iter().position(|kept| kept.port() == Some(port))?;
    Some(kept.swap_remove(index).listener)
}

/// The listener on `port` among `kept`, else a new one, which goes to systemd's file descriptor
/// store. A kept one is in the store already, and isn't sent again: systemd refuses a second copy
/// while the store is full and drops it as a duplicate otherwise.
async fn take_kept_or_listen(
    kept: &mut Vec<KeptListener>,
    port: u16,
) -> anyhow::Result<TcpListener> {
    let Some(listener) = take_kept(kept, port) else {
        let listener = listen(port).await?;
        store_listener(port, &listener);
        return Ok(listener);
    };
    listener
        .set_nonblocking(true)
        .and_then(|()| TcpListener::from_std(listener))
        .with_context(|| cannot_listen("take over the listener on", port))
}

/// Removes from systemd's file descriptor store each listener in `leftover`, kept for a port the
/// config no longer gives OTLP, and closes it, so its port is free and the store has room for the
/// new port's. systemd handles the removals after they are sent, so this waits for it to close its
/// copies before a port check binds one of those ports.
fn remove_stored(leftover: Vec<KeptListener>) {
    if leftover.is_empty() {
        return;
    }
    for kept in leftover {
        let port = kept.port();
        let state = [NotifyState::FdStoreRemove, NotifyState::FdName(&kept.name)];
        match sd_notify::notify(&state) {
            Ok(()) => tracing::info!(
                name = kept.name,
                ?port,
                "a listener kept for a port no longer configured left systemd's file descriptor \
                 store"
            ),
            Err(error) => tracing::warn!(
                error = &error as &dyn std::error::Error,
                name = kept.name,
                ?port,
                "cannot remove a listener from systemd's file descriptor store"
            ),
        }
    }
    if let Err(error) = wait_for_systemd() {
        tracing::warn!(
            error = &error as &dyn std::error::Error,
            "cannot wait for systemd to remove the listeners; a port check may find them open"
        );
    }
}

/// Waits until systemd has handled every message this process sent before (`BARRIER=1`): it
/// closes the pipe end the barrier carries once it reaches it, which ends the read.
fn wait_for_systemd() -> io::Result<()> {
    let (mut reader, writer) = io::pipe()?;
    sd_notify::notify_with_fds(&[NotifyState::Custom("BARRIER=1")], &[writer.as_fd()])?;
    drop(writer);
    io::copy(&mut reader, &mut io::sink()).map(drop)
}

/// Sends the OTLP `listener` bound on `port` to systemd's file descriptor store, which keeps it, and
/// the connections waiting on it, while scry restarts; outside systemd, does nothing. It is
/// stored as `otlp-<port>`, a name no other stored socket has, so removing a leftover by its name
/// takes only that socket. The hook port stays out: `scry hook` spools when it is closed. A
/// failed send is logged, and the next start binds that port anew.
fn store_listener(port: u16, listener: &TcpListener) {
    let name = format!("otlp-{port}");
    let state = [NotifyState::FdStore, NotifyState::FdName(&name)];
    if let Err(error) = sd_notify::notify_with_fds(&state, &[listener.as_fd()]) {
        tracing::warn!(
            error = &error as &dyn std::error::Error,
            name,
            "cannot keep a listener in systemd's file descriptor store"
        );
    }
}

/// Starts the agent's receivers on the OTLP listeners systemd `kept`, matched by port, or new
/// ones, and a new hook listener, keeping the OTLP ones in systemd's store; until the agent runs,
/// they spool what they receive.
async fn start_agent(
    site: &Site,
    mut kept: Vec<KeptListener>,
    deleted_sessions: &Arc<DeletedSessions>,
    cancel: &CancellationToken,
) -> anyhow::Result<Receiving> {
    let config = site.config();
    let kept_count = kept.len();
    let listeners = scry_agent::Listeners {
        grpc: take_kept_or_listen(&mut kept, config.agent.otlp_grpc_port).await?,
        http: take_kept_or_listen(&mut kept, config.agent.otlp_http_port).await?,
        hook: listen(config.agent.hook_port).await?,
    };
    let runtime = Runtime {
        collector: SocketAddr::from((Ipv4Addr::LOCALHOST, config.collector.otlp_grpc_port)),
        state_dir: site.agent_state_dir(),
        scry_state_dir: site.state_dir().to_owned(),
        harnesses: harnesses_on(site),
        connectors: connectors().map(Arc::from).into(),
        roots: roots(site)?,
        receive_limit_bytes: config.agent.receive_limit_bytes,
        expiry: config.server.delete_sessions_after_days,
        deleted_sessions: Arc::clone(deleted_sessions),
        state_disk: Some(scry_agent::free_bytes_on(site.state_dir().to_owned())),
        build: crate::BUILD,
        host_name: host_name(),
    };
    let receiving = scry_agent::start(runtime, listeners, cancel).await?;
    tracing::info!(
        otlp_grpc_port = config.agent.otlp_grpc_port,
        otlp_http_port = config.agent.otlp_http_port,
        kept_from_restart = kept_count,
        "the agent's receivers are listening"
    );
    Ok(receiving)
}

/// Where the harnesses' and connectors' folders are on this site.
pub(crate) fn roots(site: &Site) -> anyhow::Result<Roots> {
    let checkout = std::env::current_dir().context("cannot read the current folder")?;
    Ok(site.roots(home_dir()?, &checkout, |key| std::env::var_os(key)))
}

/// Runs `services`, the rest of the agent and the server, beside the containers' supervision until
/// a signal or `scry down` ends it, which fires `cancel`; the services stopping on their own fails
/// `up`.
async fn run(
    site: &Site,
    secrets: &Secrets,
    services: impl Future<Output = anyhow::Result<()>>,
    cancel: &CancellationToken,
) -> anyhow::Result<()> {
    tokio::pin!(services);
    tokio::select! {
        never = upkeep::run(site, secrets) => match never {},
        supervised = supervise(site, secrets) => {
            cancel.cancel();
            services.await?;
            supervised
        }
        served = &mut services => {
            served?;
            bail!(Failure::new("the agent and server stopped", Next::look_at_scry()))
        }
    }
}

/// The agent, whose receivers already serve, and the server in this process, until `cancel` fires
/// or one of them stops, which stops the other.
#[expect(
    clippy::too_many_arguments,
    reason = "`up` hands over each part it started, once"
)]
async fn serve(
    site: &Site,
    stores: Stores,
    tenant: TenantId,
    secrets: &Secrets,
    roles: Roles,
    agent: Receiving,
    deleted_sessions: Arc<DeletedSessions>,
    cancel: &CancellationToken,
) -> anyhow::Result<()> {
    let config = site.config();
    let port = config.server.port;
    let listeners = Listeners {
        api: listen(port).await?,
        admin: listen(config.server.admin_port).await?,
        sign_in_key: secrets.sign_in_key(),
        delivery_notice: Arc::clone(agent.delivery_notice()),
        states: Arc::clone(agent.states()),
        open_feeds: agent.open_feeds().clone(),
        deleted_sessions,
        restore_pending: restore::is_pending(site)?,
        unread_paths: agent.unread_paths().clone(),
    };
    let host = host_context(
        site,
        agent.roots().clone(),
        &std::env::var_os("PATH").unwrap_or_default(),
        std::env::current_exe().context("cannot find the scry binary's path")?,
    );
    tracing::info!(
        otlp_grpc_port = config.agent.otlp_grpc_port,
        otlp_http_port = config.agent.otlp_http_port,
        web_app = %format_args!("http://127.0.0.1:{port}"),
        "the agent and server are starting"
    );
    // Only for a person who watches, since a log would keep the link.
    if io::stderr().is_terminal() {
        let link = secrets
            .sign_in_key()
            .link(&format!("http://127.0.0.1:{port}"));
        crate::eprint(format_args!("Open scry: {link}"));
    }
    if let Some(person) = fetch_host_person(config.agent.person.clone()).await {
        scry_server::record_host_person(&stores, tenant, agent.host(), &person)
            .await
            .context("cannot record the host's person")?;
    }
    let queue_disk = queue_disk(docker::fetch_data_folder().await);
    let token = secrets.collector_token();
    let policy = Arc::new(secrets.compile_policy(&config.agent.ignored_secrets));
    let agent = pin!(async { Ok(agent.run(tenant, token, policy, queue_disk).await?) });
    let server_config = ServerConfig {
        containers: fetch_container_ids(site).await,
        build: crate::BUILD,
        ..config.server_for_host(std::fs::read_link("/etc/localtime").ok().as_deref())
    };
    let server = pin!(async {
        Ok(scry_server::run(
            stores,
            Arc::new(SingleTenant::new(tenant)),
            roles,
            host,
            server_config,
            listeners,
            cancel.clone(),
        )
        .await?)
    });
    run_together(cancel, agent, server).await
}

/// This machine's hostname as `uname` states it; none when it states one that isn't UTF-8 or isn't
/// a [`HostName`] (empty, or holding a control character).
fn host_name() -> Option<HostName> {
    rustix::system::uname()
        .nodename()
        .to_str()
        .ok()?
        .parse()
        .ok()
}

/// Whose usage this host's records are: `[agent] person`, else `git config user.email`; none when
/// neither names one. The email is personal data, so nothing here logs it.
async fn fetch_host_person(configured: Option<Person>) -> Option<HostPerson> {
    if let Some(person) = configured {
        return Some(HostPerson::Configured(person));
    }
    let output = tokio::process::Command::new("git")
        .args(["config", "--get", "user.email"])
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    let email = String::from_utf8(output.stdout).ok()?;
    let email: Person = email.parse().ok()?;
    output
        .status
        .success()
        .then_some(HostPerson::FromGit(email))
}

/// The containers of `site`'s collector and stores, whose CPU and memory the server reports; none
/// of a project Docker didn't list, with the cause logged.
async fn fetch_container_ids(site: &Site) -> ContainerIds {
    // A worktree's stores are the dev stores' project, and its collector its own project's.
    let stores = site.stores().fetch_container_ids().await;
    let collector = site.collector().fetch_container_ids().await;
    container_ids([stores, collector])
}

/// The ids of each project's listing that came back; a failed listing, logged, lists none.
fn container_ids(listings: [anyhow::Result<Vec<(Part, ContainerId)>>; 2]) -> ContainerIds {
    let mut listed: Vec<(Part, ContainerId)> = Vec::new();
    for listing in listings {
        match listing {
            Ok(ids) => listed.extend(ids),
            Err(error) => {
                tracing::info!(error = %format_args!("{error:#}"), "cannot list scry's containers");
            }
        }
    }
    let id = |part| {
        listed
            .iter()
            .find(|&&(listed_part, _)| listed_part == part)
            .map(|(_, id)| id.clone())
    };
    ContainerIds {
        collector: id(Part::Collector),
        clickhouse: id(Part::ClickHouse),
        postgres: id(Part::Postgres),
    }
}

/// A reader of the free space on Docker's `data_folder`, which holds the collector's queue;
/// `None`, with the cause logged, when Docker didn't name the folder, which turns the agent's
/// free-space guard off.
fn queue_disk(data_folder: anyhow::Result<PathBuf>) -> Option<FreeBytesReader> {
    data_folder
        .inspect_err(|error| {
            tracing::info!(error = %format_args!("{error:#}"), "cannot find Docker's data folder");
        })
        .ok()
        .map(scry_agent::free_bytes_on)
}

/// What `site`'s harnesses detect and plan with: the folders of `path_variable` (`PATH`'s
/// value), the scry binary at `scry_binary` and the site's agent ports, so a worktree's plan
/// names the worktree's ports.
fn host_context(
    site: &Site,
    roots: Roots,
    path_variable: &OsStr,
    scry_binary: PathBuf,
) -> HostContext {
    let agent = &site.config().agent;
    HostContext {
        roots,
        search_path: std::env::split_paths(path_variable).collect(),
        scry_binary,
        otlp_http_port: agent.otlp_http_port,
        hook_port: agent.hook_port,
    }
}

#[derive(Debug, thiserror::Error)]
#[error("cannot {what} port {port}")]
struct ListenError {
    what: &'static str,
    port: u16,
}

fn cannot_listen(what: &'static str, port: u16) -> Failure {
    Failure::of(
        ListenError { what, port },
        Next::run(
            "set another port, above 1023, in scry's config.toml, then run ",
            "scry up",
            " again",
        ),
    )
}

/// A listener on `port` of 127.0.0.1.
async fn listen(port: u16) -> anyhow::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| cannot_listen("listen on", port))
}

/// Runs `agent` and `server` until both end; either one ending fires `cancel`, which the other
/// stops on.
// The futures come pinned, so they live once in the caller's state rather than also in this one.
async fn run_together(
    cancel: &CancellationToken,
    agent: Pin<&mut impl Future<Output = anyhow::Result<()>>>,
    server: Pin<&mut impl Future<Output = anyhow::Result<()>>>,
) -> anyhow::Result<()> {
    let agent = async {
        let ran = agent.await;
        cancel.cancel();
        ran.context("the agent stopped")
    };
    let server = async {
        let ran = server.await;
        cancel.cancel();
        ran.context("the server stopped")
    };
    let (agent, server) = tokio::join!(agent, server);
    agent.and(server)
}

pub(crate) fn postgres_config(site: &Site, secrets: &Secrets) -> PostgresConfig {
    PostgresConfig {
        host: "127.0.0.1".to_owned(),
        port: site.config().stores.postgres_port,
        user: "scry".to_owned(),
        password: secrets.postgres().clone(),
        feature_password: secrets.postgres_feature().clone(),
    }
}

fn clickhouse_config(site: &Site, secrets: &Secrets) -> ClickHouseConfig {
    ClickHouseConfig {
        url: format!(
            "http://127.0.0.1:{}",
            site.config().stores.clickhouse_http_port
        ),
        user: "scry".to_owned(),
        password: secrets.clickhouse().clone(),
        reader_password: secrets.clickhouse_reader().clone(),
        feature_password: secrets.clickhouse_feature().clone(),
        // The compose file's Postgres on the `scry` network, which the price dictionaries read.
        postgres_host: "postgres".to_owned(),
        postgres_port: 5432,
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the collector's health check doesn't answer on port {port}")]
struct CollectorSilentError {
    port: u16,
}

/// Starts the collector and waits for its `health_check`.
async fn start_collector(site: &Site, secrets: &Secrets) -> anyhow::Result<()> {
    restart_collector(&site.collector(), secrets).await?;
    let port = site.config().collector.health_port;
    (|| async {
        if answers_http_ok(port, "/").await {
            Ok(())
        } else {
            bail!(Failure::of(
                CollectorSilentError { port },
                Next::run(
                    "",
                    "scry logs collector",
                    " shows why; Docker Desktop also needs host networking turned on in its settings",
                )
            ))
        }
    })
    .retry(docker::backoff(10))
    .await
}

/// Restarts a stopped container in start order, collector last, which Docker's restart
/// policies ignore, and none while `scry down` is stopping them. A container removed without
/// a down is started again, and a running container whose health check failed is restarted,
/// which Docker never does. Returns on SIGINT or SIGTERM, or once `scry down` removes them.
async fn supervise(site: &Site, secrets: &Secrets) -> anyhow::Result<()> {
    let mut terminate = signal(SignalKind::terminate()).context("cannot listen for SIGTERM")?;
    let collector = site.collector();
    // The install's collector project is the stores' project, so one read covers all three.
    let parts: &[Part] = if site.worktree().is_none() {
        &Part::ALL
    } else {
        &[Part::Collector]
    };
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            _ = terminate.recv() => return Ok(()),
            () = tokio::time::sleep(SUPERVISE_EVERY) => {}
        }
        let containers = collector.fetch_containers().await?;
        match next_step(down_state(site)?, parts, &containers) {
            NextStep::Removed(part) => {
                tracing::info!(%part, "scry down removed a container; stopping");
                return Ok(());
            }
            NextStep::RestartStores => {
                tracing::info!(
                    "a store stopped; restarting the stores, then the collector if it stopped"
                );
                let restarted = async {
                    start_stores(site, secrets).await?;
                    restart_collector(&collector, secrets).await
                }
                .await;
                if settle(site, restarted).await? == Flow::Stop {
                    return Ok(());
                }
            }
            NextStep::RestartCollector => {
                tracing::info!("the collector stopped; restarting it");
                let restarted = restart_collector(&collector, secrets).await;
                if settle(site, restarted).await? == Flow::Stop {
                    return Ok(());
                }
            }
            NextStep::RestartUnhealthy(part) => {
                tracing::warn!(%part, "a health check failed; restarting the container");
                let restarted = collector
                    .run(
                        &["--profile", "collector", "restart", part.service()],
                        secrets,
                    )
                    .await;
                if settle(site, restarted).await? == Flow::Stop {
                    return Ok(());
                }
            }
            NextStep::Wait => {}
        }
    }
}

/// Whether `up` goes on after a step that starts containers, with what the step produced.
#[derive(Debug, PartialEq, Eq)]
enum Flow<T> {
    Continue(T),
    /// `scry down` ran during the step; what the step started is stopped again.
    Stop,
}

/// Settles a step that starts containers, once any `scry down` running meanwhile has removed the
/// containers or ended. A down that finished may have removed containers the step then started
/// again, or failed the step: either way down wins, so the site's containers are stopped again
/// and `up` ends with exit 0, which systemd leaves down.
async fn settle<T>(site: &Site, step: anyhow::Result<T>) -> anyhow::Result<Flow<T>> {
    let flow = after_step(down_finished(site).await?, step)?;
    if matches!(flow, Flow::Stop) {
        tracing::info!("scry down ran meanwhile; stopping what was started");
        site.collector()
            .run_without_secrets(
                &["--profile", "collector", "down"],
                Stdio::inherit(),
                ComposeLimit::Step,
            )
            .await?;
    }
    Ok(flow)
}

fn after_step<T>(has_down_finished: bool, step: anyhow::Result<T>) -> anyhow::Result<Flow<T>> {
    if has_down_finished {
        Ok(Flow::Stop)
    } else {
        step.map(Flow::Continue)
    }
}

async fn restart_collector(collector: &Compose, secrets: &Secrets) -> anyhow::Result<()> {
    collector
        .run(
            &["--profile", "collector", "up", "--detach", "collector"],
            secrets,
        )
        .await
}

/// What supervision does after one look at the containers.
#[derive(Debug, PartialEq, Eq)]
enum NextStep {
    Wait,
    RestartCollector,
    RestartStores,
    /// A part's health check failed. A part whose check never passes after the restart is marked
    /// unhealthy again no sooner than its check's start period plus its retries times its
    /// interval, about 6 minutes for the stores (5 minutes, then 4 retries 15 s apart), which
    /// spaces the restarts of a part that stays unhealthy. Once its check passes, Docker counts
    /// every later failure, so it is marked unhealthy after its retries times its interval.
    RestartUnhealthy(Part),
    /// A part has no container, and `scry down` removed it.
    Removed(Part),
}

fn down_mark(site: &Site) -> PathBuf {
    site.run_dir().join(DOWN_MARK)
}

/// Where a `scry down` of this site stands, as a supervising `up` sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DownState {
    /// None is running, and none finished since `up` started; one that failed or was killed
    /// before it removed the containers is this.
    Idle,
    /// Its lock is held and no mark exists: a down that hasn't removed the containers yet, or a
    /// starting `up` after it cleared the mark.
    Running,
    /// One removed the containers, whether or not it still holds the lock.
    Finished,
}

/// Whether a `scry down` finished, waiting while one runs and hasn't removed the containers yet.
async fn down_finished(site: &Site) -> anyhow::Result<bool> {
    loop {
        match down_state(site)? {
            DownState::Running => tokio::time::sleep(Duration::from_millis(200)).await,
            state => return Ok(state == DownState::Finished),
        }
    }
}

/// Where this site's `scry down` stands; fails when its lock file can't be opened or read. A down
/// that removed the containers is finished while it still holds its lock to drop databases, which
/// waits for `up` to end.
fn down_state(site: &Site) -> anyhow::Result<DownState> {
    // The lock before the mark: a down that writes the mark and exits between the two reads
    // still shows as finished.
    let lock = open_down_lock(site)?;
    let is_held = match lock.try_lock_shared() {
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(e)) => {
            return Err(e).at("cannot read the lock on", &site.run_dir().join(DOWN_LOCK));
        }
        Ok(()) => false,
    };
    Ok(if down_mark(site).exists() {
        DownState::Finished
    } else if is_held {
        DownState::Running
    } else {
        DownState::Idle
    })
}

#[derive(Debug, thiserror::Error)]
#[error("`scry up` still runs after {} s", UPS_END_WITHIN.as_secs())]
struct StillRunsError;

/// The lock a running `scry down` holds, and `up` while it clears down's mark.
#[must_use = "a down that drops its lock shows as ended to a supervising `up`"]
pub(crate) struct DownLock {
    lock: File,
    mark: PathBuf,
    restoring: PathBuf,
    up_lock: PathBuf,
}

impl DownLock {
    /// Waits for any other holder of this site's lock to end, then takes it, creating the run
    /// folder on a site's first start.
    pub(crate) async fn take(site: &Site) -> anyhow::Result<Self> {
        files::create_private_dir(&site.run_dir())?;
        let lock = open_down_lock(site)?;
        files::lock_exclusive(&lock, "waiting for a running scry down to end")
            .await
            .at("cannot lock", &site.run_dir().join(DOWN_LOCK))?;
        Ok(Self {
            lock,
            mark: down_mark(site),
            restoring: site.run_dir().join(RESTORE_MARK),
            up_lock: site.run_dir().join(UP_LOCK),
        })
    }

    /// Takes the shared lock a starting `scry up` holds until it ends, under down's lock, since a
    /// down that drops databases waits for every `up` to end while it holds its own. It never
    /// waits: every exclusive holder of `up.lock` holds down's lock too.
    fn take_up_lock(&self) -> anyhow::Result<UpLock> {
        let lock = files::open_lock(&self.up_lock)?;
        lock.lock_shared().at("cannot lock", &self.up_lock)?;
        Ok(UpLock { _file: lock })
    }

    /// Waits, for at most [`UPS_END_WITHIN`], for every `scry up` of this site to end; none
    /// starts meanwhile, since a starting one takes down's lock first.
    async fn wait_for_ups_to_end(&self) -> anyhow::Result<()> {
        let lock = files::open_lock(&self.up_lock)?;
        let waiting = files::lock_exclusive(&lock, "waiting for scry up to stop");
        let Ok(locked) = tokio::time::timeout(UPS_END_WITHIN, waiting).await else {
            bail!(Failure::of(
                StillRunsError,
                Next::run(
                    "stop it, then run the command again; ",
                    "scry logs scry",
                    " shows what it is doing",
                ),
            ));
        };
        locked.at("cannot lock", &self.up_lock)
    }

    /// Whether any `scry up` of this site holds its lock now.
    fn is_up_running(&self) -> anyhow::Result<bool> {
        match files::open_lock(&self.up_lock)?.try_lock() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(e).at("cannot read the lock on", &self.up_lock),
        }
    }

    /// Takes the lock for work that replaces the stores' data, once a `scry down` has finished
    /// since the last `scry up`, on an install that never started (no `secrets.env`), or after a
    /// restore that didn't finish. Refuses while any `scry up` runs, a supervising one that
    /// hasn't yet seen a down end included; none starts until the lock is dropped.
    pub(crate) async fn take_stopped(site: &Site) -> anyhow::Result<Self> {
        let lock = Self::take(site).await?;
        // Any `up` that takes its lock after this check waits for down's, which this holds.
        anyhow::ensure!(
            !lock.is_up_running()?,
            Failure::new(
                "scry is still running",
                Next::run(
                    "stop it with ",
                    "scry down",
                    ", which keeps the data, then try again",
                ),
            )
        );
        anyhow::ensure!(
            lock.mark.exists()
                || (lock.restoring.try_exists()? && !is_checking_deletions(site)?)
                || !site.secrets_path().exists(),
            Failure::new(
                "scry may be running",
                Next::run(
                    "stop it with ",
                    "scry down",
                    ", which keeps the data, then try again",
                ),
            )
        );
        Ok(lock)
    }

    /// Marks the run folder before a restore replaces any data. A start must wait for both stores.
    pub(crate) fn mark_restoring(&self) -> anyhow::Result<()> {
        File::create(&self.restoring)
            .and_then(|file| file.sync_all())
            .at("cannot write", &self.restoring)?;
        files::sync_dir(
            self.restoring
                .parent()
                .expect("the mark is in the run folder"),
        )
    }

    /// Keeps backups and older binaries out until the server answers on the restored stores.
    pub(crate) fn mark_restored(&self) -> anyhow::Result<()> {
        let mut file = File::create(&self.restoring)?;
        file.write_all(CHECKING_DELETIONS)?;
        file.sync_all()?;
        Ok(())
    }

    /// Removes the mark of a restore once undo put back the original data, or once a
    /// `scry down --delete-data` deleted the half-restored data.
    pub(crate) fn clear_restoring(&self) -> anyhow::Result<()> {
        files::remove_file_if_exists(&self.restoring)?;
        files::sync_dir(
            self.restoring
                .parent()
                .expect("the mark is in the run folder"),
        )
    }

    /// Fails while a restore that didn't finish has left its mark.
    pub(crate) fn refuse_unfinished_restore(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.restoring.try_exists()?,
            Failure::new(
                "a `scry restore` didn't finish, so the stores may hold part of a backup",
                Next::run(
                    "run ",
                    "scry restore",
                    " again, or delete the stores' data with `scry down --delete-data`",
                ),
            )
        );
        Ok(())
    }

    /// The lock's file as a child's stdin, so the lock lasts until the child exits too: a down
    /// killed while its `compose down` runs still shows as running until compose ends.
    fn share(&self) -> anyhow::Result<Stdio> {
        let file = self.lock.try_clone().at(
            "cannot share the lock on",
            &self.mark.with_file_name(DOWN_LOCK),
        )?;
        Ok(file.into())
    }

    /// Marks the run folder once the containers are removed, while the lock is still held, so a
    /// supervising `up` never sees this down as ended without its mark.
    fn mark_finished(&self) -> anyhow::Result<()> {
        fs::write(&self.mark, "").at("cannot write", &self.mark)
    }

    /// Clears the mark of a down that finished, for a starting `up`.
    fn clear_mark(&self) -> anyhow::Result<()> {
        files::remove_file_if_exists(&self.mark)
    }
}

/// The shared lock a running `scry up` holds on [`UP_LOCK`] until it ends, taken through
/// [`DownLock::take_up_lock`].
#[must_use = "an `up` that drops its lock shows as stopped to `scry restore`"]
struct UpLock {
    /// Held only for its lock, which closing the file releases.
    _file: File,
}

fn open_down_lock(site: &Site) -> anyhow::Result<File> {
    files::open_lock(&site.run_dir().join(DOWN_LOCK))
}

/// The next step `parts` need, given the project's `containers`, which all share one project
/// (the install's stores and collector), read before this call. `scry down` takes its lock
/// before it stops anything, so containers read while no down was running show no state of
/// down's. While a down runs or after one finished, the step is never a restart: a container
/// down stopped waits for down to remove it. With no down, a container that is gone, as when
/// something else recreates or removes it, is started again like a stopped one.
fn next_step(down: DownState, parts: &[Part], containers: &[(Part, ContainerState)]) -> NextStep {
    let state = |part| containers.iter().find(|(p, _)| *p == part).map(|&(_, s)| s);
    match down {
        DownState::Running => return NextStep::Wait,
        DownState::Finished => {
            return parts
                .iter()
                .find(|&&part| state(part).is_none())
                .map_or(NextStep::Wait, |&part| NextStep::Removed(part));
        }
        DownState::Idle => {}
    }
    let needs_start = |part| matches!(state(part), None | Some(ContainerState::Stopped));
    if parts
        .iter()
        .any(|&part| Part::STORES.contains(&part) && needs_start(part))
    {
        NextStep::RestartStores
    } else if needs_start(Part::Collector) {
        NextStep::RestartCollector
    } else {
        parts
            .iter()
            .find(|&&part| state(part) == Some(ContainerState::Unhealthy))
            .map_or(NextStep::Wait, |&part| NextStep::RestartUnhealthy(part))
    }
}

/// Stops and removes this site's containers under the down lock, then marks the run folder for a
/// supervising `scry up` and waits up to [`UPS_END_WITHIN`] for it to end. A down that fails or is
/// killed before it removes the containers leaves no mark, so supervision goes on; one that fails
/// after, dropping a worktree's databases, leaves it, so a supervising `up` stops.
/// Volumes stay unless `delete_data`, which also deletes the agent's state folder, in a worktree
/// drops its databases once every `scry up` ended, or keeps them and fails when one still runs
/// after [`UPS_END_WITHIN`], and clears the mark of a restore that didn't finish; a worktree
/// touches only its own collector, its queue, its agent's state and its databases, never the dev
/// stores' containers.
pub(crate) async fn down(site: &Site, delete_data: bool) -> anyhow::Result<()> {
    if delete_data {
        check_formats(site, SpoolAction::Delete).await?;
    }
    files::write(site)?;
    let lock = DownLock::take(site).await?;
    let mut args = vec!["--profile", "collector", "down"];
    if delete_data {
        args.push("--volumes");
        // Missing cursors only replay files from the start, which the event ids absorb, while
        // cursors past an emptied store lose lines. So the cursors go before any data does; a
        // running agent never recreates its deleted state folder or spool, so a teardown that
        // fails partway leaves no cursors or spooled records behind.
        delete_agent_state(site)?;
    }
    site.collector()
        .run_without_secrets(&args, lock.share()?, ComposeLimit::Step)
        .await?;
    lock.mark_finished()?;
    if delete_data {
        drop_databases(&lock, site).await?;
        lock.clear_restoring()?;
        restore::forget_replaced(site)?;
        deletion_list::forget(site)?;
    }
    // A supervising `up` takes a moment to see the mark, and a backup or a restore run after this
    // refuses until it ends.
    lock.wait_for_ups_to_end().await
}

/// Deletes the agent's host id, cursors and spool, so the next `scry up` reads every file from
/// the start and sends no record captured before.
fn delete_agent_state(site: &Site) -> anyhow::Result<()> {
    for dir in [site.agent_state_dir(), site.spool_dir()] {
        files::remove_dir_if_exists(&dir)?;
    }
    Ok(())
}

/// Names what `scry down --delete-data` deletes on `prompt`, and fails unless the answer read
/// from `input` is `yes`.
pub(crate) fn confirm_delete_data(
    site: &Site,
    input: impl BufRead,
    prompt: impl Write,
) -> anyhow::Result<()> {
    let question = format_args!(
        "`scry down --delete-data` deletes {}.\nType `yes` to delete them: ",
        DeletedData(site)
    );
    if !is_confirmed(question, input, prompt)? {
        bail!(Failure::new(
            "nothing deleted: the answer wasn't `yes`",
            Next::run(
                "to delete the data, run ",
                "scry down --delete-data",
                " again and type `yes`",
            ),
        ));
    }
    Ok(())
}

/// What `scry down --delete-data` deletes on a site, as its question and refusal name it.
pub(crate) struct DeletedData<'a>(pub(crate) &'a Site);

impl fmt::Display for DeletedData<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(site) = self;
        let queue = site.collector().volume(Volume::CollectorQueue);
        let (agent, spool) = (site.agent_state_dir(), site.spool_dir());
        let (agent, spool) = (agent.display(), spool.display());
        let Some([database, test_database]) = site.worktree_databases() else {
            let [clickhouse, postgres] = Volume::STORES.map(|volume| site.stores().volume(volume));
            return write!(
                f,
                "the store volumes {clickhouse}, with the snapshots taken before migrating, and \
                 {postgres}, the collector queue volume {queue}, the agent's state folder {agent}, and its spool {spool}"
            );
        };
        write!(
            f,
            "the collector queue volume {queue}, the databases {database} and {test_database} \
             in ClickHouse and Postgres, the agent's state folder {agent}, and its spool {spool}"
        )
    }
}

/// Drops a worktree's databases, after its collector stopped writing to them and every `scry up`
/// ended: a supervising one stops once it sees down's mark, and until then its server may create
/// tables in them, which fails the drop. Keeps them and fails when an `up` still runs after
/// [`UPS_END_WITHIN`].
async fn drop_databases(lock: &DownLock, site: &Site) -> anyhow::Result<()> {
    let Some(databases) = site.worktree_databases() else {
        return Ok(());
    };
    lock.wait_for_ups_to_end().await.context(
        "the databases are kept: run `scry down --delete-data` again once `scry up` stops",
    )?;
    let secrets = Secrets::read(&site.secrets_path())?;
    let clickhouse = clickhouse_config(site, &secrets);
    let postgres = postgres_config(site, &secrets);
    for database in &databases {
        ClickHouse::drop_database(&clickhouse, database).await?;
        Postgres::drop_database(&postgres, database).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fmt::Write as _;
    use std::{env, fs};

    use scry_pipeline::{FieldFate, KindDeclaration};
    use scry_schema::{
        CLAUDE_CODE_RETRY_LINKER, CODEX_SPAN_LINKER, CODEX_TIER_LINKER, HarnessKind, UnitKind,
    };
    use tempfile::tempdir;

    use super::*;
    use crate::config::Config;

    // The scorecard counts a stored field as undeclared unless its kind's line here covers it
    // (deploy/data-health/undeclared-fields.awk).
    #[test]
    fn the_scorecards_declared_fields_are_the_inventories() {
        const PATH: &str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../deploy/data-health/declared-fields.tsv"
        );
        let mut paths_by_kind = BTreeMap::new();
        let normalizers = harnesses(&AgentConfig::default())
            .iter()
            .flat_map(|harness| harness.normalizers())
            .chain(
                connectors()
                    .iter()
                    .flat_map(|connector| connector.normalizers()),
            )
            .collect::<Vec<_>>();
        for input in normalizers
            .iter()
            .flat_map(|normalizer| normalizer.inputs())
        {
            let inventory = &input.inventory;
            for (kind, declaration) in inventory.kinds() {
                let paths: &mut BTreeSet<String> = paths_by_kind
                    .entry((inventory.stream(), inventory.table(), kind))
                    .or_default();
                let KindDeclaration::Read { fields, .. } = declaration else {
                    paths.insert("*".to_owned());
                    continue;
                };
                paths.extend(fields.iter().map(|field| {
                    let elements = format!("{}[]", field.path);
                    let is_alone = field.fate == FieldFate::Keyed
                        || fields.iter().any(|other| other.path.starts_with(&elements));
                    format!("{}{}", field.path, if is_alone { "=" } else { "" })
                }));
            }
        }
        let mut declared = String::from(
            "# The fields the harnesses' and connectors' inventories declare. Written by\n\
             # `just declared-fields`; never edit it. Stream, raw table, record kind, then its paths. A\n\
             # path covers the fields under it too, unless it ends in `=`; `*` covers a whole kind.\n",
        );
        for ((stream, table, kind), paths) in paths_by_kind {
            let paths = paths.into_iter().collect::<Vec<_>>().join("\t");
            writeln!(declared, "{stream}\t{table}\t{kind}\t{paths}").expect("writes to a string");
        }
        if env::var_os("SCRY_WRITE_DECLARED_FIELDS").is_some() {
            fs::write(PATH, declared).expect("writes the declared fields");
            return;
        }
        assert!(
            fs::read_to_string(PATH).expect("reads the declared fields") == declared,
            "deploy/data-health/declared-fields.tsv is stale: run `just declared-fields`"
        );
    }

    #[test]
    #[expect(
        clippy::manual_assert_eq,
        reason = "keep the host out of failure output"
    )]
    fn the_host_name_matches_the_machines_valid_node_name() {
        let system = rustix::system::uname();
        let expected = system
            .nodename()
            .to_str()
            .ok()
            .and_then(|name| name.parse().ok());
        assert!(host_name() == expected);
    }

    #[test]
    fn only_a_worktree_runs_the_synthetic_harness() {
        for (worktree, is_run) in [(None, false), (Some("feat-cli"), true)] {
            let site = Site::new(
                worktree.map(|slug| slug.parse().expect("valid slug")),
                Config::default(),
                PathBuf::from("/nonexistent"),
            );
            let kinds: Vec<_> = harnesses_on(&site)
                .iter()
                .map(|harness| harness.def().kind.to_string())
                .collect();
            assert_eq!(
                kinds.contains(&"synthetic".to_owned()),
                is_run,
                "{worktree:?}: {kinds:?}"
            );
        }
    }

    // Codex runs a source only to check its quota, so its sources show whether the setting arrives.
    #[test]
    fn scry_checks_quota_only_where_the_config_turns_it_on() {
        for (text, is_checked) in [("", false), ("[agent]\ncheck_quota = true\n", true)] {
            let site = Site::new(
                None,
                toml::from_str(text).expect("parses"),
                PathBuf::from("/nonexistent"),
            );
            let roots = Roots::new(PathBuf::from("/users/someone"), |_| None, None);
            let codex = harnesses_on(&site)
                .into_iter()
                .find(|harness| harness.def().kind == HarnessKind::Codex)
                .expect("a built-in harness");
            assert_eq!(!codex.sources(&roots).is_empty(), is_checked, "{text:?}");
        }
    }

    // scry-query's call lines rule reads `codex.tier`'s and `claude-code.retry`'s links by the
    // session and `codex.span`'s by the turn, so each linker keeps the unit the rule reads it by.
    #[test]
    fn the_linkers_the_call_lines_read_keep_the_units_the_rule_reads_them_by() {
        let units: Vec<(String, UnitKind)> = harnesses(&AgentConfig::default())
            .iter()
            .flat_map(|harness| harness.linkers())
            .map(|linker| (linker.id().to_string(), linker.unit()))
            .collect();
        for (id, unit) in [
            (CODEX_TIER_LINKER, UnitKind::Session),
            (CLAUDE_CODE_RETRY_LINKER, UnitKind::Session),
            (CODEX_SPAN_LINKER, UnitKind::Turn),
        ] {
            assert!(units.contains(&(id.to_owned(), unit)), "{id}: {units:?}");
        }
    }

    #[test]
    fn one_project_failing_to_list_keeps_the_other_projects_ids() {
        let id = |digit: char| -> ContainerId {
            digit.to_string().repeat(64).parse().expect("64 hex digits")
        };
        let stores = || Ok(vec![(Part::ClickHouse, id('1')), (Part::Postgres, id('2'))]);
        let collector = || Ok(vec![(Part::Collector, id('3'))]);
        let failed = || Err(anyhow::anyhow!("docker ps failed"));

        assert_eq!(
            container_ids([stores(), failed()]),
            ContainerIds {
                collector: None,
                clickhouse: Some(id('1')),
                postgres: Some(id('2')),
            }
        );
        assert_eq!(
            container_ids([failed(), collector()]),
            ContainerIds {
                collector: Some(id('3')),
                clickhouse: None,
                postgres: None,
            }
        );
    }

    #[test]
    fn an_unknown_docker_data_folder_is_logged_with_its_cause() {
        let log = tempfile::NamedTempFile::new().expect("temporary file");
        let writer = Arc::new(log.reopen().expect("reopens"));
        let _logs = tracing::subscriber::set_default(
            tracing_subscriber::fmt().with_writer(writer).finish(),
        );
        let unknown = Err(anyhow::anyhow!("docker info failed")).context("cannot run docker");
        assert!(queue_disk(unknown).is_none());
        let logged = fs::read_to_string(log.path()).expect("reads the log");
        assert!(
            logged.contains("cannot find Docker's data folder")
                && logged.contains("cannot run docker: docker info failed"),
            "{logged}"
        );
        assert!(queue_disk(Ok(PathBuf::from("/"))).is_some());
    }

    #[test]
    fn deleting_the_agents_state_deletes_its_spool_and_tolerates_a_missing_folder() {
        let state = tempfile::tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), state.path().to_owned());
        for dir in [site.agent_state_dir(), site.spool_dir()] {
            fs::create_dir_all(&dir).expect("created");
            fs::write(dir.join("file"), b"x").expect("written");
        }

        delete_agent_state(&site).expect("deleted");

        assert!(!site.agent_state_dir().exists());
        assert!(!site.spool_dir().exists());
        delete_agent_state(&site).expect("nothing left to delete");

        // A folder that can't be deleted fails the delete instead of passing for gone.
        let agent = site.agent_state_dir();
        fs::create_dir_all(agent.join("held")).expect("created");
        let mut read_only = fs::metadata(&agent).expect("exists").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut read_only, 0o555);
        fs::set_permissions(&agent, read_only.clone()).expect("read-only");
        let deleted = delete_agent_state(&site);
        std::os::unix::fs::PermissionsExt::set_mode(&mut read_only, 0o755);
        fs::set_permissions(&agent, read_only).expect("writable");
        assert!(deleted.is_err());
    }

    #[test]
    fn only_yes_deletes_a_worktrees_data() {
        let worktree = "feat-cli".parse().expect("valid slug");
        let site = Site::new(
            Some(worktree),
            Config::default(),
            PathBuf::from("/state/scry"),
        );
        let mut prompt = Vec::new();
        confirm_delete_data(&site, &b"yes\n"[..], &mut prompt).expect("confirmed");
        assert_eq!(
            String::from_utf8(prompt).expect("UTF-8"),
            "`scry down --delete-data` deletes the collector queue volume \
             scry-wt-feat-cli_collector-queue, the databases scry_wt_feat_cli and \
             scry_wt_feat_cli_test in ClickHouse and Postgres, the agent's state folder \
             /state/scry/worktrees/feat-cli/agent, and its spool /state/scry/spool/21186.\nType \
             `yes` to delete them: "
        );
        for answer in ["no\n", "y\n", ""] {
            assert!(
                confirm_delete_data(&site, answer.as_bytes(), Vec::new()).is_err(),
                "{answer:?}"
            );
        }
    }

    #[test]
    fn a_worktrees_host_context_holds_what_its_plans_name() {
        let worktree = "feat-cli".parse().expect("valid slug");
        let site = Site::new(
            Some(worktree),
            Config::default(),
            PathBuf::from("/state/scry"),
        );
        let roots = Roots::new(PathBuf::new(), |_| None, None);
        let host = host_context(
            &site,
            roots,
            OsStr::new("/usr/bin:/bin"),
            PathBuf::from("/opt/scry/bin/scry"),
        );
        let agent = &site.config().agent;
        let install = AgentConfig::default();
        assert_eq!(
            (host.otlp_http_port, host.hook_port),
            (agent.otlp_http_port, agent.hook_port)
        );
        assert_ne!(
            (host.otlp_http_port, host.hook_port),
            (install.otlp_http_port, install.hook_port)
        );
        assert_eq!(host.scry_binary, PathBuf::from("/opt/scry/bin/scry"));
    }

    fn running(parts: &[Part]) -> Vec<(Part, ContainerState)> {
        parts
            .iter()
            .map(|&p| (p, ContainerState::Running))
            .collect()
    }

    #[test]
    fn restarts_follow_the_start_order() {
        assert_eq!(
            next_step(DownState::Idle, &Part::ALL, &running(&Part::ALL)),
            NextStep::Wait
        );

        let mut containers = running(&Part::ALL);
        containers[2].1 = ContainerState::Stopped;
        assert_eq!(
            next_step(DownState::Idle, &Part::ALL, &containers),
            NextStep::RestartCollector
        );

        // A store stopping restarts the stores; `up` then starts the collector only if it stopped.
        containers[0].1 = ContainerState::Stopped;
        assert_eq!(
            next_step(DownState::Idle, &Part::ALL, &containers),
            NextStep::RestartStores
        );

        // A store still starting is left to its health check.
        let mut containers = running(&Part::ALL);
        containers[1].1 = ContainerState::Starting;
        assert_eq!(
            next_step(DownState::Idle, &Part::ALL, &containers),
            NextStep::Wait
        );

        // A part its health check failed is restarted; Docker never restarts it on its own.
        containers[1].1 = ContainerState::Unhealthy;
        assert_eq!(
            next_step(DownState::Idle, &Part::ALL, &containers),
            NextStep::RestartUnhealthy(Part::Postgres)
        );
        containers[2].1 = ContainerState::Stopped;
        assert_eq!(
            next_step(DownState::Idle, &Part::ALL, &containers),
            NextStep::RestartCollector
        );
    }

    #[test]
    fn a_container_gone_without_scry_down_is_started_again() {
        // A store recreated by hand is gone for a moment; ending `up` with exit 0 then would
        // leave the install down, since systemd restarts it only on failure.
        assert_eq!(
            next_step(
                DownState::Idle,
                &Part::ALL,
                &running(&[Part::Postgres, Part::Collector])
            ),
            NextStep::RestartStores
        );
        assert_eq!(
            next_step(DownState::Idle, &Part::ALL, &[]),
            NextStep::RestartStores
        );
        assert_eq!(
            next_step(
                DownState::Idle,
                &Part::ALL,
                &running(&[Part::ClickHouse, Part::Postgres])
            ),
            NextStep::RestartCollector
        );
        // A worktree supervises only its collector.
        assert_eq!(
            next_step(
                DownState::Idle,
                &[Part::Collector],
                &running(&[Part::Collector])
            ),
            NextStep::Wait
        );
        assert_eq!(
            next_step(DownState::Idle, &[Part::Collector], &[]),
            NextStep::RestartCollector
        );
    }

    #[test]
    fn only_unhealthy_stores_are_waited_for() {
        assert!(check_stores_healthy(&running(&Part::STORES)).is_ok());
        assert!(check_stores_healthy(&running(&Part::ALL)).is_ok());
        let mut starting = running(&Part::STORES);
        starting[1].1 = ContainerState::Starting;
        for containers in [starting, running(&[Part::ClickHouse]), Vec::new()] {
            let error = check_stores_healthy(&containers).expect_err("not healthy");
            assert!(is_unhealthy_stores(&error.into()));
        }
        // A failed `docker ps` surfaces at once.
        assert!(!is_unhealthy_stores(&anyhow::anyhow!(
            "docker ps failed: permission denied"
        )));
    }

    #[test]
    fn scry_down_during_a_step_wins_over_its_result() {
        assert_eq!(
            after_step(false, Ok(7)).expect("goes on"),
            Flow::Continue(7)
        );
        assert!(after_step::<()>(false, Err(anyhow::anyhow!("compose failed"))).is_err());
        // Down removing containers mid-step fails the step or lets it restart them; either way
        // `up` stops with exit 0 instead of a failure systemd would restart.
        assert_eq!(after_step(true, Ok(())).expect("stops"), Flow::Stop);
        assert_eq!(
            after_step::<()>(true, Err(anyhow::anyhow!("compose failed"))).expect("stops"),
            Flow::Stop
        );
    }

    /// A listener on a free loopback port, kept under its port's name.
    fn kept() -> KeptListener {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
        let port = listener.local_addr().expect("bound").port();
        KeptListener {
            name: format!("otlp-{port}"),
            listener,
        }
    }

    #[test]
    fn a_kept_listener_is_taken_by_its_port_once_and_one_for_another_port_is_left_by_name() {
        let port = |listener: &std::net::TcpListener| listener.local_addr().expect("bound").port();
        let (grpc, http) = (kept(), kept());
        let (grpc_port, http_port) = (port(&grpc.listener), port(&http.listener));
        let mut kept = vec![grpc, http];

        let taken = take_kept(&mut kept, http_port).expect("kept");
        assert_eq!(port(&taken), http_port);
        assert!(take_kept(&mut kept, http_port).is_none(), "taken once");
        let unknown = port(&self::kept().listener);
        assert!(take_kept(&mut kept, unknown).is_none());
        // The other port's listener stays.
        let left: Vec<_> = kept
            .iter()
            .map(|kept| (kept.name.clone(), kept.port()))
            .collect();
        assert_eq!(left, [(format!("otlp-{grpc_port}"), Some(grpc_port))]);
    }

    #[test]
    fn only_a_configured_otlp_port_whose_listener_was_kept_skips_the_port_check() {
        let mut config = Config::default();
        let (grpc, http, other) = (kept(), kept(), kept());
        config.agent.otlp_grpc_port = grpc.port().expect("bound");
        config.agent.otlp_http_port = http.port().expect("bound");
        // A kept listener on a port the config gives another role now.
        config.agent.hook_port = other.port().expect("bound");
        let checked = |kept: &[KeptListener]| -> Vec<u16> {
            own_ports(&config, kept)
                .into_iter()
                .map(|owned| owned.port)
                .collect()
        };
        let all = [
            config.agent.otlp_grpc_port,
            config.agent.otlp_http_port,
            config.agent.hook_port,
            config.server.port,
            config.server.admin_port,
        ];

        assert_eq!(checked(&[]), all);
        assert_eq!(checked(&[http]), [all[0], all[2], all[3], all[4]]);

        // The listener kept on the hook's port is left over, and once it closes the hook port's
        // check passes.
        let mut kept = vec![grpc, other];
        let leftover = take_leftover(&mut kept, &config.agent);
        assert_eq!(checked(&kept), all[1..]);
        assert_eq!(
            leftover.iter().map(KeptListener::port).collect::<Vec<_>>(),
            [Some(config.agent.hook_port)]
        );
        drop(leftover);
        assert!(!is_taken(config.agent.hook_port));
    }

    #[test]
    fn a_kept_listener_is_left_over_unless_the_config_gives_its_port_otlp() {
        let mut config = AgentConfig::default();
        let (grpc, http, moved) = (kept(), kept(), kept());
        config.otlp_grpc_port = grpc.port().expect("bound");
        config.otlp_http_port = http.port().expect("bound");
        // The OTLP/HTTP port moved away from `moved`'s.
        let moved_port = moved.port();
        let mut kept = vec![grpc, moved, http];
        let ports = |kept: &[KeptListener]| -> Vec<Option<u16>> {
            kept.iter().map(KeptListener::port).collect()
        };

        let leftover = take_leftover(&mut kept, &config);
        assert_eq!(
            ports(&kept),
            [Some(config.otlp_grpc_port), Some(config.otlp_http_port)]
        );
        assert_eq!(ports(&leftover), [moved_port]);
        assert!(take_leftover(&mut kept, &config).is_empty(), "taken once");
    }

    #[tokio::test]
    async fn a_receiver_listens_on_loopback_only() {
        let listener = listen(0).await.expect("listens");
        let address = listener.local_addr().expect("bound");
        assert_eq!(address.ip(), std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn a_start_checks_the_ports_of_the_containers_it_starts_and_of_no_running_one() {
        let config = Config::default();
        let keys = |starts_stores, containers: &[(Part, ContainerState)]| -> Vec<&str> {
            ports_to_start(&config, starts_stores, containers)
                .into_iter()
                .map(|owned| owned.key)
                .collect()
        };
        let collector = ["collector.otlp_grpc_port", "collector.health_port"];
        let stores = [
            "stores.clickhouse_http_port",
            "stores.clickhouse_native_port",
            "stores.postgres_port",
        ];

        assert_eq!(keys(true, &[]), [&collector[..], &stores].concat());
        assert_eq!(keys(false, &[]), collector, "a worktree starts no store");
        assert_eq!(
            keys(
                true,
                &[
                    (Part::Postgres, ContainerState::Stopped),
                    (Part::ClickHouse, ContainerState::Starting),
                    (Part::Collector, ContainerState::Running),
                ]
            ),
            ["stores.postgres_port"]
        );
    }

    #[tokio::test]
    async fn a_held_port_is_named_with_its_role_and_the_key_that_moves_it() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").expect("binds a loopback port");
        let port = held.local_addr().expect("has an address").port();
        let site = Site::new(None, Config::default(), PathBuf::from("/nonexistent"));
        let postgres = OwnedPort {
            port,
            role: "Postgres's port",
            key: "stores.postgres_port",
        };

        let error = check_ports(&site, vec![postgres])
            .await
            .expect_err("the port is held")
            .to_string();
        assert!(
            error.starts_with(&format!("port {port}, Postgres's port, is held by "))
                && error.contains("set `stores.postgres_port` to a free port"),
            "{error}"
        );

        drop(held);
        check_ports(&site, vec![postgres])
            .await
            .expect("the port is free");
    }

    #[test]
    fn scry_down_stopping_containers_holds_supervision_until_one_is_gone() {
        let mut stopping = running(&Part::ALL);
        stopping[0].1 = ContainerState::Stopped;
        assert_eq!(
            next_step(DownState::Running, &Part::ALL, &stopping),
            NextStep::Wait
        );
        assert_eq!(
            next_step(DownState::Running, &Part::ALL, &stopping[1..]),
            NextStep::Wait
        );
        assert_eq!(
            next_step(DownState::Finished, &Part::ALL, &running(&Part::ALL)),
            NextStep::Wait
        );
        assert_eq!(
            next_step(DownState::Finished, &Part::ALL, &stopping[1..]),
            NextStep::Removed(stopping[0].0)
        );

        // A container down is stopping may fail its health check on the way; down removes it.
        let mut unhealthy = running(&Part::ALL);
        unhealthy[1].1 = ContainerState::Unhealthy;
        assert_eq!(
            next_step(DownState::Running, &Part::ALL, &unhealthy),
            NextStep::Wait
        );
        assert_eq!(
            next_step(DownState::Finished, &Part::ALL, &unhealthy),
            NextStep::Wait
        );
    }

    #[tokio::test]
    async fn the_agent_or_the_server_ending_stops_the_other() {
        async fn until_cancelled(cancel: CancellationToken) -> anyhow::Result<()> {
            cancel.cancelled().await;
            Ok(())
        }
        let deadline = Duration::from_secs(10);

        let cancel = CancellationToken::new();
        let agent = pin!(async { Ok(()) });
        let server = pin!(until_cancelled(cancel.clone()));
        tokio::time::timeout(deadline, run_together(&cancel, agent, server))
            .await
            .expect("the server stops once the agent ends")
            .expect("both ended cleanly");

        let cancel = CancellationToken::new();
        let agent = pin!(until_cancelled(cancel.clone()));
        let server = pin!(async { Err(anyhow::anyhow!("cannot listen")) });
        let error = tokio::time::timeout(deadline, run_together(&cancel, agent, server))
            .await
            .expect("the agent stops once the server ends")
            .expect_err("the server failed");
        assert_eq!(error.to_string(), "the server stopped");
    }

    #[tokio::test]
    async fn a_step_settles_once_a_running_down_ends() {
        let dir = tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        assert!(!down_finished(&site).await.expect("reads"));

        let running = DownLock::take(&site).await.expect("locks");
        let ended = tokio::time::timeout(Duration::from_millis(300), down_finished(&site)).await;
        assert!(ended.is_err(), "waits while a down runs");
        running.mark_finished().expect("marks");
        drop(running);
        assert!(down_finished(&site).await.expect("reads"));
    }

    #[tokio::test]
    async fn a_finished_down_wins_over_a_failure_of_up() {
        let dir = tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        let failed = || Err(anyhow::anyhow!("compose down failed"));
        assert!(yield_to_down(&site, failed()).await.is_err());

        // A step that started containers after down removed them, then failed to stop them.
        let finished = DownLock::take(&site).await.expect("locks");
        finished.mark_finished().expect("marks");
        drop(finished);
        yield_to_down(&site, failed()).await.expect("down wins");
        yield_to_down(&site, Ok(())).await.expect("ran");
    }

    #[tokio::test]
    async fn only_a_finished_down_holds_supervision_after_it_ends() {
        let dir = tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        let state = || down_state(&site).expect("reads");
        assert_eq!(state(), DownState::Idle);

        // A down that fails or is killed ends without a mark, and its lock goes with it
        // (tests/down.rs runs both).
        let running = DownLock::take(&site).await.expect("locks");
        assert_eq!(state(), DownState::Running);
        drop(running);
        assert_eq!(state(), DownState::Idle);

        // Down finishes once it marks, while it still holds its lock to wait for `up` to end
        // before it drops databases; the mark outlasts it, until `up` starts.
        let running = DownLock::take(&site).await.expect("locks");
        running.mark_finished().expect("marks");
        assert_eq!(state(), DownState::Finished);
        drop(running);
        assert_eq!(state(), DownState::Finished);
        let starting = DownLock::take(&site).await.expect("locks");
        starting.clear_mark().expect("clears");
        starting.clear_mark().expect("already clear");
        fs::create_dir(down_mark(&site)).expect("makes a folder where the mark goes");
        assert!(
            starting.clear_mark().is_err(),
            "a mark it can't remove fails `up`"
        );
        drop(starting);
        fs::remove_dir(down_mark(&site)).expect("removes the folder");
        assert_eq!(state(), DownState::Idle);
    }

    #[tokio::test]
    async fn up_clears_the_mark_only_once_a_running_down_ends() {
        let dir = tempdir().expect("tempdir");
        // A site's first start: its run folder doesn't exist yet.
        let site = Site::new(None, Config::default(), dir.path().join("state"));
        // `--delete-data` marks the run folder, then drops the databases under the lock.
        let dropping = DownLock::take(&site).await.expect("locks");
        dropping.mark_finished().expect("marks");
        let mut starting = std::pin::pin!(DownLock::take(&site));
        let waited = tokio::time::timeout(Duration::from_millis(300), &mut starting).await;
        assert!(waited.is_err(), "waits while a down runs");
        drop(dropping);
        starting.await.expect("locks").clear_mark().expect("clears");
        assert_eq!(down_state(&site).expect("reads"), DownState::Idle);
    }

    #[tokio::test]
    async fn a_worktrees_database_drop_waits_for_every_up_to_end() {
        let dir = tempdir().expect("tempdir");
        // No dev/secrets.env, so a drop past the wait fails reading it.
        let site = Site::new(
            Some("feat-cli".parse().expect("valid slug")),
            Config::default(),
            dir.path().to_owned(),
        );
        let running = take_up_lock_clearing_downs_mark(&site)
            .await
            .expect("starts");
        let down = DownLock::take(&site).await.expect("locks");
        let mut dropping = std::pin::pin!(drop_databases(&down, &site));
        let waited = tokio::time::timeout(Duration::from_millis(300), &mut dropping).await;
        assert!(waited.is_err(), "waits while an up runs");
        drop(running);
        let error = dropping.await.expect_err("no secrets.env");
        assert!(format!("{error:#}").contains("secrets.env"), "{error:#}");
        assert!(!down.is_up_running().expect("reads"), "releases the lock");
    }

    #[tokio::test]
    async fn a_starting_up_keeps_downs_mark_until_the_up_it_stopped_ends() {
        let dir = tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        let stopping = take_up_lock_clearing_downs_mark(&site)
            .await
            .expect("starts");
        DownLock::take(&site)
            .await
            .expect("locks")
            .mark_finished()
            .expect("marks");
        let mut starting = std::pin::pin!(take_up_lock_clearing_downs_mark(&site));
        let waited = tokio::time::timeout(Duration::from_millis(300), &mut starting).await;
        assert!(waited.is_err(), "waits while the stopped up runs");
        assert_eq!(down_state(&site).expect("reads"), DownState::Finished);
        drop(stopping);
        let _running = starting.await.expect("starts once it ended");
        assert!(!down_mark(&site).exists(), "clears the mark");
    }

    #[tokio::test(start_paused = true)]
    async fn a_starting_up_gives_up_at_the_deadline_and_keeps_downs_mark() {
        let dir = tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        let _stuck = take_up_lock_clearing_downs_mark(&site)
            .await
            .expect("starts");
        DownLock::take(&site)
            .await
            .expect("locks")
            .mark_finished()
            .expect("marks");
        let error =
            tokio::time::timeout(UPS_END_WITHIN * 2, take_up_lock_clearing_downs_mark(&site))
                .await
                .expect("gives up at the deadline")
                .map(drop)
                .expect_err("the stopped up still runs");
        assert!(format!("{error:#}").contains("hasn't ended"), "{error:#}");
        assert!(down_mark(&site).exists(), "keeps the mark");
    }

    #[tokio::test(start_paused = true)]
    async fn a_worktrees_database_drop_keeps_the_databases_while_an_up_outlives_the_deadline() {
        let dir = tempdir().expect("tempdir");
        let site = Site::new(
            Some("feat-cli".parse().expect("valid slug")),
            Config::default(),
            dir.path().to_owned(),
        );
        let _running = take_up_lock_clearing_downs_mark(&site)
            .await
            .expect("starts");
        let down = DownLock::take(&site).await.expect("locks");
        let error = tokio::time::timeout(UPS_END_WITHIN * 2, drop_databases(&down, &site))
            .await
            .expect("gives up at the deadline")
            .expect_err("an up still runs");
        assert!(
            format!("{error:#}").contains("databases are kept"),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn a_restore_waits_for_scry_to_be_down_and_no_up_to_run() {
        let dir = tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        let take = async || DownLock::take_stopped(&site).await.map(drop);

        // A machine where scry never started.
        take().await.expect("no secrets.env: never started");

        // Started, and no down since.
        fs::write(site.secrets_path(), "").expect("writes");
        take().await.expect_err("scry may be running");

        // Down finished; then a supervising `up` that hasn't seen it end yet.
        let down = DownLock::take(&site).await.expect("locks");
        down.mark_finished().expect("marks");
        drop(down);
        take().await.expect("down finished");
        let starting = DownLock::take(&site).await.expect("locks");
        let running = starting.take_up_lock().expect("locks");
        drop(starting);
        let error = take().await.expect_err("an up still runs");
        assert!(error.to_string().contains("still running"), "{error:#}");
        drop(running);
        take().await.expect("the up ended");

        // A restore on a never-started install that stopped partway (secrets.env written, no
        // down's mark) may run again.
        let restoring = DownLock::take_stopped(&site).await.expect("locks");
        restoring.mark_restoring().expect("marks");
        restoring.clear_mark().expect("leaves no down's mark");
        drop(restoring);
        take().await.expect("a restore that didn't finish");
    }

    #[tokio::test]
    async fn only_a_start_that_checks_the_restored_list_can_open_the_stores() {
        let dir = tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        let mark = site.run_dir().join(RESTORE_MARK);
        let lock = DownLock::take(&site).await.expect("locks");
        lock.mark_restoring().expect("starts restore");
        lock.mark_restored().expect("stores restored");
        drop(lock);
        assert!(take_up_lock_clearing_downs_mark(&site).await.is_err());
        let name = "20261109030836".parse().expect("a backup name");
        deletion_list::ask_after(&site, deletion_list::Restored::new(name, None, None))
            .expect("asks");
        drop(
            take_up_lock_clearing_downs_mark(&site)
                .await
                .expect("can check"),
        );
        assert!(mark.exists(), "older versions must refuse a start");
        let lock = DownLock::take(&site).await.expect("locks");
        assert!(lock.refuse_unfinished_restore().is_err(), "no backup");
        lock.mark_restoring().expect("starts another restore");
        drop(lock);
        assert!(take_up_lock_clearing_downs_mark(&site).await.is_err());
    }

    #[tokio::test]
    async fn a_restores_mark_refuses_a_start_until_cleared() {
        let dir = tempdir().expect("tempdir");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        let starting = DownLock::take(&site).await.expect("locks");
        starting
            .refuse_unfinished_restore()
            .expect("no restore ran");
        starting.mark_restoring().expect("marks");
        let error = starting
            .refuse_unfinished_restore()
            .expect_err("a restore didn't finish");
        assert!(error.to_string().contains("scry restore"), "{error:#}");
        starting.clear_restoring().expect("clears");
        starting.clear_restoring().expect("already clear");
        starting.refuse_unfinished_restore().expect("finished");
    }

    #[test]
    fn stores_of_two_installs_name_the_way_out_the_site_has() {
        let dir = tempdir().expect("tempdir");
        let install = Site::new(None, Config::default(), dir.path().to_owned());
        assert!(
            mismatch_way_out(&install)
                .to_string()
                .contains("scry restore"),
            "{}",
            mismatch_way_out(&install)
        );
        let worktree = Site::new(
            Some("feat-cli".parse().expect("valid slug")),
            Config::default(),
            dir.path().to_owned(),
        );
        let way_out = mismatch_way_out(&worktree).to_string();
        assert!(
            way_out.contains("scry down --delete-data") && !way_out.contains("restore"),
            "{way_out}"
        );
    }

    // pipeline-health may not depend on the harnesses, so the pairs its redaction metrics read
    // are tied to the harness inventories here, where both link.
    #[test]
    fn each_redaction_metric_reads_exactly_the_kinds_the_harness_inventories_flag_with_it() {
        use std::collections::BTreeSet;

        use scry_feature_pipeline_health::flagged_kinds;
        use scry_pipeline::SetupFlag;

        let flagged: BTreeSet<(SetupFlag, String, String)> = harnesses(&AgentConfig::default())
            .iter()
            .flat_map(|harness| harness.normalizers())
            .flat_map(|normalizer| normalizer.inputs().to_vec())
            .flat_map(|input| {
                let stream = input.inventory.stream().to_string();
                input
                    .inventory
                    .flags()
                    .map(|(kind, check)| (check.flag, stream.clone(), kind.to_string()))
                    .collect::<Vec<_>>()
            })
            .collect();
        let read: BTreeSet<(SetupFlag, String, String)> =
            [SetupFlag::RedactedToolDetails, SetupFlag::RedactedPrompts]
                .into_iter()
                .flat_map(|flag| {
                    flagged_kinds(flag)
                        .iter()
                        .map(move |(stream, kind)| (flag, (*stream).into(), (*kind).into()))
                })
                .collect();
        assert_eq!(read, flagged);
    }
}
