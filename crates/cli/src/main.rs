//! The `scry` command.

mod backup;
mod config;
mod deletion_list;
mod docker;
mod files;
mod fixture;
mod harnesses;
mod hook;
mod logs;
mod loopback;
mod mcp;
mod open;
mod port_holder;
mod purge;
mod replay;
mod report;
mod restore;
mod secrets;
mod service;
mod site;
mod status;
mod stdin;
mod uncounted;
mod up;
mod upkeep;
mod verify;

use std::ffi::{OsStr, OsString};
use std::fmt::{self, Write as _};
use std::io::{self, BufRead, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::LazyLock;

use anyhow::Context as _;
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use harnesses::Format;
use scry_agent::AgentConfig;
use scry_pipeline::envelope::Build;
use scry_sanitizer::SecretFingerprint;
use scry_schema::{ExtId, SessionId};
use scry_server::{ReplayRequest, SignInKey};
use scry_store::WorktreeSlug;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::util::SubscriberInitExt as _;

use crate::config::{Config, xdg_dir};
use crate::docker::{ComposeLimit, Part};
use crate::secrets::Secrets;
use crate::site::Site;

/// glibc keeps the memory a replay or a backfill freed until the process ends: 450 MiB after a
/// replay of 100,000 lines, against 36 MiB with jemalloc and the settings in
/// `.cargo/config.toml`.
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

/// This binary's build, as `just build-release` sets `SCRY_BUILD`; `None` for any other build.
const BUILD: Option<Build> = match option_env!("SCRY_BUILD") {
    Some(stamp) => Some(Build::new(stamp)),
    None => None,
};

/// What `scry --version` prints after the name: the release, then in brackets the build, since every
/// commit between two releases has the same version.
static VERSION: LazyLock<String> = LazyLock::new(|| {
    let release = env!("CARGO_PKG_VERSION");
    BUILD.map_or_else(
        || release.to_owned(),
        |build| format!("{release} ({})", build.as_str()),
    )
});

/// Observe coding-agent harnesses: capture, store and serve everything they emit.
#[derive(Debug, Parser)]
#[command(name = "scry", version = VERSION.as_str())]
struct Cli {
    /// The config file; default `$XDG_CONFIG_HOME/scry/config.toml`.
    #[arg(long, global = true, env = "SCRY_CONFIG")]
    config: Option<PathBuf>,
    /// Run as this worktree while building scry: its own databases, ports and collector
    /// against the dev stores.
    #[arg(long, global = true, env = "SCRY_WORKTREE", hide = true)]
    worktree: Option<WorktreeSlug>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Estimate costs from local session files at list prices.
    // Keep accepting the global option, but a local report never loads config.
    #[command(next_line_help = true, arg(clap::Arg::new("config").long("config")
        .value_parser(clap::value_parser!(PathBuf)).hide(true)))]
    Report(report::ReportArgs),
    /// Check scry's count against a separate count of the same session files.
    ///
    /// A second reader, which shares no counting code with scry, goes through the Claude Code and
    /// Codex files and compares every call and its tokens. scry's side is the running server's
    /// count, or the one `scry report` makes when no server runs. Claude Code's own total stands
    /// beside both for the sessions whose files hold a whole one.
    ///
    /// Unassigned tokens appear in an agent's running total without a matching call in the files.
    /// For example, the agent may generate a session title without recording that call.
    ///
    /// Both counts read the files scry finds, so one it doesn't look for is missing from both.
    /// The check covers no prices and not which session a copied reply counts for.
    ///
    /// Exits with 3 if any call differs or 0 if none do. Differences in unassigned tokens alone
    /// do not change the exit code. Exit 1 means the check failed to run and 2 means invalid options.
    Verify {
        /// Check the count of `scry report` even while the server runs.
        #[arg(long)]
        files: bool,
        /// Print JSON with every difference, each kind of token, the paths left out and Claude
        /// Code's own total of each session.
        #[arg(long)]
        json: bool,
    },
    /// Start the stores, the collector, the agent and the server on this machine.
    Up,
    /// Stop everything `up` started; data stays unless `--delete-data` is given.
    Down {
        /// Also delete the stores' volumes and the collector's queue; a worktree deletes its
        /// collector's queue and drops its two databases.
        #[arg(long)]
        delete_data: bool,
        /// Delete without asking; required when no terminal can answer.
        #[arg(long, requires = "delete_data")]
        yes: bool,
    },
    /// Back up both stores into a new folder of the state folder's `backups`, after
    /// `scry down`.
    Backup,
    /// Replace both stores' data with a backup's, by its folder's name in `backups`, after
    /// `scry down`.
    ///
    /// It first reads the whole backup and says what the restore does, then asks. What it replaces
    /// is kept until scry has started on the backup.
    Restore(RestoreArgs),
    /// Report each part's health and the free disk space.
    Status {
        /// Print only the server's URL, as `http://127.0.0.1:<port>`, and check nothing.
        // It still loads the whole config as `up` does: `just install` relies on that to refuse a
        // build that can't read the install's config.
        #[arg(long)]
        server_url: bool,
    },
    /// Sign a browser in to the web app: prints a link for this machine and one for each address
    /// Tailscale Serve gives scry, and opens the first when there is a desktop.
    Open {
        /// Print only the sign-in key, for a password manager or a program's
        /// `Authorization: Bearer` header. It never expires.
        #[arg(long)]
        key: bool,
    },
    /// Answer an agent's MCP messages on standard input from the running server; a harness runs
    /// it.
    Mcp,
    /// List each harness scry reads and the settings to add for it; changes nothing.
    Harnesses {
        /// Print the API's JSON, with each file to change and the exact text to add.
        #[arg(long)]
        json: bool,
    },
    /// List what no total counts, with the file, the line and the reason; changes nothing.
    Uncounted {
        /// Print the API's JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show the logs of scry's parts.
    Logs {
        /// One part; every container when left out.
        part: Option<LogPart>,
        /// Keep printing new lines.
        #[arg(long, short)]
        follow: bool,
    },
    /// Run `scry up` in the background as a systemd user service.
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Hand one hook payload on stdin to the agent; a harness's hook runs it. Always exits 0.
    Hook(HookArgs),
    /// Re-normalize one session, one harness's or connector's records, or everything, from raw
    /// after a normalizer fix, in the background while the rest stays live; raw is untouched.
    Replay(ReplayArgs),
    /// Remove a session from everything scry stores, or mask a secret in every log and span, in the
    /// background.
    ///
    /// A secret's copy in a record's resource, such as the process's command line, stays: purging
    /// its session removes it, and nothing removes it from a record of no session, such as a Codex
    /// metric.
    Purge {
        #[command(subcommand)]
        command: purge::PurgeCommand,
    },
    /// Show one session's files with every text, path and name replaced, then ask before saving
    /// them, for a test or a bug report about a session scry miscounts. Times and numbers stay.
    Fixture {
        /// The session's id, as its harness or scry's web app shows it.
        session: String,
        /// The new folder to save the files in.
        #[arg(long, default_value = "scry-fixture")]
        folder: PathBuf,
    },
    /// Print the secret fingerprint of a value piped to standard input, the SHA-256 of its bytes,
    /// for `agent.ignored_secrets` in `config.toml`, which stops the agent tagging that value.
    Fingerprint,
}

/// `scry restore`'s arguments: a backup, or the way back from the last one.
#[derive(Debug, Parser)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a flag, and clap refuses the pairs that exclude each other"
)]
struct RestoreArgs {
    /// The backup's folder name, such as `20261109030836` or `20261109030836-pre-migration`.
    #[arg(required_unless_present = "undo")]
    name: Option<backup::BackupName>,
    /// Restore without asking, as a script must where the install holds data.
    #[arg(long)]
    yes: bool,
    /// Check the backup and say what a restore would do, and change nothing; scry may run.
    #[arg(long, conflicts_with = "yes")]
    dry_run: bool,
    /// Print the dry run as JSON.
    #[arg(long, requires = "dry_run")]
    json: bool,
    /// Put back what the last restore replaced, which is kept until scry has started since.
    #[arg(long, conflicts_with_all = ["name", "yes", "dry_run"])]
    undo: bool,
}

/// `scry replay`'s arguments: what to re-normalize.
#[derive(Debug, Parser)]
#[group(required = true, multiple = false)]
struct ReplayArgs {
    /// The session to re-normalize, by the id the web app and the API show.
    #[arg(long, value_name = "ID")]
    session: Option<SessionId>,
    /// Re-normalize every record of one harness or connector, such as `claude-code` or `scry`.
    #[arg(long, value_name = "NAME")]
    owner: Option<ExtId>,
    /// Re-normalize every record of every harness and connector.
    #[arg(long)]
    all: bool,
}

impl ReplayArgs {
    /// The request these arguments ask for; the group makes exactly one of them set.
    fn request(&self) -> ReplayRequest {
        match (self.session, &self.owner) {
            (Some(session_id), _) => ReplayRequest::Session { session_id },
            (None, Some(owner)) => ReplayRequest::Owner {
                owner: owner.clone(),
            },
            (None, None) => ReplayRequest::All {},
        }
    }
}

/// `scry hook`'s arguments, which also parse alone when the global options don't.
#[derive(Debug, Parser)]
struct HookArgs {
    /// The harness whose hook runs it, such as `claude-code`.
    kind: OsString,
    /// The agent's hook receiver port on 127.0.0.1; a worktree's telemetry plan names its own.
    #[arg(long, default_value_t = AgentConfig::default().hook_port)]
    port: u16,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum LogPart {
    Clickhouse,
    Postgres,
    Collector,
    /// The `scry` process itself, as the systemd user service runs it.
    Scry,
}

#[derive(Debug, Subcommand)]
enum ServiceAction {
    /// Write, enable and start the unit.
    Install,
    /// Stop, disable and remove the unit.
    Uninstall,
}

fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| logs::default_filter());
    logs::subscriber(filter, std::io::stderr).init();
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            // Clap ends a failed parse with exit code 2, which blocks the harness, so a hook whose
            // global options or environment (a bad `SCRY_WORKTREE`) don't parse still runs, and a
            // hook whose own arguments don't parse exits 0 without running.
            if error.use_stderr()
                && let Some(parsed) = hook_args(std::env::args_os().skip(1))
            {
                return parsed.map_or(ExitCode::SUCCESS, |HookArgs { kind, port }| {
                    run_hook(&kind, port)
                });
            }
            error.exit()
        }
    };
    if let Command::Report(args) = &cli.command
        && let Err(error) = args.set_zone()
    {
        eprint(format_args!("scry: {error:#}"));
        return ExitCode::FAILURE;
    }
    // Before the runtime's threads start, since taking them changes the environment.
    let kept = up::kept_listeners();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprint(format_args!(
                "scry: cannot start the async runtime: {error}"
            ));
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(cli, kept)) {
        Ok(code) => code,
        Err(error) => {
            eprint(format_args!("scry: {error:#}"));
            ExitCode::FAILURE
        }
    }
}

/// Runs `scry hook` for `kind` on `port`, spooling into scry's state folder when the state home
/// is known.
fn run_hook(kind: &OsStr, port: u16) -> ExitCode {
    let state_dir = state_home().ok().map(|home| scry_state_dir(&home));
    hook::hook(kind, port, state_dir.as_deref())
}

/// The XDG state home, which holds scry's state folder.
fn state_home() -> anyhow::Result<PathBuf> {
    xdg_dir("XDG_STATE_HOME", ".local/state")
}

/// scry's state folder in `state_home`, which holds every site's state and the agents' spools.
fn scry_state_dir(state_home: &Path) -> PathBuf {
    state_home.join("scry")
}

fn load_config(
    config: Option<PathBuf>,
    config_home: &Path,
) -> anyhow::Result<(Config, Option<PathBuf>)> {
    // Absolute, so the systemd unit can carry it.
    let config_file = config
        .map(|path| {
            std::path::absolute(&path).with_context(|| format!("cannot resolve {}", path.display()))
        })
        .transpose()?;
    let loaded = match &config_file {
        Some(path) => Config::load(path)?,
        None => Config::load_or_default(&config_home.join("scry/config.toml"))?,
    };
    Ok((loaded, config_file))
}

/// Runs `cli`'s command; `up` serves on the listeners systemd `kept`.
async fn run(cli: Cli, kept: Vec<up::KeptListener>) -> anyhow::Result<ExitCode> {
    let Cli {
        config,
        worktree,
        command,
    } = cli;
    // A hook reads no config and never fails, so a broken install can't block the harness.
    if let Command::Hook(HookArgs { kind, port }) = &command {
        return Ok(run_hook(kind, *port));
    }
    let state_home = state_home()?;
    if let Command::Report(args) = command {
        return args.run(worktree, scry_state_dir(&state_home)).await;
    }
    if let Command::Verify { files: true, json } = command {
        let site = Site::new(worktree, Config::default(), scry_state_dir(&state_home));
        return verify::run(&site, true, json).await;
    }
    let config_home = xdg_dir("XDG_CONFIG_HOME", ".config")?;
    let (loaded, config_file) = load_config(config, &config_home)?;
    let site = Site::new(worktree, loaded, scry_state_dir(&state_home));
    let port = site.config().server.port;
    let sign_in_key = || {
        Secrets::read(&site.secrets_path())
            .map(|secrets| secrets.sign_in_key())
            .context("cannot read the sign-in key, which `scry up` writes when it starts")
    };
    match command {
        Command::Verify { files, json } => return verify::run(&site, files, json).await,
        Command::Up => up::up(&site, kept).await?,
        Command::Down { delete_data, yes } => {
            let stdin = io::stdin();
            confirm_down(&site, delete_data, yes, &stdin, stdin.lock())?;
            up::down(&site, delete_data).await?;
        }
        Command::Backup => {
            let folder = backup::backup(&site).await?;
            print(format_args!("{}\n", folder.display()));
        }
        Command::Restore(args) => restore(&site, args).await?,
        Command::Status { server_url: true } => print(format_args!("http://127.0.0.1:{port}\n")),
        Command::Status { server_url: false } => {
            let report = status::report(&site).await;
            print(&report);
            if !report.is_healthy() {
                if deletion_list::needs_confirmation(&site)? {
                    print(format_args!(
                        "deletions   scry stays closed: it can't tell which sessions were deleted. If \
                         you have a newer list, copy its deleted-sessions.jsonl and \
                         deleted-sessions.sha256 to {}. Then run `scry purge confirm-list`, which says \
                         what it does and asks, and start scry again.\n",
                        site.run_dir().display()
                    ));
                }
                return Ok(ExitCode::FAILURE);
            }
        }
        Command::Open { key: true } => print(format_args!("{}\n", sign_in_key()?.expose())),
        Command::Open { key: false } => {
            open::open(port, &sign_in_key()?).await?;
        }
        Command::Mcp => {
            mcp::mcp(
                port,
                sign_in_key()?,
                tokio::io::stdin(),
                tokio::io::stdout(),
            )
            .await?;
        }
        Command::Harnesses { json } => {
            harnesses::harnesses(port, &sign_in_key()?, Format::of(json)).await?;
        }
        Command::Uncounted { json } => {
            uncounted::uncounted(port, &sign_in_key()?, Format::of(json)).await?;
        }
        Command::Logs { part, follow } => logs(&site, part, follow).await?,
        Command::Service { action } => {
            anyhow::ensure!(
                site.worktree().is_none(),
                "a worktree never installs the service"
            );
            manage_service(action, &state_home, &config_home, config_file.as_deref()).await?;
        }
        Command::Hook(_) | Command::Report(_) => unreachable!("handled before the config is read"),
        Command::Replay(args) => {
            let admin_port = site.config().server.admin_port;
            replay::replay(admin_port, &sign_in_key()?, &args.request()).await?;
        }
        Command::Purge { command } => purge(&site, port, command, sign_in_key).await?,
        Command::Fixture { session, folder } => fixture::fixture(&site, &session, &folder)?,
        Command::Fingerprint => {
            print(format_args!(
                "{}\n",
                read_fingerprint(stdin::Input::new(io::stdin()))?
            ));
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Runs `scry service`'s `action`: installing gives the unit the folders and the config file this
/// command ran with.
async fn manage_service(
    action: ServiceAction,
    state_home: &Path,
    config_home: &Path,
    config_file: Option<&Path>,
) -> anyhow::Result<()> {
    let units = service::find_unit_dir().await?;
    match action {
        ServiceAction::Install => {
            let env = service::environment(state_home, config_home, config_file, |key| {
                std::env::var_os(key)
            });
            service::install(&units, &env).await?;
            print(service::boot_note(service::is_lingering().await));
            print(
                "Once `scry status` finds every part healthy, `scry open` prints the link to the \
                 web app. If a part stays down, `scry logs scry` says why.\nA service that was \
                 already running keeps its old settings until `systemctl --user restart scry`.\n",
            );
        }
        ServiceAction::Uninstall => service::uninstall(&units).await?,
    }
    Ok(())
}

/// Runs `scry purge`'s `command`: a purge on the server whose API listens on `port`, which takes the
/// key `sign_in_key` reads, or a change to the list of deleted sessions, which needs no server.
async fn purge(
    site: &Site,
    port: u16,
    command: purge::PurgeCommand,
    sign_in_key: impl FnOnce() -> anyhow::Result<SignInKey> + Send,
) -> anyhow::Result<()> {
    match command {
        purge::PurgeCommand::Start(request) => {
            let input = stdin::Input::new(io::stdin());
            purge::purge(port, &sign_in_key()?, &request, input).await?;
            print(purge::what_stays(&request, &backup::asked_folders(site)?));
        }
        purge::PurgeCommand::TakeBack { session } => {
            purge::take_back(site, session).await?;
            print(
                "scry records the session again. The next start reads every session file again, so what \
                 its agent still holds of it comes back; start scry with `scry up` or its service.\n",
            );
        }
        purge::PurgeCommand::ConfirmList { yes } => {
            // A concurrent restore must never inherit an answer about different stores.
            let _lock = up::DownLock::take(site).await?;
            deletion_list::confirm(site, |effect| {
                let stdin = io::stdin();
                if !yes && stdin.is_terminal() {
                    return stdin::confirm(
                        effect,
                        ["go on with it", "confirmed"],
                        stdin.lock(),
                        io::stderr(),
                    );
                }
                print(effect);
                anyhow::ensure!(
                    yes,
                    "nothing confirmed: pass `--yes` without a terminal to ask on"
                );
                Ok(())
            })?;
            print(
                "confirmed for the list as it is now; start scry with `scry up` or its service\n",
            );
        }
    }
    Ok(())
}

/// Runs `scry restore` as `args` ask. Without a terminal to answer on it replaces stores only with
/// `--yes`: what it replaces is gone once scry has started on the backup.
async fn restore(site: &Site, args: RestoreArgs) -> anyhow::Result<()> {
    let RestoreArgs {
        name,
        yes,
        dry_run,
        json,
        undo: _,
    } = args;
    let Some(name) = name else {
        restore::undo(site).await?;
        print(
            "put back what the restore replaced; start scry again with `scry up` or its service\n",
        );
        return Ok(());
    };
    if dry_run {
        let plan = restore::RestorePlan::check(site, name).await?;
        if json {
            print(format_args!("{}\n", serde_json::to_string_pretty(&plan)?));
        } else {
            print(plan);
        }
        return Ok(());
    }
    restore::restore(site, name, |plan| {
        let stdin = io::stdin();
        if !yes && stdin.is_terminal() {
            return restore::confirm(plan, stdin.lock(), io::stderr());
        }
        print(plan);
        anyhow::ensure!(
            yes || !plan.replaces_stores,
            "nothing restored: pass `--yes` to replace what scry holds now without a terminal to \
             ask on"
        );
        Ok(())
    })
    .await?;
    print("restored; start scry again with `scry up` or its service\n");
    Ok(())
}

/// Stands between `scry down --delete-data` and the deletion: `--yes` skips the question, no
/// terminal to answer on is a refusal, and otherwise only a typed `yes` goes on.
fn confirm_down(
    site: &Site,
    delete_data: bool,
    yes: bool,
    stdin: &impl IsTerminal,
    input: impl BufRead,
) -> anyhow::Result<()> {
    if !delete_data || yes {
        return Ok(());
    }
    anyhow::ensure!(
        stdin.is_terminal(),
        "`scry down --delete-data` deletes {}: pass `--yes` to confirm without a terminal",
        up::DeletedData(site)
    );
    up::confirm_delete_data(site, input, io::stderr())
}

async fn logs(site: &Site, part: Option<LogPart>, follow: bool) -> anyhow::Result<()> {
    let follow = if follow { &["--follow"][..] } else { &[] };
    let container = match part {
        Some(LogPart::Scry) => {
            let status = tokio::process::Command::new("journalctl")
                .args(["--user", "--unit", "scry.service"])
                .args(follow)
                .status()
                .await?;
            anyhow::ensure!(status.success(), "journalctl failed ({status})");
            return Ok(());
        }
        Some(LogPart::Clickhouse) => Some(Part::ClickHouse),
        Some(LogPart::Postgres) => Some(Part::Postgres),
        Some(LogPart::Collector) => Some(Part::Collector),
        None => None,
    };
    let compose = match container {
        Some(Part::ClickHouse | Part::Postgres) => site.stores(),
        Some(Part::Collector) | None => site.collector(),
    };
    let mut args = vec!["--profile", "collector", "logs"];
    args.extend(follow);
    args.extend(container.map(Part::service));
    compose
        .run_without_secrets(&args, Stdio::inherit(), ComposeLimit::Unbounded)
        .await
}

/// `scry hook`'s own arguments, parsed without the global options wherever they appear, when
/// the command line runs `scry hook` (the first argument that is neither a global option nor
/// its value); `Some(Err)` when they don't parse, and `None` for any other command.
fn hook_args(args: impl IntoIterator<Item = OsString>) -> Option<Result<HookArgs, clap::Error>> {
    let valued: Vec<String> = Cli::command()
        .get_arguments()
        .filter(|option| option.is_global_set() && option.get_action().takes_values())
        .filter_map(|option| Some(format!("--{}", option.get_long()?)))
        .collect();
    // `hook` and its own arguments, once `hook` is found.
    let mut hook_argv: Option<Vec<OsString>> = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let text = arg.to_str().unwrap_or_default();
        let global = valued.iter().find(|option| {
            text.strip_prefix(option.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
        });
        if let Some(option) = global {
            if text == option {
                args.next();
            }
        } else if let Some(argv) = &mut hook_argv {
            argv.push(arg);
        } else if !text.starts_with('-') {
            if arg != "hook" {
                return None;
            }
            hook_argv = Some(vec![arg]);
        }
    }
    hook_argv.map(HookArgs::try_parse_from)
}

/// How to pipe a value to `scry fingerprint`, which starts each refusal to read it.
const PIPE_THE_VALUE: &str = "pipe the value to standard input, such as \
     `read -rs value; printf %s \"$value\" | scry fingerprint` in bash or zsh (one line only: a \
     transcript escapes line breaks, so a longer value's fingerprint wouldn't match)";

/// Reads the value piped on `input` and returns its secret fingerprint, for `scry fingerprint`.
fn read_fingerprint(input: stdin::Input<impl io::Read>) -> anyhow::Result<SecretFingerprint> {
    let value = stdin::read_value(input, PIPE_THE_VALUE)?;
    Ok(SecretFingerprint::of(value.as_bytes()))
}

/// Escape control characters in names and paths before printing them to a terminal.
struct Printable<'a>(&'a str);

impl fmt::Display for Printable<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in self.0.chars() {
            if c.is_control() {
                write!(f, "{}", c.escape_default())?;
            } else {
                f.write_char(c)?;
            }
        }
        Ok(())
    }
}

#[expect(clippy::print_stdout, reason = "the command's output")]
fn print(text: impl fmt::Display) {
    print!("{text}");
}

#[expect(clippy::print_stderr, reason = "the command reports to its user")]
fn eprint(text: impl fmt::Display) {
    eprintln!("{text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_plugins_run_scry_mcp() {
        for manifest in [
            include_str!("../../../plugins/.mcp.json"),
            include_str!("../../../plugins/.codex-plugin/plugin.json"),
        ] {
            let manifest: serde_json::Value = serde_json::from_str(manifest).expect("parses");
            let server = &manifest["mcpServers"]["scry"];
            let command = [&server["command"], &server["args"][0]].map(|word| word.as_str());
            let command = command.map(|word| word.expect("a word"));
            let cli = Cli::try_parse_from(command).expect("the plugin's command parses");
            assert!(matches!(cli.command, Command::Mcp), "{command:?}");
        }
    }

    #[test]
    fn a_fingerprint_is_of_the_piped_value_and_a_terminal_is_refused_with_how_to_pipe_it() {
        let piped = read_fingerprint(stdin::Input::Piped(&b"not a secret\n"[..])).ok();
        assert_eq!(piped, Some(SecretFingerprint::of(b"not a secret")));
        let error = read_fingerprint(stdin::Input::<&[u8]>::Terminal)
            .expect_err("a terminal is refused")
            .to_string();
        assert!(error.starts_with(PIPE_THE_VALUE), "{error}");
        assert!(error.contains("| scry fingerprint"), "{error}");
    }

    #[test]
    fn a_hook_parses_its_own_arguments_apart_from_the_global_options() {
        let after = |args: &[&str]| {
            hook_args(args.iter().map(OsString::from))
                .map(|parsed| parsed.ok().map(|hook| (hook.kind, hook.port)))
        };
        let hook = |kind: &str, port| Some(Some((OsString::from(kind), port)));
        assert_eq!(after(&["hook", "claude-code"]), hook("claude-code", 4319));
        assert_eq!(
            after(&["--worktree", "x", "hook", "codex"]),
            hook("codex", 4319)
        );
        assert_eq!(
            after(&["--config=hook", "hook", "codex"]),
            hook("codex", 4319)
        );
        assert_eq!(
            after(&["hook", "codex", "--config", "/c.toml", "--port", "20006"]),
            hook("codex", 20006)
        );
        assert_eq!(
            after(&["hook", "--worktree=Bad_Slug", "codex", "--port=20006"]),
            hook("codex", 20006)
        );
        assert_eq!(after(&["hook"]), Some(None));
        assert_eq!(after(&["hook", "codex", "--port", "70000"]), Some(None));
        assert_eq!(after(&["status", "hook"]), None);
        assert_eq!(after(&["--config", "hook", "up", "--invalid"]), None);
        assert_eq!(after(&[]), None);
    }

    #[test]
    fn a_hooks_port_comes_from_its_flag_or_else_the_agents_default() {
        let port = |args: &[&str]| match Cli::try_parse_from(args).expect("parses").command {
            Command::Hook(hook) => Some(hook.port),
            _ => None,
        };
        assert_eq!(
            port(&["scry", "hook", "claude-code", "--port", "20006"]),
            Some(20006)
        );
        assert_eq!(port(&["scry", "hook", "codex"]), Some(4319));
    }

    #[test]
    fn replay_asks_for_one_session_one_owner_or_everything_and_never_two() {
        let request = |args: &[&str]| match Cli::try_parse_from(args).map(|cli| cli.command) {
            Ok(Command::Replay(replay)) => Some(replay.request()),
            Ok(_) | Err(_) => None,
        };
        let session = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            request(&["scry", "replay", "--session", session]),
            Some(ReplayRequest::Session {
                session_id: session.parse().expect("a valid id"),
            })
        );
        assert_eq!(
            request(&["scry", "replay", "--owner", "scry"]),
            Some(ReplayRequest::Owner {
                owner: "scry".parse().expect("a valid id"),
            })
        );
        assert_eq!(
            request(&["scry", "replay", "--all"]),
            Some(ReplayRequest::All {})
        );
        for refused in [
            &["scry", "replay"][..],
            &["scry", "replay", "--all", "--session", session],
            &["scry", "replay", "--all", "--owner", "scry"],
            &["scry", "replay", "--session", "not hex"],
            &["scry", "replay", "--owner", "Not An Id"],
        ] {
            assert_eq!(request(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn command_tree_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn without_a_terminal_delete_data_refuses_unless_yes_is_given() {
        let site = Site::new(None, Config::default(), PathBuf::from("/state/scry"));
        let not_a_terminal = tempfile::tempfile().expect("a temporary file");
        let confirm =
            |delete_data, yes| confirm_down(&site, delete_data, yes, &not_a_terminal, &b""[..]);
        let error = confirm(true, false).expect_err("refuses without a terminal");
        assert_eq!(
            error.to_string(),
            "`scry down --delete-data` deletes the store volumes scry_clickhouse-data, with the \
             snapshots taken before migrating, and scry_postgres-data, the collector queue \
             volume scry_collector-queue, the agent's state folder /state/scry/agent, and its \
             spool /state/scry/spool/4319: pass `--yes` to confirm without a terminal"
        );
        confirm(true, true).expect("`--yes` skips the question");
        confirm(false, false).expect("a down that keeps the data asks nothing");
    }
}
