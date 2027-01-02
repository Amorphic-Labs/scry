//! `scry status`: the binary's build, each part's health, the free disk space, the backups'
//! size and the firing critical alerts. It sends the sign-in key and shows an alert by its
//! monitor's name alone, so no secret can reach its output.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use scry_agent::{AgentConfig, DISK_FREE_BYTES_MIN, HookBacklog, free_bytes_on, is_low_on_space};
use scry_pipeline::SessionExpiry;
use scry_pipeline::envelope::Build;
use scry_server::{
    Alert, AlertList, AlertState, HEALTH_PROBE_TIMEOUT, ServerConfig, Severity, SignInKey,
};
use scry_store::server::monitors::COLLECTOR_QUEUE_MONITOR_ID;
use serde::Deserialize;
use tokio::net::TcpStream;

use crate::backup::{BackupsSize, InGib};
use crate::docker::{self, ContainerState, Part};
use crate::files::CLICKHOUSE_DISK_RESERVE_BYTES;
use crate::loopback;
use crate::port_holder::PortHolder;
use crate::secrets::Secrets;
use crate::service;
use crate::site::Site;
use crate::terminal::Printable;

/// A part's health, as `scry status` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Health {
    Healthy,
    Starting,
    /// Running, but its health endpoint doesn't answer, or answers that it isn't ready.
    Unhealthy,
    Stopped,
    NotRunning,
    /// Not running, with something else on one of its ports, so it can't start.
    PortHeld {
        port: u16,
        holder: PortHolder,
    },
    /// A container part's health when `docker ps` fails.
    DockerUnreachable,
}

impl fmt::Display for Health {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Healthy => "healthy",
            Self::Starting => "starting",
            Self::Unhealthy => "unhealthy",
            Self::Stopped => "stopped",
            Self::NotRunning => "not running",
            Self::PortHeld { port, holder } => {
                return write!(f, "not running; port {port} is held by {holder}");
            }
            Self::DockerUnreachable => "down (Docker isn't reachable)",
        })
    }
}

/// Free space on the disk that holds Docker's data folder, where the volumes live.
#[derive(Debug, PartialEq, Eq)]
struct DiskFree {
    /// Docker's data folder.
    path: PathBuf,
    free_bytes: u64,
    /// The free space below which the import of past sessions and a secret's purge wait:
    /// ClickHouse's reserve and `replay_disk_headroom_mib`.
    replay_bytes_min: u64,
}

/// Where `scry status` sends a user whose collector queue is filling.
const COLLECTOR_QUEUE_POINTER: &str = "a request ClickHouse rejects for good may hold it: see https://github.com/Amorphic-Labs/scry/blob/main/deploy/collector-queue/README.md";

/// One firing critical alert, by its monitor's name.
#[derive(Debug, PartialEq, Eq)]
struct CriticalAlert {
    name: Box<str>,
    fired_at: DateTime<Utc>,
}

/// What `scry status` shows of the server's alerts. No notifier sends them yet, so status is
/// where a firing alert shows outside the web app.
#[derive(Debug, PartialEq, Eq)]
struct Alerts {
    /// The firing critical alerts, as the server orders them.
    critical: Vec<CriticalAlert>,
    /// Whether the "Collector queue filling" monitor fires, at either severity.
    is_collector_queue_filling: bool,
}

impl From<AlertList> for Alerts {
    fn from(list: AlertList) -> Self {
        let mut alerts = Self {
            critical: Vec::new(),
            is_collector_queue_filling: false,
        };
        for Alert {
            monitor_id,
            name,
            state,
            ..
        } in list.alerts
        {
            let (alert, fired_at) = match state {
                AlertState::Firing {
                    alert, fired_at, ..
                } => (alert, fired_at),
                AlertState::Pending { .. }
                | AlertState::Resolved { .. }
                | AlertState::Ok { .. }
                | AlertState::Waiting { .. }
                | AlertState::Snoozed { .. }
                | AlertState::Disabled { .. } => continue,
            };
            alerts.is_collector_queue_filling |= monitor_id == COLLECTOR_QUEUE_MONITOR_ID;
            if alert.severity == Severity::Critical {
                alerts.critical.push(CriticalAlert {
                    name: name.into(),
                    fired_at,
                });
            }
        }
        alerts
    }
}

/// What `scry status` learned of the server's alerts.
#[derive(Debug, PartialEq, Eq)]
enum AlertsRead {
    /// The server listed them.
    Listed(Alerts),
    /// The server answered, but not 200 with an alert list: a 500 when its alerts query fails.
    Unreadable,
    /// Nothing answered in time.
    NoAnswer,
    /// Status didn't ask, since the server failed its health check: asking would only make status
    /// wait for it again.
    NotAsked,
}

/// What `scry status` prints: the binary's build, a line per part with its health, the free disk
/// space, the backups' size, when sessions expire, then the firing critical alerts.
#[derive(Debug)]
pub(crate) struct Report {
    /// This binary's build ([`crate::BUILD`]).
    build: Option<Build>,
    parts: [(&'static str, Health); 5],
    disk: Option<DiskFree>,
    /// `None` when the backups folder can't be read.
    backups: Option<BackupsSize>,
    /// When the running server deletes sessions; `None`, which prints no line, while it keeps every
    /// one or isn't healthy.
    expiry: Option<SessionExpiry>,
    sessions: Option<String>,
    alerts: AlertsRead,
}

impl Report {
    /// Whether every part is healthy and ClickHouse has the disk space to store records; the
    /// backups and the alerts don't count.
    pub(crate) fn is_healthy(&self) -> bool {
        self.parts
            .iter()
            .all(|(_, health)| *health == Health::Healthy)
            && self
                .disk
                .as_ref()
                .is_none_or(|disk| disk.free_bytes >= CLICKHOUSE_DISK_RESERVE_BYTES)
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let build = self.build.map_or(
            "not stamped (built without just build-release)",
            Build::as_str,
        );
        writeln!(f, "{:<11} {build}", "build")?;
        for (name, health) in &self.parts {
            writeln!(f, "{name:<11} {health}")?;
        }
        if let Some(sessions) = &self.sessions {
            writeln!(f, "{:<11} {sessions}", "sessions")?;
        }
        match &self.disk {
            Some(DiskFree {
                path,
                free_bytes,
                replay_bytes_min,
            }) => {
                let free_bytes = *free_bytes;
                // Rounded down, so a disk just below the guard's floor never shows it.
                let free = InGib(free_bytes);
                write!(f, "{:<11} {free} free on {}", "disk", path.display())?;
                let reserve_gib = CLICKHOUSE_DISK_RESERVE_BYTES >> 30;
                if free_bytes < CLICKHOUSE_DISK_RESERVE_BYTES {
                    write!(
                        f,
                        "; ClickHouse stores nothing below its {reserve_gib} GiB reserve"
                    )?;
                } else if free_bytes < CLICKHOUSE_DISK_RESERVE_BYTES.saturating_mul(2) {
                    write!(
                        f,
                        "; low: imports and secret purges wait below {} free, and ClickHouse stops \
                         storing below {reserve_gib} GiB",
                        InGib(*replay_bytes_min)
                    )?;
                }
                // The agent's free-space guard pauses forwarding at the same reading.
                if is_low_on_space(free_bytes) {
                    let floor_gib = DISK_FREE_BYTES_MIN >> 30;
                    write!(f, "; forwarding paused below {floor_gib} GiB free")?;
                }
                writeln!(f)?;
            }
            None => writeln!(f, "{:<11} unknown", "disk")?,
        }
        match &self.backups {
            Some(BackupsSize { bytes, count }) => {
                let noun = if *count == 1 { "backup" } else { "backups" };
                writeln!(f, "{:<11} {} in {count} {noun}", "backups", InGib(*bytes))?;
            }
            None => writeln!(f, "{:<11} unknown", "backups")?,
        }
        if let Some(expiry) = self.expiry {
            let days = expiry.days();
            let noun = if days == 1 { "day" } else { "days" };
            writeln!(
                f,
                "{:<11} on: a session is deleted after {days} {noun} without activity",
                "expiry"
            )?;
        }
        let alerts = match &self.alerts {
            AlertsRead::Listed(alerts) => alerts,
            AlertsRead::Unreadable => {
                return writeln!(
                    f,
                    "{:<11} unknown, since the server's answer isn't an alert list",
                    "alerts"
                );
            }
            AlertsRead::NoAnswer => {
                return writeln!(
                    f,
                    "{:<11} unknown, since the server didn't answer",
                    "alerts"
                );
            }
            AlertsRead::NotAsked => {
                return writeln!(
                    f,
                    "{:<11} unknown, since the server isn't healthy",
                    "alerts"
                );
            }
        };
        if alerts.critical.is_empty() {
            writeln!(f, "{:<11} no critical alert firing", "alerts")?;
        }
        for CriticalAlert { name, fired_at } in &alerts.critical {
            let since = fired_at.format("%Y-%m-%d %H:%M UTC");
            let name = Printable(name);
            writeln!(f, "{:<11} {name}: critical, firing since {since}", "alerts")?;
        }
        if alerts.is_collector_queue_filling {
            writeln!(
                f,
                "{:<11} collector queue filling; {COLLECTOR_QUEUE_POINTER}",
                "queue"
            )?;
        }
        Ok(())
    }
}

/// The line of `scry status` on the hooks scry hasn't taken, which prints nothing without any.
#[derive(Debug)]
pub(crate) struct Hooks(HookBacklog);

impl fmt::Display for Hooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let HookBacklog {
            waiting,
            dropped,
            dropped_since_unix_seconds,
        } = self.0;
        let verb = if waiting == 1 { "waits" } else { "wait" };
        let waiting = (waiting > 0).then(|| format!("{waiting} {verb} for scry"));
        let since = dropped_since_unix_seconds
            .and_then(|since| DateTime::from_timestamp(since, 0))
            .map_or_default(|since| format!(" since {}", since.format("%Y-%m-%d %H:%M UTC")));
        let dropped = (dropped > 0).then(|| format!("{dropped} dropped{since}"));
        let parts: Vec<String> = waiting.into_iter().chain(dropped).collect();
        if parts.is_empty() {
            return Ok(());
        }
        writeln!(f, "{:<11} {}", "hooks", parts.join("; "))
    }
}

/// What `scry hook` left for the agent, which shows even while nothing runs.
pub(crate) fn hooks(site: &Site) -> Hooks {
    Hooks(
        scry_agent::hook_backlog(&site.spool_dir())
            .inspect_err(|error| tracing::warn!(%error, "cannot count the waiting hooks"))
            .unwrap_or_default(),
    )
}

/// The report: the stores by their compose health checks (ClickHouse's `/ping`, Postgres's
/// `pg_isready`), the collector by its `health_check`, the agent by its hook receiver and the
/// server by its health route. When `docker ps` fails, the container parts read down and it still
/// checks the agent and the server; the disk then reads unknown, since only Docker names its data
/// folder.
pub(crate) async fn report(site: &Site) -> Report {
    let config = site.config();
    let containers = fetch_containers(site).await;
    if let Err(error) = &containers {
        tracing::warn!(error = %format_args!("{error:#}"), "cannot list the containers");
    }
    let state = |part| {
        containers
            .as_deref()
            .map_or(Health::DockerUnreachable, |containers| {
                part_health(containers, part)
            })
    };
    let collector = match state(Part::Collector) {
        Health::Healthy if !answers_http_ok(config.collector.health_port, "/").await => {
            Health::Unhealthy
        }
        other => other,
    };
    let agent = fetch_agent_health(&config.agent).await;
    let server = fetch_server_health(config.server.port).await;
    let expiry = if server == Health::Healthy {
        fetch_expiry(config.server.port).await
    } else {
        None
    };
    let backups = BackupsSize::measure(site)
        .inspect_err(|error| {
            tracing::warn!(error = %format_args!("{error:#}"), "cannot measure the backups");
        })
        .ok();
    // A server that needs a key this can't read says so in place of its alerts.
    let key = Secrets::read(&site.secrets_path())
        .ok()
        .map(|secrets| secrets.sign_in_key());
    let (alerts, sessions) = if server == Health::Healthy {
        tokio::join!(
            fetch_alerts(config.server.port, key.as_ref()),
            fetch_sessions(config.server.port, key.as_ref())
        )
    } else {
        (AlertsRead::NotAsked, None)
    };
    let parts = [
        (Part::ClickHouse.service(), state(Part::ClickHouse)),
        (Part::Postgres.service(), state(Part::Postgres)),
        (Part::Collector.service(), collector),
        ("agent", agent),
        ("server", server),
    ];
    Report {
        build: crate::BUILD,
        parts,
        disk: fetch_disk_free(&config.server).await,
        backups,
        expiry,
        sessions,
        alerts,
    }
}

/// The site's containers from `docker ps`.
async fn fetch_containers(site: &Site) -> anyhow::Result<Vec<(Part, ContainerState)>> {
    // The install's stores and collector share one project; a worktree's collector has its own,
    // beside the dev stores'.
    let mut containers = site.stores().fetch_containers().await?;
    if site.worktree().is_some() {
        containers.extend(site.collector().fetch_containers().await?);
    }
    Ok(containers)
}

/// A part's health from its container's state; `NotRunning` without one.
fn part_health(containers: &[(Part, ContainerState)], part: Part) -> Health {
    containers.iter().find(|(p, _)| *p == part).map_or(
        Health::NotRunning,
        |&(_, state)| match state {
            ContainerState::Running => Health::Healthy,
            ContainerState::Starting => Health::Starting,
            ContainerState::Unhealthy => Health::Unhealthy,
            ContainerState::Stopped => Health::Stopped,
        },
    )
}

/// The free space on the disk of Docker's data folder. `None` when Docker doesn't name the folder
/// or its disk can't be read.
async fn fetch_disk_free(server: &ServerConfig) -> Option<DiskFree> {
    let path = docker::fetch_data_folder().await.ok()?;
    let free_bytes = free_bytes_on(path.clone())().ok()?;
    let headroom_bytes = server.replay_disk_headroom_mib.saturating_mul(1 << 20);
    Some(DiskFree {
        path,
        free_bytes,
        replay_bytes_min: CLICKHOUSE_DISK_RESERVE_BYTES.saturating_add(headroom_bytes),
    })
}

/// The agent's health: healthy when it answers, unhealthy when a scry process holds one of its ports
/// but doesn't answer, else not running, with the first of its ports that another program listens
/// on and what holds it.
async fn fetch_agent_health(agent: &AgentConfig) -> Health {
    let is_open = async |port| TcpStream::connect(("127.0.0.1", port)).await.is_ok();
    // Any OTLP receiver answers on the OTLP ports as the agent does, but only the agent has a route
    // for hooks, which refuses a GET. It binds its three ports together, so one answers for all.
    let is_agent = async || {
        let path = "/v1/hooks/claude-code";
        fetch_http_status(agent.hook_port, path, Duration::from_secs(2)).await == Some(405)
    };
    if is_open(agent.otlp_grpc_port).await && is_agent().await {
        return Health::Healthy;
    }
    for port in [agent.otlp_grpc_port, agent.otlp_http_port, agent.hook_port] {
        if !is_open(port).await {
            continue;
        }
        // It reads every process's fds, so off the runtime.
        let holder = tokio::task::spawn_blocking(move || PortHolder::find(port))
            .await
            .unwrap_or(PortHolder::Unknown);
        let comm = match &holder {
            PortHolder::Process { comm, .. } => Some(&**comm),
            PortHolder::Unknown => None,
        };
        match comm {
            Some("scry") => return Health::Unhealthy,
            // While the service restarts, systemd itself holds the OTLP listeners, and a recent
            // systemd's fds can't be read. They don't keep scry from starting.
            Some("systemd") | None
                if port != agent.hook_port && service::keeps_listeners().await => {}
            _ => return Health::PortHeld { port, holder },
        }
    }
    Health::NotRunning
}

/// How long `scry status` waits for an answer from the server's API: its health route can take
/// the server's whole store probe to answer.
const SERVER_ANSWER_TIMEOUT: Duration = HEALTH_PROBE_TIMEOUT.saturating_add(Duration::from_secs(3));

/// The server's health from its health route on 127.0.0.1:`port`: healthy on 200, unhealthy on
/// any other HTTP answer (503 while a store it needs is down), and not running when nothing
/// answers with HTTP within [`SERVER_ANSWER_TIMEOUT`].
async fn fetch_server_health(port: u16) -> Health {
    match fetch_http_status(port, "/api/v0/health", SERVER_ANSWER_TIMEOUT).await {
        Some(200) => Health::Healthy,
        Some(_) => Health::Unhealthy,
        None => Health::NotRunning,
    }
}

/// When the server on 127.0.0.1:`port` deletes sessions, as it started with: the config file may
/// have changed since. `None` while it keeps every one, or doesn't say.
async fn fetch_expiry(port: u16) -> Option<SessionExpiry> {
    #[derive(Deserialize)]
    struct Body {
        delete_sessions_after_days: Option<SessionExpiry>,
    }

    let request = loopback::get("/api/v0/health", None);
    let response = fetch_http(port, &request, SERVER_ANSWER_TIMEOUT).await?;
    let (_, body) = loopback::parse_response(&response)?;
    let body: Body = serde_json::from_str(body).ok()?;
    body.delete_sessions_after_days
}

async fn fetch_sessions(port: u16, key: Option<&SignInKey>) -> Option<String> {
    let request = loopback::get("/api/v0/sessions/states", key);
    let response = fetch_http(port, &request, SERVER_ANSWER_TIMEOUT).await?;
    let (200, body) = loopback::parse_response(&response)? else {
        return None;
    };
    session_counts(body)
}

fn session_counts(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Table {
        number: Option<u64>,
        sessions: BTreeMap<String, Session>,
    }
    #[derive(Deserialize)]
    struct Session {
        #[serde(default)]
        root: String,
        state: scry_schema::SessionState,
    }
    let table: Table = serde_json::from_str(body).ok()?;
    if table.number == Some(0) {
        return Some("starting".into());
    }
    // By tone first, so the sessions that wait for a person lead the line.
    let mut counts = BTreeMap::new();
    for (id, session) in &table.sessions {
        // A subagent isn't another: its approval or question is its session's state too.
        if session.root != *id && table.sessions.contains_key(&session.root) {
            continue;
        }
        let words = session.state.words();
        *counts.entry((words.tone, words.short)).or_insert(0usize) += 1;
    }
    if counts.is_empty() {
        return Some("none".into());
    }
    Some(
        counts
            .into_iter()
            .map(|((_, label), count)| format!("{count} {label}"))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// The server's alerts from `GET /api/v0/alerts` on 127.0.0.1:`port`, within
/// [`SERVER_ANSWER_TIMEOUT`].
async fn fetch_alerts(port: u16, key: Option<&SignInKey>) -> AlertsRead {
    let request = loopback::get("/api/v0/alerts", key);
    let Some(response) = fetch_http(port, &request, SERVER_ANSWER_TIMEOUT).await else {
        return AlertsRead::NoAnswer;
    };
    let Some((200, body)) = loopback::parse_response(&response) else {
        return AlertsRead::Unreadable;
    };
    serde_json::from_str::<AlertList>(body).map_or(AlertsRead::Unreadable, |list| {
        AlertsRead::Listed(list.into())
    })
}

/// Whether `GET path` on 127.0.0.1:`port` answers 200 within 2 s.
pub(crate) async fn answers_http_ok(port: u16, path: &str) -> bool {
    fetch_http_status(port, path, Duration::from_secs(2)).await == Some(200)
}

/// The status code of the answer to `GET path` on 127.0.0.1:`port`, within `deadline`; `None`
/// when nothing answers in time, or something other than HTTP does.
async fn fetch_http_status(port: u16, path: &str, deadline: Duration) -> Option<u16> {
    let response = fetch_http(port, &loopback::get(path, None), deadline).await?;
    let (status, _) = loopback::parse_response(&response)?;
    Some(status)
}

/// The whole answer to `request` on 127.0.0.1:`port`, within `deadline`; `None` when nothing
/// answers in time.
async fn fetch_http(port: u16, request: &str, deadline: Duration) -> Option<String> {
    tokio::time::timeout(deadline, loopback::exchange(port, request.as_bytes()))
        .await
        .ok()?
        .ok()
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    use super::*;

    #[test]
    fn one_count_per_state_in_its_own_words_those_waiting_for_a_person_first() {
        assert_eq!(
            session_counts(r#"{"number":0,"sessions":{}}"#).as_deref(),
            Some("starting")
        );
        let body = r#"{"sessions":{
            "a":{"state":{"kind":"working","since":"2026-01-01T00:00:00Z","can_see_approvals":true}},
            "b":{"state":{"kind":"working","since":"2026-01-02T00:00:00Z","can_see_approvals":false}},
            "c":{"state":{"kind":"finished","since":"2026-01-01T00:00:00Z"}},
            "d":{"state":{"kind":"needs_approval","since":"2026-01-01T00:00:00Z","in_subagent":null}}
        }}"#;
        assert_eq!(
            session_counts(body).as_deref(),
            Some("1 Approval, 2 Working, 1 Finished")
        );
        assert_eq!(
            session_counts(r#"{"sessions":{}}"#).as_deref(),
            Some("none")
        );
    }

    #[test]
    fn a_session_and_the_subagent_it_waits_for_count_once() {
        let body = r#"{"sessions":{
            "a":{"root":"a","state":{"kind":"needs_approval","since":"2026-01-01T00:00:00Z","in_subagent":"0000000000000000000000000000000b"}},
            "b":{"root":"a","state":{"kind":"needs_approval","since":"2026-01-01T00:00:00Z","in_subagent":null}},
            "c":{"root":"a","state":{"kind":"finished","since":"2026-01-01T00:00:00Z"}},
            "d":{"root":"gone","state":{"kind":"needs_approval","since":"2026-01-01T00:00:00Z","in_subagent":null}}
        }}"#;
        assert_eq!(session_counts(body).as_deref(), Some("2 Approval"));
    }

    #[test]
    fn status_lines() {
        let parts = [
            ("clickhouse", Health::Healthy),
            ("postgres", Health::Starting),
            ("collector", Health::Unhealthy),
            ("agent", Health::NotRunning),
            ("server", Health::Healthy),
        ];
        let disk = DiskFree {
            path: "/".into(),
            free_bytes: (12 << 30) + (512 << 20),
            replay_bytes_min: 9 << 30,
        };
        let fired_at = DateTime::from_timestamp(1_795_000_000, 0).expect("a time");
        let report = Report {
            build: Some(Build::new("0123abc-dirty")),
            parts,
            disk: Some(disk),
            backups: Some(BackupsSize {
                bytes: 25 << 30,
                count: 2,
            }),
            expiry: Some(90.try_into().expect("a valid expiry")),
            sessions: None,
            alerts: AlertsRead::Listed(Alerts {
                critical: vec![CriticalAlert {
                    name: "Pipeline loop failing".into(),
                    fired_at,
                }],
                is_collector_queue_filling: true,
            }),
        };
        insta::assert_snapshot!(report.to_string());
    }

    #[test]
    fn the_hooks_line_shows_only_what_waits_or_was_dropped() {
        let line = |waiting, dropped, dropped_since_unix_seconds| {
            Hooks(HookBacklog {
                waiting,
                dropped,
                dropped_since_unix_seconds,
            })
            .to_string()
        };
        let since = Some(1_798_885_860);
        assert_eq!(line(0, 0, None), "");
        assert_eq!(line(1, 0, None), "hooks       1 waits for scry\n");
        assert_eq!(line(0, 3, None), "hooks       3 dropped\n");
        assert_eq!(
            line(0, 3, since),
            "hooks       3 dropped since 2027-01-02 10:31 UTC\n"
        );
        assert_eq!(
            line(24_414, 120, since),
            "hooks       24414 wait for scry; 120 dropped since 2027-01-02 10:31 UTC\n"
        );
    }

    #[test]
    fn the_disk_line_warns_near_clickhouses_reserve_and_below_the_agents_floor() {
        let parts = ["clickhouse", "postgres", "collector", "agent", "server"]
            .map(|name| (name, Health::Healthy));
        let gib = 1 << 30;
        let (stores_nothing, low, paused) = (
            "; ClickHouse stores nothing below its 5 GiB reserve",
            "; low: imports and secret purges wait below 9.0 GiB free, and ClickHouse stops \
             storing below 5 GiB",
            "; forwarding paused below 1 GiB free",
        );
        for (free_bytes, line) in [
            (
                gib / 2,
                format!("0.5 GiB free on /{stores_nothing}{paused}"),
            ),
            (
                gib - 1,
                format!("0.9 GiB free on /{stores_nothing}{paused}"),
            ),
            (gib, format!("1.0 GiB free on /{stores_nothing}")),
            (
                gib + gib / 10 - 1,
                format!("1.0 GiB free on /{stores_nothing}"),
            ),
            (5 * gib - 1, format!("4.9 GiB free on /{stores_nothing}")),
            (5 * gib, format!("5.0 GiB free on /{low}")),
            (10 * gib - 1, format!("9.9 GiB free on /{low}")),
            (10 * gib, "10.0 GiB free on /".to_owned()),
        ] {
            let report = Report {
                build: None,
                parts: parts.clone(),
                disk: Some(DiskFree {
                    path: "/".into(),
                    free_bytes,
                    replay_bytes_min: 9 * gib,
                }),
                backups: None,
                expiry: None,
                sessions: None,
                alerts: AlertsRead::NoAnswer,
            };
            assert!(
                report
                    .to_string()
                    .contains(&format!("disk        {line}\n")),
                "{free_bytes} bytes"
            );
            assert_eq!(
                report.is_healthy(),
                free_bytes >= 5 * gib,
                "{free_bytes} bytes"
            );
        }
        let unknown = Report {
            build: None,
            parts: parts.clone(),
            disk: None,
            backups: None,
            expiry: None,
            sessions: None,
            alerts: AlertsRead::NoAnswer,
        };
        assert!(unknown.to_string().ends_with(
            "disk        unknown\nbackups     unknown\nalerts      unknown, since the server didn't answer\n"
        ));
        let quiet = Report {
            build: None,
            parts,
            disk: None,
            backups: Some(BackupsSize { bytes: 0, count: 1 }),
            expiry: None,
            sessions: None,
            alerts: AlertsRead::Listed(Alerts {
                critical: Vec::new(),
                is_collector_queue_filling: false,
            }),
        };
        assert!(
            quiet.to_string().ends_with(
                "backups     0.0 GiB in 1 backup\nalerts      no critical alert firing\n"
            )
        );
        assert!(
            unknown
                .to_string()
                .starts_with("build       not stamped (built without just build-release)\n")
        );
    }

    #[test]
    fn parts_take_their_own_container_state() {
        let containers = [
            (Part::ClickHouse, ContainerState::Running),
            (Part::Postgres, ContainerState::Starting),
            (Part::Collector, ContainerState::Stopped),
        ];
        assert_eq!(part_health(&containers, Part::ClickHouse), Health::Healthy);
        assert_eq!(part_health(&containers, Part::Postgres), Health::Starting);
        assert_eq!(part_health(&containers, Part::Collector), Health::Stopped);
        assert_eq!(
            part_health(
                &[(Part::Collector, ContainerState::Unhealthy)],
                Part::Collector
            ),
            Health::Unhealthy
        );
        assert_eq!(
            part_health(&containers[..2], Part::Collector),
            Health::NotRunning
        );
    }

    #[test]
    fn is_healthy_only_when_every_part_is() {
        let healthy = ["clickhouse", "postgres", "collector", "agent", "server"]
            .map(|name| (name, Health::Healthy));
        assert!(
            Report {
                build: None,
                parts: healthy.clone(),
                disk: None,
                backups: None,
                expiry: None,
                sessions: None,
                alerts: AlertsRead::NoAnswer,
            }
            .is_healthy()
        );
        let mut starting = healthy;
        starting[4].1 = Health::Starting;
        assert!(
            !Report {
                build: None,
                parts: starting,
                disk: None,
                backups: None,
                expiry: None,
                sessions: None,
                alerts: AlertsRead::NoAnswer,
            }
            .is_healthy()
        );
    }

    #[test]
    fn only_firing_alerts_show_and_only_critical_ones_by_name() {
        let list: AlertList = serde_json::from_value(alert_list()).expect("parses");
        assert_eq!(
            Alerts::from(list),
            Alerts {
                critical: vec![CriticalAlert {
                    name: "Pipeline loop failing".into(),
                    fired_at: "2026-11-20T03:12:00Z".parse().expect("a time"),
                }],
                is_collector_queue_filling: true,
            }
        );
    }

    /// `GET /api/v0/alerts`'s body with a warning and a critical alert firing, one pending and
    /// one monitor at ok.
    fn alert_list() -> serde_json::Value {
        let alert = |monitor_id: &str, name: &str, state: serde_json::Value| {
            serde_json::json!({
                "monitor_id": monitor_id, "name": name, "category": "resource",
                "subject": format!("monitor:{monitor_id}"), "fingerprint": null, "state": state,
            })
        };
        let opened = |severity: &str| {
            serde_json::json!({
                "alert_id": "7f0c0c6e-6a43-4c1e-9d0c-0b6b8a1d2e3f", "target": {"kind": "no_data"},
                "severity": severity, "unit": null,
            })
        };
        let at = "2026-11-20T03:12:00Z";
        let with = |mut opened: serde_json::Value, state: serde_json::Value| {
            opened
                .as_object_mut()
                .expect("an object")
                .extend(state.as_object().expect("an object").clone());
            opened
        };
        serde_json::json!({"alerts": [
            alert(
                &COLLECTOR_QUEUE_MONITOR_ID.to_string(),
                "Collector queue filling",
                with(opened("warning"), serde_json::json!({"kind": "firing", "fired_at": at, "value": 900.0})),
            ),
            alert(
                "00000000-0000-4000-8000-00000000000b",
                "Pipeline loop failing",
                with(opened("critical"), serde_json::json!({"kind": "firing", "fired_at": at, "value": null})),
            ),
            alert(
                "5b1f9f6e-1d0e-4f4e-8b8e-2f0f7c6d5a4b",
                "Slow tools",
                with(opened("critical"), serde_json::json!({"kind": "pending", "pending_since": at, "value": 3.0})),
            ),
            alert(
                "6c2a0a7f-2e1f-4a5f-9c9f-3a1a8d7e6b5c",
                "Quiet",
                serde_json::json!({"kind": "ok", "since": at}),
            ),
        ]})
    }

    // A server that answers with anything but its alert list reads apart from one that doesn't
    // answer at all.
    #[tokio::test]
    async fn the_alerts_read_as_listed_unreadable_or_unanswered() {
        let listed = format!("HTTP/1.1 200 OK\r\n\r\n{}", alert_list()).into_bytes();
        let critical = Alerts {
            critical: vec![CriticalAlert {
                name: "Pipeline loop failing".into(),
                fired_at: "2026-11-20T03:12:00Z".parse().expect("a time"),
            }],
            is_collector_queue_filling: true,
        };
        for (reply, read) in [
            (listed, AlertsRead::Listed(critical)),
            (
                b"HTTP/1.1 500 Internal Server Error\r\n\r\n{}".to_vec(),
                AlertsRead::Unreadable,
            ),
            (
                b"HTTP/1.1 200 OK\r\n\r\n{\"alerts\": [{\"kind\": \"firing\"}]}".to_vec(),
                AlertsRead::Unreadable,
            ),
        ] {
            let (port, server) = serve_once(reply, Duration::ZERO).await;
            assert_eq!(fetch_alerts(port, None).await, read);
            server.await.expect("server ran");
        }

        let closed = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let port = closed.local_addr().expect("bound").port();
        drop(closed);
        assert_eq!(fetch_alerts(port, None).await, AlertsRead::NoAnswer);

        let parts = ["clickhouse", "postgres", "collector", "agent", "server"]
            .map(|name| (name, Health::Healthy));
        let report = |alerts| Report {
            build: None,
            parts: parts.clone(),
            disk: None,
            backups: None,
            expiry: None,
            sessions: None,
            alerts,
        };
        assert!(
            report(AlertsRead::Unreadable)
                .to_string()
                .ends_with("alerts      unknown, since the server's answer isn't an alert list\n")
        );
        assert!(
            report(AlertsRead::NoAnswer)
                .to_string()
                .ends_with("alerts      unknown, since the server didn't answer\n")
        );
    }

    #[test]
    fn a_monitor_name_prints_with_its_control_characters_escaped() {
        for (name, printed) in [
            ("Pipeline loop failing", "Pipeline loop failing"),
            ("Owner's café \\ \"x\"\tend", "Owner's café \\ \"x\"\\tend"),
            ("x\u{1b}]52;c;aGk=\u{7}", "x\\u{1b}]52;c;aGk=\\u{7}"),
            ("\u{1b}[2J", "\\u{1b}[2J"),
            ("\u{9b}31m", "\\u{9b}31m"),
            ("a\nserver      healthy", "a\\nserver      healthy"),
            ("a\rb", "a\\rb"),
            ("del\u{7f}", "del\\u{7f}"),
        ] {
            assert_eq!(Printable(name).to_string(), printed, "{name:?}");
        }
        let report = Report {
            build: None,
            parts: ["clickhouse", "postgres", "collector", "agent", "server"]
                .map(|name| (name, Health::Healthy)),
            disk: None,
            backups: None,
            expiry: None,
            sessions: None,
            alerts: AlertsRead::Listed(Alerts {
                critical: vec![CriticalAlert {
                    name: "x\u{1b}]52;c;aGk=\u{7}".into(),
                    fired_at: "2026-11-20T03:12:00Z".parse().expect("a time"),
                }],
                is_collector_queue_filling: false,
            }),
        };
        assert!(report.to_string().ends_with(
            "alerts      x\\u{1b}]52;c;aGk=\\u{7}: critical, firing since 2026-11-20 03:12 UTC\n"
        ));
    }

    /// A port whose one connection gets `reply` after `delay`, and the task serving it.
    async fn serve_once(reply: impl Into<Vec<u8>>, delay: Duration) -> (u16, JoinHandle<()>) {
        let reply = reply.into();
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let port = listener.local_addr().expect("bound").port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accepts");
            let mut request = [0_u8; 256];
            let _ = stream.read(&mut request).await.expect("reads");
            // test-wait: simulate the listener latency measured by the probe.
            tokio::time::sleep(delay).await;
            stream.write_all(&reply).await.expect("writes");
        });
        (port, server)
    }

    // Another program's listener takes the connection too, and an OTLP receiver answers as well as
    // the agent does on the OTLP ports, so only the hook receiver's answer counts.
    #[tokio::test]
    async fn the_agent_is_healthy_only_when_its_hook_receiver_answers() {
        let listen = async || {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
            let port = listener.local_addr().expect("bound").port();
            (listener, port)
        };
        let (grpc, otlp_grpc_port) = listen().await;
        let (http, otlp_http_port) = listen().await;
        let held = |port| Health::PortHeld {
            port,
            holder: PortHolder::find(port),
        };
        for (reply, is_agent) in [
            (&b"HTTP/1.0 405 Method Not Allowed\r\n\r\n"[..], true),
            (b"HTTP/1.0 200 OK\r\n\r\n<!doctype html>", false),
            (b"HTTP/1.0 404 Not Found\r\n\r\n", false),
        ] {
            let (hook_port, server) = serve_once(reply, Duration::ZERO).await;
            let agent = AgentConfig {
                otlp_grpc_port,
                otlp_http_port,
                hook_port,
                ..AgentConfig::default()
            };
            let health = if is_agent {
                Health::Healthy
            } else {
                held(otlp_grpc_port)
            };
            assert_eq!(fetch_agent_health(&agent).await, health);
            server.await.expect("server ran");
        }

        let (hook, hook_port) = listen().await;
        drop(hook);
        let agent = AgentConfig {
            otlp_grpc_port,
            otlp_http_port,
            hook_port,
            ..AgentConfig::default()
        };
        drop(grpc);
        assert_eq!(fetch_agent_health(&agent).await, held(otlp_http_port));
        drop(http);
        assert_eq!(fetch_agent_health(&agent).await, Health::NotRunning);
    }

    #[tokio::test]
    async fn answers_http_ok_reads_the_status_line() {
        for (reply, ok) in [
            (&b"HTTP/1.1 200 OK\r\n\r\n"[..], true),
            (b"HTTP/1.1 503 Service Unavailable\r\n\r\n", false),
            (b"nonsense", false),
        ] {
            let (port, server) = serve_once(reply, Duration::ZERO).await;
            assert_eq!(answers_http_ok(port, "/").await, ok);
            server.await.expect("server ran");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn server_health_reads_any_answer_but_200_as_unhealthy() {
        // A server whose Postgres is down answers 503 only once its store probe times out.
        let after_probe = HEALTH_PROBE_TIMEOUT + Duration::from_millis(100);
        for (reply, delay, health) in [
            (
                &b"HTTP/1.1 200 OK\r\n\r\n"[..],
                Duration::ZERO,
                Health::Healthy,
            ),
            (
                b"HTTP/1.1 503 Service Unavailable\r\n\r\n",
                after_probe,
                Health::Unhealthy,
            ),
            (
                b"HTTP/1.0 404 Not Found\r\n\r\n",
                Duration::ZERO,
                Health::Unhealthy,
            ),
            (b"nonsense, not http", Duration::ZERO, Health::NotRunning),
        ] {
            let (port, server) = serve_once(reply, delay).await;
            assert_eq!(fetch_server_health(port).await, health, "{delay:?}");
            server.await.expect("server ran");
        }

        let closed = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let port = closed.local_addr().expect("bound").port();
        drop(closed);
        assert_eq!(fetch_server_health(port).await, Health::NotRunning);
    }

    #[tokio::test]
    async fn the_expiry_is_the_one_the_server_says_it_runs_with() {
        for (body, days) in [
            (r#"{"delete_sessions_after_days":90}"#, Some(90)),
            (r#"{"delete_sessions_after_days":null}"#, None),
            ("{}", None),
        ] {
            let reply = format!("HTTP/1.1 200 OK\r\n\r\n{body}");
            let (port, server) = serve_once(reply.into_bytes(), Duration::ZERO).await;
            assert_eq!(fetch_expiry(port).await.map(SessionExpiry::days), days);
            server.await.expect("server ran");
        }
    }
}
