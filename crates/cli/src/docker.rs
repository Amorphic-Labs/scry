//! Docker and Compose, run as commands: the containers of one compose project.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::{ExitStatus, Output, Stdio};
use std::time::Duration;

use anyhow::{Context, bail};
use backon::{ExponentialBuilder, Retryable};
use scry_server::ContainerId;
use tokio::process::Command;

use crate::config::StoresConfig;
use crate::files;
use crate::secrets::Secrets;
use crate::terminal::{Failure, Next};

/// One of scry's containers, by its compose service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    ClickHouse,
    Postgres,
    Collector,
}

impl Part {
    /// Every part, in start order.
    pub(crate) const ALL: [Self; 3] = [Self::ClickHouse, Self::Postgres, Self::Collector];
    /// The stores' parts, which a worktree shares and never starts.
    pub(crate) const STORES: [Self; 2] = [Self::ClickHouse, Self::Postgres];

    /// The part's compose service name.
    pub(crate) const fn service(self) -> &'static str {
        match self {
            Self::ClickHouse => "clickhouse",
            Self::Postgres => "postgres",
            Self::Collector => "collector",
        }
    }

    fn from_service(service: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|part| part.service() == service)
    }
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.service())
    }
}

/// One of compose.yaml's top-level volumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Volume {
    ClickHouseData,
    PostgresData,
    CollectorQueue,
}

impl Volume {
    /// Every volume compose.yaml declares, which `down --volumes` deletes.
    #[cfg(test)]
    pub(crate) const ALL: [Self; 3] = [
        Self::ClickHouseData,
        Self::PostgresData,
        Self::CollectorQueue,
    ];
    /// The stores' volumes, which hold their data.
    pub(crate) const STORES: [Self; 2] = [Self::ClickHouseData, Self::PostgresData];

    /// The volume's key in compose.yaml's `volumes:`.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::ClickHouseData => "clickhouse-data",
            Self::PostgresData => "postgres-data",
            Self::CollectorQueue => "collector-queue",
        }
    }
}

/// A container's state, as Docker reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContainerState {
    /// Exited, dead, or created and never started.
    Stopped,
    /// Running, its health check not yet passing.
    Starting,
    /// Running, its health check failed its retries. Docker leaves it running as it is.
    Unhealthy,
    /// Running, and healthy where it has a health check.
    Running,
}

/// How long a `docker` query ([`run`]) may take before it is killed: a daemon that answers at all
/// answers `ps`, `info`, `version`, `volume ls` and `network` in well under a second.
const QUERY_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a compose command that creates, starts, stops or removes containers may take before
/// it is killed, an image pull and the wait for health checks included.
const STEP_TIMEOUT: Duration = Duration::from_mins(15);

/// How long a compose command may run before it is killed, so a frozen Docker daemon can't hang
/// `scry` forever.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ComposeLimit {
    /// A command that creates, starts, stops or removes containers: [`STEP_TIMEOUT`].
    Step,
    /// A command whose run time follows the data it copies, such as a store's dump or archive, or
    /// the user who reads it, such as `logs --follow`: no limit.
    Unbounded,
}

/// The `docker compose` command for one project of the generated compose file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Compose {
    file: PathBuf,
    project: Box<str>,
    ports: StoresConfig,
}

/// The secrets a compose command puts in its environment: the compose file requires each one.
#[derive(Clone, Copy)]
struct ComposeSecrets<'s> {
    clickhouse: &'s str,
    postgres: &'s str,
    collector_token: &'s str,
}

/// Placeholder secrets, for a command that creates no store and starts no collector.
const UNUSED_SECRETS: ComposeSecrets<'static> = ComposeSecrets {
    clickhouse: "unused",
    postgres: "unused",
    collector_token: "unused",
};

impl Compose {
    /// The command for `project` of the compose file at `file`, with the stores' ports.
    pub(crate) const fn new(file: PathBuf, project: Box<str>, ports: StoresConfig) -> Self {
        Self {
            file,
            project,
            ports,
        }
    }

    /// The name Docker gives `volume` in this project.
    pub(crate) fn volume(&self, volume: Volume) -> String {
        format!("{}_{}", self.project, volume.key())
    }

    /// Runs `docker compose <args>`. The passwords and the collector token go in the environment,
    /// never on the command line. The collector config's digest goes there too, so a changed
    /// config recreates the collector.
    pub(crate) async fn run(&self, args: &[&str], secrets: &Secrets) -> anyhow::Result<()> {
        let collector_token = secrets.collector_token();
        self.run_with_secrets(
            args,
            ComposeSecrets {
                clickhouse: secrets.clickhouse().expose(),
                postgres: secrets.postgres().expose(),
                collector_token: collector_token.expose(),
            },
            Stdio::inherit(),
            Stdio::inherit(),
            ComposeLimit::Step,
        )
        .await
    }

    /// Runs `docker compose <args>` as [`Self::run`] does, for a command that creates no store,
    /// with placeholder secrets, because the compose file requires each of them. `stdin` is
    /// compose's, so a file locked through it stays locked while compose runs, should this
    /// process die first.
    pub(crate) async fn run_without_secrets(
        &self,
        args: &[&str],
        stdin: Stdio,
        limit: ComposeLimit,
    ) -> anyhow::Result<()> {
        self.run_with_secrets(args, UNUSED_SECRETS, stdin, Stdio::inherit(), limit)
            .await
    }

    /// Runs `command` in `part`'s running container with `docker compose exec`, reading `stdin`
    /// and writing `stdout`. It needs no password: each store's container signs its own tools in.
    pub(crate) async fn exec(
        &self,
        part: Part,
        command: &[&str],
        stdin: Stdio,
        stdout: Stdio,
    ) -> anyhow::Result<()> {
        let args: Vec<&str> = ["exec", "-T", part.service()]
            .into_iter()
            .chain(command.iter().copied())
            .collect();
        self.run_with_secrets(
            &args,
            UNUSED_SECRETS,
            stdin,
            stdout,
            ComposeLimit::Unbounded,
        )
        .await
    }

    /// Runs `command` with `entrypoint` in a one-off container of the `clickhouse-files` service,
    /// which mounts ClickHouse's data volume, has no network and logs nothing, so an archive of
    /// the volume on `stdout` or `stdin` never reaches Docker's logs; the container is removed when
    /// it exits, or killed past `limit`. It needs no password: the service runs no store.
    pub(crate) async fn run_clickhouse_files(
        &self,
        entrypoint: &str,
        command: &[&str],
        stdin: Stdio,
        stdout: Stdio,
        limit: ComposeLimit,
    ) -> anyhow::Result<()> {
        let args: Vec<&str> = [
            "--profile",
            "files",
            "run",
            "--rm",
            "--no-deps",
            "-T",
            "--entrypoint",
            entrypoint,
            "clickhouse-files",
        ]
        .into_iter()
        .chain(command.iter().copied())
        .collect();
        self.run_with_secrets(&args, UNUSED_SECRETS, stdin, stdout, limit)
            .await
    }

    async fn run_with_secrets(
        &self,
        args: &[&str],
        secrets: ComposeSecrets<'_>,
        stdin: Stdio,
        stdout: Stdio,
        limit: ComposeLimit,
    ) -> anyhow::Result<()> {
        let ComposeSecrets {
            clickhouse,
            postgres,
            collector_token,
        } = secrets;
        let digest =
            files::collector_config_digest(&self.file.with_file_name(files::COLLECTOR_CONFIG))?;
        let mut command = Command::new("docker");
        command
            .arg("compose")
            .arg("--file")
            .arg(&self.file)
            .args(["--project-name", &*self.project])
            .args(args)
            .env("SCRY_CLICKHOUSE_PASSWORD", clickhouse)
            .env("SCRY_POSTGRES_PASSWORD", postgres)
            .env("SCRY_COLLECTOR_TOKEN", collector_token)
            .env(
                "SCRY_CLICKHOUSE_PORT",
                self.ports.clickhouse_http_port.to_string(),
            )
            .env(
                "SCRY_CLICKHOUSE_NATIVE_PORT",
                self.ports.clickhouse_native_port.to_string(),
            )
            .env("SCRY_POSTGRES_PORT", self.ports.postgres_port.to_string())
            .env("SCRY_COLLECTOR_CONFIG_DIGEST", digest)
            .stdin(stdin)
            .stdout(stdout);
        let command_name = || format!("compose {}", args.join(" "));
        let status = match limit {
            ComposeLimit::Step => within(STEP_TIMEOUT, &mut command).await,
            ComposeLimit::Unbounded => Ok(run_to_end(&mut command).await),
        }
        .map_err(|source| DockerError::Hung {
            command: command_name(),
            source,
        })?
        .context("cannot run docker compose")?
        .status;
        if !status.success() {
            bail!(DockerError::Stopped {
                command: command_name(),
                status,
            });
        }
        Ok(())
    }

    /// The state of each of the project's containers, from labels, so it needs neither the
    /// compose file nor the passwords. One `docker ps` reads them all at once, so a container
    /// that `scry down` removes meanwhile can't fail it. A part with no container is absent.
    pub(crate) async fn fetch_containers(&self) -> anyhow::Result<Vec<(Part, ContainerState)>> {
        let label = format!("label=com.docker.compose.project={}", self.project);
        let format = "{{.Label \"com.docker.compose.service\"}}\t{{.State}}\t{{.Status}}";
        let out = run(&["ps", "--all", "--filter", &label, "--format", format]).await?;
        Ok(parse_states(std::str::from_utf8(&out.stdout)?))
    }

    /// The full id of each of the project's running containers, from labels as
    /// [`Self::fetch_containers`] reads them. A part with no running container is absent.
    pub(crate) async fn fetch_container_ids(&self) -> anyhow::Result<Vec<(Part, ContainerId)>> {
        let label = format!("label=com.docker.compose.project={}", self.project);
        let format = "{{.Label \"com.docker.compose.service\"}}\t{{.ID}}";
        let out = run(&["ps", "--no-trunc", "--filter", &label, "--format", format]).await?;
        Ok(parse_ids(std::str::from_utf8(&out.stdout)?))
    }
}

/// Each line of `docker ps`'s `service\tid`; services that aren't scry's, and ids that aren't
/// full ones, are skipped.
fn parse_ids(text: &str) -> Vec<(Part, ContainerId)> {
    text.lines()
        .filter_map(|line| {
            let (service, id) = line.split_once('\t')?;
            Some((Part::from_service(service)?, id.parse().ok()?))
        })
        .collect()
}

/// Each line of `docker ps`'s `service\tstate\tstatus`, whose status ends in the health check's
/// state, as in `Up 5 seconds (health: starting)`; services that aren't scry's are skipped.
fn parse_states(text: &str) -> Vec<(Part, ContainerState)> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let part = Part::from_service(fields.next()?)?;
            let state = match (fields.next()?, fields.next().unwrap_or_default()) {
                ("running", status) if status.contains("(health: starting)") => {
                    ContainerState::Starting
                }
                ("running", status) if status.contains("(unhealthy)") => ContainerState::Unhealthy,
                ("running", _) => ContainerState::Running,
                _ => ContainerState::Stopped,
            };
            Some((part, state))
        })
        .collect()
}

/// Runs `entrypoint` with `args` in a one-off container of `service`'s image, which reads `stdin`,
/// mounts `volume` read-only when given one, as `name:folder`, and has no network. It belongs to no
/// project and changes nothing. Fails with what the command printed when it fails.
pub(crate) async fn check_in_image(
    service: &str,
    volume: Option<&str>,
    entrypoint: &str,
    args: &[&str],
    stdin: Stdio,
) -> anyhow::Result<()> {
    let mount = volume.map(|volume| format!("{volume}:ro"));
    let mut command = Command::new("docker");
    command
        .args(["run", "--rm", "--interactive", "--network", "none"])
        .args(["--log-driver", "none"]);
    if let Some(mount) = &mount {
        command.args(["--volume", mount]);
    }
    let output = command
        .args(["--entrypoint", entrypoint, files::image(service)])
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("cannot run docker")?
        .wait_with_output()
        .await
        .context("cannot wait for docker")?;
    if !output.status.success() {
        let printed = String::from_utf8_lossy(&output.stderr);
        bail!(Failure::of(
            DockerError::Check {
                entrypoint: entrypoint.to_owned(),
                status: output.status,
                stderr: printed.trim().to_owned(),
            },
            Next::look_at_scry()
        ));
    }
    Ok(())
}

/// Docker's data folder, which Docker calls `DockerRootDir`: it holds the named volumes, the
/// stores' data and the collector's queue.
pub(crate) async fn fetch_data_folder() -> anyhow::Result<PathBuf> {
    let out = run(&["info", "--format", "{{.DockerRootDir}}"]).await?;
    let data_folder =
        String::from_utf8(out.stdout).context("docker info printed a folder that isn't UTF-8")?;
    Ok(PathBuf::from(data_folder.trim()))
}

/// Runs `docker <args>` and returns its output when it succeeds.
pub(crate) async fn run(args: &[&str]) -> anyhow::Result<Output> {
    let mut command = Command::new("docker");
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = within(QUERY_TIMEOUT, &mut command)
        .await
        .map_err(|source| DockerError::Hung {
            command: args.join(" "),
            source,
        })?
        .context("cannot run docker")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(DockerError::failed(
            args.first().unwrap_or(&""),
            stderr.trim()
        ));
    }
    Ok(out)
}

/// Why a `docker` command that started gave no result.
#[derive(Debug, thiserror::Error)]
enum DockerError {
    #[error("{entrypoint} failed ({status}): {stderr}")]
    Check {
        entrypoint: String,
        status: ExitStatus,
        stderr: String,
    },
    #[error("docker {command} hung")]
    Hung {
        command: String,
        #[source]
        source: HungError,
    },
    /// It said why on standard error itself.
    #[error("docker {command} failed ({status})")]
    Stopped { command: String, status: ExitStatus },
    #[error("docker {command} failed: {stderr}")]
    Failed {
        command: String,
        stderr: String,
        /// What the command line's message says of the daemon, when it is about it.
        daemon: Option<DaemonProblem>,
    },
}

#[derive(Debug, thiserror::Error)]
#[error("it didn't end within {limit:?}, so it was killed")]
struct HungError {
    limit: Duration,
}

/// Why the docker command line can't use the daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DaemonProblem {
    /// No daemon answers yet.
    Silent,
    /// The daemon refuses this user.
    Forbidden,
}

impl DockerError {
    /// That `docker <command>` failed with `stderr`, the only thing that says why, in the command
    /// line's older or newer wording. A permission error reads "permission denied while trying to
    /// connect".
    fn failed(command: &str, stderr: &str) -> Self {
        let says = |text: &str| stderr.contains(text);
        let daemon = if says("Cannot connect to the Docker daemon")
            || says("failed to connect to the docker API")
        {
            Some(DaemonProblem::Silent)
        } else {
            says("permission denied").then_some(DaemonProblem::Forbidden)
        };
        Self::Failed {
            command: command.to_owned(),
            stderr: stderr.to_owned(),
            daemon,
        }
    }
}

/// [`run_to_end`] within `limit`; past it, the child is killed.
async fn within(limit: Duration, command: &mut Command) -> Result<io::Result<Output>, HungError> {
    tokio::time::timeout(limit, run_to_end(command))
        .await
        .map_err(|_elapsed| HungError { limit })
}

/// Runs `command` to its end, with the streams it set, and returns its status and whatever it
/// piped: unlike `output()`, which pipes stdout and stderr whatever the command set.
async fn run_to_end(command: &mut Command) -> io::Result<Output> {
    // A caller that stops waiting drops the child, which this kills.
    command.kill_on_drop(true).spawn()?.wait_with_output().await
}

/// Waits for the Docker API with backoff: at boot the user unit can start before the system's
/// `docker.service`. Fails at once when `docker` can't run or the daemon refuses the user, which
/// waiting can't fix, and when Compose is missing or too old; each failure says what to do.
pub(crate) async fn wait_for_docker() -> anyhow::Result<()> {
    (|| run(&["version", "--format", "{{.Server.Version}}"]))
        .retry(backoff(30))
        .when(is_daemon_unreachable)
        .notify(|_, wait| {
            tracing::info!(?wait, "waiting for docker; start it if it isn't running");
        })
        .await
        .map_err(|error| match way_out(&error) {
            Some(way_out) => error.context(Failure::new(
                "scry can't use Docker",
                Next::run(way_out, "docker version", " shows when it works"),
            )),
            None => error,
        })?;
    let compose = run(&["compose", "version", "--short"])
        .await
        .with_context(|| Failure::new("cannot read Docker Compose's version", install_compose()))?;
    check_compose_version(String::from_utf8_lossy(&compose.stdout).trim())
}

/// The first Compose release that takes a config's content inline, as compose.yaml writes
/// ClickHouse's settings.
const COMPOSE_VERSION_MIN: [u32; 3] = [2, 23, 1];

/// What to do about a Compose that is missing or older than [`COMPOSE_VERSION_MIN`].
fn install_compose() -> Next {
    Next::run(
        "install a new Docker Compose plugin as https://docs.docker.com/compose/install/linux/ \
         shows, then run ",
        "scry up",
        " again",
    )
}

#[derive(Debug, thiserror::Error)]
#[error(
    "this machine has Docker Compose {version}: scry needs {} or newer",
    COMPOSE_VERSION_MIN.map(|number| number.to_string()).join(".")
)]
struct OldComposeError {
    version: String,
}

/// Fails when `version`, as `docker compose version --short` prints it (`2.21.0`,
/// `v2.24.5-desktop.1`), is older than [`COMPOSE_VERSION_MIN`]. A spelling it can't read passes.
fn check_compose_version(version: &str) -> anyhow::Result<()> {
    let numbers: Vec<u32> = version
        .trim_start_matches('v')
        .split(|c: char| !c.is_ascii_digit())
        .map_while(|number| number.parse().ok())
        .take(COMPOSE_VERSION_MIN.len())
        .collect();
    if numbers.len() == COMPOSE_VERSION_MIN.len() && numbers.as_slice() < &COMPOSE_VERSION_MIN {
        let version = version.to_owned();
        bail!(Failure::of(OldComposeError { version }, install_compose()));
    }
    Ok(())
}

/// What to do about an `error` of [`run`] that shows Docker isn't installed, isn't running or
/// refuses this user; `None` for any other.
fn way_out(error: &anyhow::Error) -> Option<&'static str> {
    let is_missing = error
        .downcast_ref::<io::Error>()
        .is_some_and(|error| error.kind() == io::ErrorKind::NotFound);
    if is_missing {
        return Some(
            "scry runs its databases in Docker, and there is no `docker` command here: install \
             Docker Engine as https://docs.docker.com/engine/install/ shows; ",
        );
    }
    if is_daemon_unreachable(error) {
        return Some(
            "Docker doesn't answer: start it, for example with `sudo systemctl start docker`; ",
        );
    }
    (daemon_problem(error) == Some(DaemonProblem::Forbidden)).then_some(
        "this user may not use Docker: add it to the docker group as \
         https://docs.docker.com/engine/install/linux-postinstall/ shows, then restart the \
         machine, so that scry's service gets the new group too; ",
    )
}

/// Whether `run` failed because no daemon answers yet.
fn is_daemon_unreachable(error: &anyhow::Error) -> bool {
    daemon_problem(error) == Some(DaemonProblem::Silent)
}

fn daemon_problem(error: &anyhow::Error) -> Option<DaemonProblem> {
    match error.downcast_ref()? {
        DockerError::Failed { daemon, .. } => *daemon,
        DockerError::Hung { .. } | DockerError::Stopped { .. } | DockerError::Check { .. } => None,
    }
}

/// Exponential backoff with jitter up to 10 s between tries.
pub(crate) fn backoff(times: usize) -> ExponentialBuilder {
    ExponentialBuilder::default()
        .with_max_delay(Duration::from_secs(10))
        .with_max_times(times)
        .with_jitter()
}

/// Whether the volume `name` exists. Fails when Docker can't answer, so an unreachable daemon
/// never reads as a missing volume.
pub(crate) async fn volume_exists(name: &str) -> anyhow::Result<bool> {
    let filter = format!("name={name}");
    let out = run(&["volume", "ls", "--quiet", "--filter", &filter]).await?;
    Ok(lists_volume(std::str::from_utf8(&out.stdout)?, name))
}

/// Whether `docker volume ls --quiet`'s `listing` holds `name`. Docker's name filter matches
/// substrings, so only a whole line counts.
fn lists_volume(listing: &str, name: &str) -> bool {
    listing.lines().any(|line| line == name)
}

/// Creates the `scry` network the stores and worktree collectors share, unless it exists.
pub(crate) async fn ensure_network() -> anyhow::Result<()> {
    if run(&["network", "inspect", "scry"]).await.is_err() {
        run(&["network", "create", "scry"]).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn only_an_unanswering_daemon_is_waited_for() {
        let failed = |stderr: &str| anyhow::Error::new(DockerError::failed("version", stderr));
        for (error, waits) in [
            (
                failed(
                    "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
                ),
                true,
            ),
            (
                failed(
                    "failed to connect to the docker API at unix:///var/run/docker.sock; check if the path is correct and if the daemon is running: dial unix /var/run/docker.sock: connect: no such file or directory",
                ),
                true,
            ),
            (
                failed(
                    "permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock: connect: permission denied",
                ),
                false,
            ),
            (
                failed(
                    "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock",
                ),
                false,
            ),
            (
                anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::NotFound))
                    .context("cannot run docker"),
                false,
            ),
        ] {
            assert_eq!(is_daemon_unreachable(&error), waits, "{error:#}");
        }
    }

    #[test]
    fn a_docker_that_waiting_cannot_fix_says_what_to_do() {
        let missing = anyhow::Error::new(io::Error::from(io::ErrorKind::NotFound))
            .context("cannot run docker");
        let refused = anyhow::Error::new(DockerError::failed(
            "version",
            "permission denied while trying to connect to the docker API at \
             unix:///var/run/docker.sock",
        ));
        for (error, advice) in [
            (missing, "install Docker Engine"),
            (refused, "add it to the docker group"),
        ] {
            assert!(
                way_out(&error).is_some_and(|way_out| way_out.contains(advice)),
                "{error:#}"
            );
        }
        let other = anyhow::Error::new(DockerError::failed(
            "version",
            "client version 1.40 is too old",
        ));
        assert_eq!(way_out(&other), None);
    }

    #[test]
    fn a_compose_older_than_inline_configs_is_refused() {
        for (version, is_refused) in [
            ("2.20.3", true),
            ("v2.23.0", true),
            ("1.29.2", true),
            ("2.23.1", false),
            ("v2.24.5-desktop.1", false),
            ("5.6.1", false),
            ("dev", false),
        ] {
            assert_eq!(
                check_compose_version(version).is_err(),
                is_refused,
                "{version}"
            );
        }
    }

    #[tokio::test]
    async fn a_command_past_its_limit_fails_and_one_within_it_returns_its_result() {
        let hung = within(Duration::from_millis(50), Command::new("sleep").arg("10"))
            .await
            .expect_err("sleep outlives 50 ms");
        assert_eq!(
            hung.to_string(),
            "it didn't end within 50ms, so it was killed"
        );
        let ended = within(Duration::from_secs(10), &mut Command::new("true"))
            .await
            .expect("ends in time")
            .expect("runs");
        assert!(ended.status.success());
    }

    #[test]
    fn only_the_exact_volume_name_counts() {
        let name = "scry_postgres-data";
        for (listing, listed) in [
            ("scry_postgres-data\n", true),
            ("scry_clickhouse-data\nscry_postgres-data\n", true),
            ("scry_postgres-data-old\n", false),
            ("old_scry_postgres-data\n", false),
            ("", false),
        ] {
            assert_eq!(lists_volume(listing, name), listed, "{listing:?}");
        }
    }

    proptest! {
        #[test]
        fn ps_parsers_never_panic(text in any::<String>()) {
            let _ = parse_states(&text);
            let _ = parse_ids(&text);
        }

        #[test]
        fn check_compose_version_never_panics(version in any::<String>()) {
            let _ = check_compose_version(&version);
        }
    }

    #[test]
    fn container_ids_read_from_ps_lines() {
        let (collector, postgres) = ("c".repeat(64), "0".repeat(64));
        let text = format!(
            "collector\t{collector}\npostgres\t{postgres}\nother\t{collector}\nclickhouse\t0f3c\n"
        );
        let id = |text: &str| text.parse::<ContainerId>().expect("a full container id");
        assert_eq!(
            parse_ids(&text),
            [
                (Part::Collector, id(&collector)),
                (Part::Postgres, id(&postgres))
            ]
        );
    }

    #[test]
    fn container_states_read_from_ps_lines() {
        let text = "clickhouse\trunning\tUp 5 minutes (healthy)\npostgres\trunning\tUp 2 seconds (health: starting)\ncollector\trunning\tUp 1 minute\nother\trunning\tUp 1 minute\n";
        assert_eq!(
            parse_states(text),
            [
                (Part::ClickHouse, ContainerState::Running),
                (Part::Postgres, ContainerState::Starting),
                (Part::Collector, ContainerState::Running),
            ]
        );
        assert_eq!(
            parse_states(
                "collector\texited\tExited (0) 3 seconds ago\npostgres\trunning\tUp 3 minutes (unhealthy)\nclickhouse\tcreated\tCreated\n"
            ),
            [
                (Part::Collector, ContainerState::Stopped),
                (Part::Postgres, ContainerState::Unhealthy),
                (Part::ClickHouse, ContainerState::Stopped),
            ]
        );
    }
}
