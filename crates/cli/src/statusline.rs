//! `scry statusline`: one line with the agents that wait for a person, today's cost and the quota
//! left, for a status line, a shell prompt or a system's bar. Whatever the server does, a line
//! comes within [`DEADLINE`] and no error is printed, so it never holds a prompt up. Only a command
//! the person adds with `--after` can take longer.

mod settings;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, IsTerminal as _, Read as _, Write as _};
use std::path::Path;
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use chrono::{DateTime, Local, NaiveTime, TimeDelta, TimeZone, Utc};
use clap::{Args, Subcommand, ValueEnum};
use scry_harness_claude_code::status_line::settings::{MANAGED_DIR, command, settings_file};
use scry_harness_claude_code::status_line::{StatusLine, Window, account};
use scry_schema::{HarnessKind, NativeId, QuotaWindow, SessionId};
use scry_server::SignInKey;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::watch;

use crate::config::home_dir;
use crate::hook;
use crate::loopback::{self, Unread};
use crate::print;
use crate::secrets::Secrets;
use crate::site::Site;
use crate::states::{Printed, Session, agent_name};
use crate::terminal::{Failure, Next, Printable};
use crate::up::roots;

/// How long the command may look before it prints what it has.
const DEADLINE: Duration = Duration::from_millis(35);

/// The age past which a quota reading says how old it is.
const OLD_AFTER: TimeDelta = TimeDelta::minutes(10);

/// The used share from which a window says when it resets, as the web app's meters turn.
const NEARLY_USED_PERCENT: f64 = 90.0;

/// How far two readings of one period's reset lie apart at most.
const RESET_JITTER: TimeDelta = TimeDelta::minutes(1);

const WRITES: &str = "writing to a String cannot fail";

/// How `--help` explains the line.
pub(crate) const HELP: &str = "\
Width defaults to 80 columns (60 for Waybar and SwiftBar). Set COLUMNS to override it.
≈ marks estimated cost at list prices. Quota readings show their age after 10 minutes.

  Claude Code  scry statusline install
  tmux         set -g status-right-length 80 ; set -g status-right '#(scry statusline)'
  a prompt     PS1='$(scry statusline)\\n\\$ '
  Waybar       \"custom/scry\": {\"exec\": \"scry statusline --format waybar\", \"return-type\": \"json\", \"interval\": 5}
  SwiftBar     a script named scry.5s.sh that runs `scry statusline --format swiftbar`

Exit codes with --exit-code:
  0  nobody waits
  1  an agent waits for you
  3  scry can't tell, including when it can't see approvals";

/// `scry statusline`'s arguments.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct StatuslineArgs {
    #[command(subcommand)]
    action: Option<StatuslineAction>,
    /// Output format.
    #[arg(long, value_enum, default_value_t = Shape::Plain)]
    format: Shape,
    /// Print waiting sessions, today's cost and quota per login as JSON.
    #[arg(long, conflicts_with = "format")]
    json: bool,
    /// Exit with 1 when an agent waits for you.
    #[arg(long)]
    exit_code: bool,
    /// Run COMMAND alongside scry with the same input. Wait for it and print its output first.
    #[arg(long, value_name = "COMMAND")]
    after: Option<String>,
}

#[derive(Clone, Copy, Debug, Subcommand)]
pub(crate) enum StatuslineAction {
    /// Add scry below your Claude Code status line and back up your settings.
    ///
    /// Both commands run together at your current interval (10 seconds for a new line).
    /// Older backups get a number, starting with `settings.json.before-scry-1`.
    ///
    /// scry checks this project's settings and managed files for overrides. It can't check
    /// `claude --settings` or device management.
    Install,
    /// Remove scry from your Claude Code status line.
    Uninstall,
}

/// What reads the line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum Shape {
    /// One line of text, for tmux or a shell prompt.
    Plain,
    /// Claude Code status line. Records quota from standard input.
    ClaudeCode,
    /// Waybar's JSON.
    Waybar,
    /// Status line and menu for `SwiftBar` or xbar.
    Swiftbar,
}

impl Shape {
    /// The columns of the line: those of the terminal `columns` names, else the shape's own.
    fn width(self, columns: Option<usize>) -> usize {
        match (self, columns) {
            // Claude Code keeps a margin of its own.
            (Self::ClaudeCode, Some(columns)) => columns.saturating_sub(4),
            (_, Some(columns)) => columns,
            (Self::Plain | Self::ClaudeCode, None) => 80,
            (Self::Waybar | Self::Swiftbar, None) => 60,
        }
    }
}

/// Runs what `args` ask for on `site`, whose config is `config_file` when it isn't the default.
pub(crate) async fn statusline(
    args: StatuslineArgs,
    site: anyhow::Result<Site>,
    config_file: Option<&Path>,
) -> anyhow::Result<ExitCode> {
    let Some(action) = args.action else {
        return Ok(print_line(args, site.ok().as_ref()).await);
    };
    let site = site?;
    anyhow::ensure!(
        site.worktree().is_none(),
        Failure::new(
            "a worktree never changes Claude Code's settings",
            Next::run(crate::ON_THE_INSTALL, "scry statusline --help", "")
        )
    );
    let file = settings_file(&roots(&site)?);
    let told = match action {
        StatuslineAction::Install => {
            let scry = std::env::current_exe().context("cannot find the scry binary")?;
            let folder = std::env::current_dir().context("cannot find the current folder")?;
            let told = settings::install(&file, &command(&scry, config_file))?;
            let home = home_dir()?;
            told + &settings::overrides(&file, &folder, &home, Path::new(MANAGED_DIR))
        }
        StatuslineAction::Uninstall => settings::uninstall(&file)?,
    };
    print(told)?;
    Ok(ExitCode::SUCCESS)
}

/// Prints the line from the server of `site`, `None` when its config doesn't load.
async fn print_line(args: StatuslineArgs, site: Option<&Site>) -> ExitCode {
    #[expect(
        clippy::disallowed_methods,
        reason = "the line is as of now, in the person's zone, by a deadline of wall time"
    )]
    let (started, now) = (Instant::now(), Local::now());
    let deadline = started + DEADLINE;
    let input = if args.format == Shape::ClaudeCode || args.after.is_some() {
        read_input()
    } else {
        watch::channel(Some(Vec::new())).1
    };
    // A reader that is gone, such as a cancelled status line, is no error.
    let show = |text: &str| {
        let mut stdout = io::stdout();
        let _ = writeln!(stdout, "{text}").and_then(|()| stdout.flush());
    };
    let own = async {
        if let Some(own) = own_line(args.after.as_deref(), input.clone()).await {
            show(&own);
        }
    };
    let ((), status) = tokio::join!(own, async {
        let mut status = Status::read(site, now, deadline).await;
        let mut input = input.clone();
        if args.format == Shape::ClaudeCode
            && let Some(site) = site
            && let Ok(input) = tokio::time::timeout_at(deadline.into(), whole(&mut input)).await
            && let Some(news) = take_handed(site, &mut status, &input)
        {
            let port = site.config().agent.hook_port;
            let _ = tokio::time::timeout_at(deadline.into(), send_news(port, &news)).await;
        }
        status
    });

    let text = if args.json {
        status.json()
    } else {
        let columns = std::env::var("COLUMNS").ok().and_then(|n| n.parse().ok());
        let width = args.format.width(columns);
        match args.format {
            Shape::Plain | Shape::ClaudeCode => status.line(width),
            Shape::Waybar => status.waybar(width),
            Shape::Swiftbar => status.swiftbar(width, site.map(|site| site.config().server.port)),
        }
    };
    show(&text);
    if args.exit_code {
        status.exit_code().into()
    } else {
        ExitCode::SUCCESS
    }
}

/// Send only new readings. Unlike a harness hook, a status line repeats its figures, so a
/// reading the agent cannot take by the deadline need not wait in the spool.
async fn send_news(port: u16, news: &[u8]) {
    let (id, received) = hook::stamp();
    let mut request = format!(
        "POST /v1/hooks/claude-code HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\nscry-hook-id: {id}\r\n\
         scry-received-at: {received}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        news.len(),
    )
    .into_bytes();
    request.extend_from_slice(news);
    // Retry a lost answer with the same id. Any reply ends the hand-off.
    for _ in 0..3 {
        match loopback::exchange(port, &request).await {
            Ok(answer) if !answer.is_empty() => break,
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => break,
            _ => {}
        }
    }
}

/// What Claude Code hands on standard input, once it has ended; empty when a person runs the
/// command by hand. A thread of its own reads it, which the process doesn't wait for.
fn read_input() -> watch::Receiver<Option<Vec<u8>>> {
    let (sender, input) = watch::channel(None);
    std::thread::spawn(move || {
        let mut input = Vec::new();
        if !io::stdin().is_terminal() {
            // What can't be read is empty, as an input that isn't there.
            let _ = io::stdin().read_to_end(&mut input);
        }
        sender.send_replace(Some(input));
    });
    input
}

/// The whole `input`, when it has ended.
async fn whole(input: &mut watch::Receiver<Option<Vec<u8>>>) -> Vec<u8> {
    let input = input.wait_for(Option::is_some).await;
    input
        .ok()
        .and_then(|input| input.clone())
        .unwrap_or_default()
}

/// What the person's own status line `command` prints for `input`, without its last line's end. As
/// in Claude Code, a command that fails prints nothing, and it takes the time it takes.
async fn own_line(
    command: Option<&str>,
    mut input: watch::Receiver<Option<Vec<u8>>>,
) -> Option<String> {
    let mut child = tokio::process::Command::new("sh")
        .args(["-c", command?])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let write = async move {
        // A command that reads no input closes it.
        let _ = stdin.write_all(&whole(&mut input).await).await;
        drop(stdin);
        std::future::pending::<()>().await;
    };
    // A command that reads no input ends before one that stays open.
    let output = tokio::select! {
        output = child.wait_with_output() => output,
        () = write => return None,
    };
    let output = output.ok().filter(|output| output.status.success())?;
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim_end_matches('\n');
    (!text.is_empty()).then(|| text.to_owned())
}

/// Adds the quota Claude Code handed on `input` to `status`, and returns the record to store when
/// any of it is news.
fn take_handed(site: &Site, status: &mut Status<Local>, input: &[u8]) -> Option<Vec<u8>> {
    let mut handed = StatusLine::parse(input)?;
    let windows = handed.windows();
    let quota = status.answer.quota.as_mut()?;
    let account = account(&roots(site).ok()?)?;
    let now = status.now.with_timezone(&Utc);
    let news = take_news(quota, &windows, &account, now);
    if news.is_empty() {
        return None;
    }
    handed.retain_windows(&news);
    Some(handed.record(Some(account)))
}

/// Puts each of `handed`, `account`'s windows as Claude Code knows them, that is newer than its
/// reading in `quota` in its place and returns their names. The input carries no time and an idle
/// session repeats its last figures, but within one period a window's share only rises, so a
/// higher share or a later reset is news and anything else is not. It names no account either: after
/// a new login an idle session still has the old login's figures, which are no news of the new one.
/// Two logins whose windows reset in the same minute read alike, so a share below the old login's is
/// left to the readings that name their account.
fn take_news(
    quota: &mut Vec<Reading>,
    handed: &[Window],
    account: &NativeId,
    now: DateTime<Utc>,
) -> Vec<QuotaWindow> {
    let mut news = Vec::new();
    for window in handed.iter().filter(|window| window.resets_at > now) {
        let used = f64::from(window.used_percent);
        let is_old_logins = quota.iter().any(|reading| {
            let apart = |at: DateTime<Utc>| (window.resets_at - at).abs();
            reading.harness == HarnessKind::ClaudeCode
                && reading.account.as_deref() != Some(account.as_str())
                && reading.window == window.name
                && reading
                    .resets_at
                    .is_some_and(|at| apart(at) <= RESET_JITTER)
                && reading.used_percent.is_some_and(|known| used <= known)
        });
        if is_old_logins {
            continue;
        }
        let known = quota.iter().position(|reading| {
            reading.harness == HarnessKind::ClaudeCode
                && reading.account.as_deref() == Some(account.as_str())
                && reading.window == window.name
        });
        let is_news = known.is_none_or(|known| {
            let known = &quota[known];
            known.resets_at.is_none_or(|resets_at| {
                let later = window.resets_at - resets_at;
                later > RESET_JITTER
                    || later >= -RESET_JITTER && known.used_percent.is_none_or(|known| used > known)
            })
        });
        if !is_news {
            continue;
        }
        news.push(window.name.clone());
        let email = known.and_then(|known| quota.remove(known).email);
        quota.push(Reading {
            harness: HarnessKind::ClaudeCode,
            account: Some(account.to_string()),
            email,
            window: window.name.clone(),
            used_percent: Some(used),
            resets_at: Some(window.resets_at),
            fetched_at: now,
        });
    }
    news
}

/// What `GET /status-line` answers with; a part the server doesn't know yet is `None`.
#[derive(Default, Deserialize)]
struct Answer {
    /// The sessions that wait for a person.
    waiting: Option<BTreeMap<SessionId, Session>>,
    /// The working sessions whose approval prompts nothing reports.
    unseen_approvals: usize,
    today: Option<Today>,
    quota: Option<Vec<Reading>>,
}

/// One window's latest reading.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
struct Reading {
    harness: HarnessKind,
    account: Option<String>,
    email: Option<String>,
    window: QuotaWindow,
    used_percent: Option<f64>,
    resets_at: Option<DateTime<Utc>>,
    fetched_at: DateTime<Utc>,
}

/// Today's cost in US dollars.
#[derive(Debug, Deserialize, Serialize)]
struct Today {
    /// `None` when no call of today has a price.
    cost_usd: Option<Box<str>>,
    billing: Billing,
    is_incomplete: bool,
}

/// The cost by how it is paid.
#[derive(Debug, Deserialize, Serialize)]
struct Billing {
    metered: Box<str>,
    overflow: Box<str>,
    included: Box<str>,
    unknown: Box<str>,
}

/// What the server knew by the deadline.
struct Status<Z: TimeZone> {
    answer: Answer,
    /// Why nothing is known.
    outage: Option<Unread>,
    now: DateTime<Z>,
}

/// How much a part says.
#[derive(Clone, Copy)]
enum Detail {
    Full,
    Short,
}

/// Which quota windows are named.
#[derive(Clone, Copy)]
enum Windows {
    Every,
    /// The one with the least left of each login.
    Tightest,
    /// The one with the least left of all.
    TightestOfAll,
}

impl Status<Local> {
    async fn read(site: Option<&Site>, now: DateTime<Local>, deadline: Instant) -> Self {
        // `scry up` writes the key when it first starts.
        let Some((port, key)) = site.and_then(|site| {
            let secrets = Secrets::read(&site.secrets_path()).ok()?;
            Some((site.config().server.port, secrets.sign_in_key()))
        }) else {
            return Self::new(Err(Unread::Down), now);
        };
        Self::fetch(port, &key, now, deadline).await
    }
}

/// When the day of `now` began where the person is.
fn day_start<Z: TimeZone>(now: &DateTime<Z>) -> DateTime<Utc> {
    // Where the clocks skip midnight, the day starts at 1:00.
    let start = [0, 1].into_iter().find_map(|hour| {
        let time = NaiveTime::from_hms_opt(hour, 0, 0)?;
        now.with_time(time).earliest()
    });
    start.unwrap_or_else(|| now.clone()).with_timezone(&Utc)
}

impl<Z: TimeZone<Offset: std::fmt::Display>> Status<Z> {
    async fn fetch(port: u16, key: &SignInKey, now: DateTime<Z>, deadline: Instant) -> Self {
        let from = day_start(&now).format("%FT%TZ");
        let path = format!("/api/v0/status-line?from={from}");
        let read = loopback::read::<Answer>(port, &path, key);
        let answer = tokio::time::timeout_at(deadline.into(), read).await;
        Self::new(answer.unwrap_or(Err(Unread::NotReady)), now)
    }

    fn new(answer: Result<Answer, Unread>, now: DateTime<Z>) -> Self {
        let mut outage = answer.as_ref().err().copied();
        let mut answer = answer.unwrap_or_default();
        if answer.waiting.is_none() && answer.today.is_none() && answer.quota.is_none() {
            outage.get_or_insert(Unread::NotReady);
        }
        if let Some(quota) = &mut answer.quota {
            // Once a window has reset, its reading says nothing about what is left.
            quota.retain(|reading| reading.resets_at.is_none_or(|at| at > now));
        }
        Self {
            answer,
            outage,
            now,
        }
    }

    /// The sessions that need a person, the one waiting longest first; `None` while not known.
    fn waiting(&self) -> Option<Vec<(SessionId, &Session)>> {
        let waiting = self.answer.waiting.as_ref()?;
        let mut waiting: Vec<_> = waiting.iter().map(|(id, session)| (*id, session)).collect();
        waiting.sort_by_key(|(_, session)| session.state.since());
        Some(waiting)
    }

    /// 1 when an agent waits, 0 when none does, 3 when scry can't tell; 2 is a wrong argument's.
    fn exit_code(&self) -> u8 {
        match &self.answer.waiting {
            None => 3,
            Some(waiting) if !waiting.is_empty() => 1,
            Some(_) if self.answer.unseen_approvals > 0 => 3,
            Some(_) => 0,
        }
    }

    /// Why nothing is known and what helps, in a person's words.
    const fn outage(&self) -> Option<(&'static str, &'static str)> {
        match self.outage {
            Some(Unread::Down) => Some(("scry isn't running", "Start it with `scry up`")),
            Some(Unread::NotReady) => Some(("scry isn't ready", "It is starting or busy")),
            None => None,
        }
    }

    /// The fullest line of at most `width` columns.
    fn line(&self, width: usize) -> String {
        use Detail::{Full, Short};
        if let Some((outage, _)) = self.outage() {
            return cut(outage, width);
        }
        let lines = [
            (Full, Some(Full), Windows::Every, Full),
            (Full, Some(Full), Windows::Tightest, Full),
            (Full, Some(Short), Windows::Tightest, Full),
            (Short, Some(Short), Windows::TightestOfAll, Full),
            // A limit stops work, a cost doesn't.
            (Short, None, Windows::TightestOfAll, Short),
        ];
        let fitting = lines
            .into_iter()
            .map(|(waiting, cost, windows, quota)| {
                let parts = [
                    Some(self.waiting_text(waiting)),
                    cost.map(|cost| self.cost_text(cost)),
                    self.quota_text(windows, quota),
                ];
                parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
            })
            .find(|line| line.chars().count() <= width);
        fitting.unwrap_or_else(|| cut(&self.waiting_text(Short), width))
    }

    /// `3 waiting: 2 Approval, 1 Question`, in the words `scry status` counts states with.
    fn waiting_text(&self, detail: Detail) -> String {
        let Some(waiting) = &self.answer.waiting else {
            return "sessions not ready".into();
        };
        let text = format!("{} waiting", waiting.len());
        if matches!(detail, Detail::Short) {
            if waiting.is_empty() && self.answer.unseen_approvals > 0 {
                return "waits unknown".into();
            }
            return text;
        }
        let mut counts = BTreeMap::new();
        for session in waiting.values() {
            *counts.entry(session.state.words().short).or_insert(0_usize) += 1;
        }
        let counts: Vec<_> = counts
            .into_iter()
            .map(|(short, count)| match waiting.len() {
                all if all == count => short.to_owned(),
                _ => format!("{count} {short}"),
            })
            .collect();
        if !counts.is_empty() {
            return format!("{text}: {}", counts.join(", "));
        }
        match self.answer.unseen_approvals {
            0 => text,
            unseen => format!("{text} ({unseen} can't show approvals)"),
        }
    }

    /// `≈$12.40 today (plan, not billed)`; what the cost leaves out marks it incomplete.
    fn cost_text(&self, detail: Detail) -> String {
        let Some(today) = &self.answer.today else {
            return "cost not ready".into();
        };
        let Some(total) = &today.cost_usd else {
            return "cost today unknown".into();
        };
        let dollars = |text: &str| text.parse::<f64>().unwrap_or_default();
        let mut text = format!("{} today", money(dollars(total)));
        if today.is_incomplete {
            text.push_str(", incomplete");
        }
        let billing = &today.billing;
        let paid: Vec<_> = [
            (&billing.included, "plan, not billed"),
            (&billing.metered, "estimated charge"),
            (&billing.overflow, "past your plan, charged"),
            (&billing.unknown, "billing unknown"),
        ]
        .into_iter()
        .map(|(cost, words)| (dollars(cost), words))
        .filter(|(cost, _)| *cost > 0.0)
        .collect();
        match (detail, &*paid) {
            (Detail::Short, _) | (_, []) => text,
            (Detail::Full, [(_, words)]) => format!("{text} ({words})"),
            (Detail::Full, paid) => {
                let paid: Vec<_> = paid
                    .iter()
                    .map(|(cost, words)| format!("{} {words}", money(*cost)))
                    .collect();
                format!("{text} ({})", paid.join("; "))
            }
        }
    }

    /// Each login's windows with what is left of them; `None` when no login has a reading.
    fn quota_text(&self, windows: Windows, detail: Detail) -> Option<String> {
        let Some(quota) = &self.answer.quota else {
            return Some("quota not ready".into());
        };
        let mut logins = Self::logins(quota);
        if !matches!(windows, Windows::Every) {
            for (_, readings) in &mut logins {
                readings.truncate(1);
            }
        }
        let is_one = logins.len() == 1;
        if matches!(windows, Windows::TightestOfAll) {
            logins.sort_by(|(_, a), (_, b)| a[0].1.total_cmp(&b[0].1));
            logins.truncate(1);
        }
        let logins: Vec<_> = logins
            .into_iter()
            .map(|(name, readings)| {
                let windows: Vec<_> = readings
                    .iter()
                    .map(|(reading, left)| self.window_text(reading, *left, detail))
                    .collect();
                let windows = windows.join(", ");
                if is_one {
                    windows
                } else {
                    format!("{name} {windows}")
                }
            })
            .collect();
        (!logins.is_empty()).then(|| logins.join(" · "))
    }

    /// The logins of `quota` by name, each with its windows that hold a share and the percentage
    /// left of each, the least first.
    fn logins(quota: &[Reading]) -> Vec<(String, Vec<(&Reading, f64)>)> {
        let mut logins = BTreeMap::<_, Vec<_>>::new();
        for reading in quota {
            if let Some(used) = reading.used_percent {
                logins
                    .entry((agent_name(&reading.harness), &reading.account))
                    .or_default()
                    .push((reading, 100.0 - used));
            }
        }
        let agents: Vec<_> = logins.keys().map(|(agent, _)| *agent).collect();
        logins
            .into_iter()
            .map(|((agent, account), mut readings)| {
                readings.sort_by(|(_, a), (_, b)| a.total_cmp(b));
                let is_only = agents.iter().filter(|other| **other == agent).count() == 1;
                let name = if is_only {
                    agent.to_owned()
                } else {
                    let email = readings
                        .iter()
                        .find_map(|(reading, _)| reading.email.as_deref());
                    let login = email.map_or_else(
                        || {
                            account
                                .as_deref()
                                .map_or(Cow::Borrowed("unknown"), |account| {
                                    account.chars().take(8).collect()
                                })
                        },
                        Cow::Borrowed,
                    );
                    format!("{agent} ({})", Printable(&login))
                };
                (name, readings)
            })
            .collect()
    }

    /// `5-hour 58% left`, with its reset once it is nearly used and its age once it is old.
    fn window_text(&self, reading: &Reading, left: f64, detail: Detail) -> String {
        let label = reading.window.label();
        let window = Printable(&label);
        let mut text = if left <= 0.0 {
            format!("{window} used up")
        } else if left < 1.0 {
            format!("{window} under 1% left")
        } else {
            format!("{window} {:.0}% left", left.floor())
        };
        let mut notes = Vec::new();
        if let Some(resets_at) = &reading.resets_at
            && 100.0 - left >= NEARLY_USED_PERCENT
            && matches!(detail, Detail::Full)
        {
            let at = resets_at.with_timezone(&self.now.timezone());
            let format = match (at.date_naive() - self.now.date_naive()).num_days() {
                ..1 => "%H:%M",
                1..7 => "%a %H:%M",
                _ => "%b %-d",
            };
            notes.push(format!("resets {}", at.format(format)));
        }
        let age = self.now.with_timezone(&Utc) - reading.fetched_at;
        if age > OLD_AFTER {
            notes.push(format!("{} old", span(age)));
        }
        if !notes.is_empty() {
            write!(text, " ({})", notes.join(", ")).expect(WRITES);
        }
        text
    }

    /// Everything known, a line each: every waiting session, the cost and each login's quota; or
    /// what helps when nothing is.
    fn details(&self) -> Vec<(String, Option<SessionId>)> {
        if let Some((_, help)) = self.outage() {
            return vec![(help.to_owned(), None)];
        }
        let now = self.now.with_timezone(&Utc);
        let waiting = self.waiting().unwrap_or_default();
        let waiting = waiting.into_iter().map(|(id, session)| {
            let since = session.state.since().map_or_else(String::new, |since| {
                format!(", for {}", span((now - since).max(TimeDelta::zero())))
            });
            let text = format!(
                "{}: {} {}{since}",
                session.state.words().label,
                agent_name(&session.harness),
                Printable(session.native_id.as_str()),
            );
            (text, Some(id))
        });
        let mut details: Vec<_> = waiting.collect();
        details.push((self.cost_text(Detail::Full), None));
        let quota = self.quota_text(Windows::Every, Detail::Full);
        details.extend(
            quota
                .iter()
                .flat_map(|quota| quota.split(" · "))
                .map(|login| (login.to_owned(), None)),
        );
        details
    }

    /// Waybar's JSON, its text escaped as Pango's markup.
    fn waybar(&self, width: usize) -> String {
        #[derive(Serialize)]
        struct Block<'a> {
            text: String,
            tooltip: String,
            class: &'a str,
        }
        let escape = |text: &str| {
            text.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let details: Vec<_> = self.details().into_iter().map(|(text, _)| text).collect();
        let block = Block {
            text: escape(&self.line(width)),
            tooltip: escape(&details.join("\n")),
            class: match self.exit_code() {
                0 => "idle",
                1 => "waiting",
                _ => "unknown",
            },
        };
        serde_json::to_string(&block).expect("text serializes")
    }

    /// `SwiftBar`'s text: the line, then a menu whose sessions open in the web app on `port`.
    fn swiftbar(&self, width: usize, port: Option<u16>) -> String {
        // A bar starts a line's parameters.
        let plain = |text: &str| text.replace('|', "/");
        let mut text = format!("{}\n---", plain(&self.line(width)));
        for (line, session) in self.details() {
            write!(text, "\n{}", plain(&line)).expect(WRITES);
            if let (Some(session), Some(port)) = (session, port) {
                write!(text, " | href=http://127.0.0.1:{port}/sessions/{session}").expect(WRITES);
            }
        }
        if let Some(port) = port.filter(|_| self.outage.is_none()) {
            write!(text, "\n---\nOpen scry | href=http://127.0.0.1:{port}").expect(WRITES);
        }
        text
    }

    /// The same as JSON, where a part that isn't known is null.
    fn json(&self) -> String {
        #[derive(Serialize)]
        struct Json<'a> {
            waiting: Option<Vec<Printed<'a>>>,
            today: Option<&'a Today>,
            quota: Option<&'a [Reading]>,
        }
        let waiting = self.waiting().filter(|_| self.exit_code() != 3);
        let json = Json {
            waiting: waiting.map(|waiting| {
                let waiting = waiting.into_iter();
                waiting.map(|(id, session)| session.printed(id)).collect()
            }),
            today: self.answer.today.as_ref(),
            quota: self.answer.quota.as_deref(),
        };
        serde_json::to_string(&json).expect("text and numbers serialize")
    }
}

/// `text` in at most `width` columns.
fn cut(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let kept: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{kept}…")
}

/// An estimate as the web app writes one: `≈$1,234.56`, `<$0.01` for less than half a cent.
fn money(dollars: f64) -> String {
    if dollars <= 0.0 {
        return "$0.00".into();
    }
    if dollars < 0.005 {
        return "<$0.01".into();
    }
    let text = format!("{dollars:.2}");
    let (whole, cents) = text.split_once('.').expect("two decimals");
    let mut grouped = String::new();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    format!("≈${grouped}.{cents}")
}

/// A whole number of the largest unit that fits twice: `25 min`, `3 h`, `4 d`.
fn span(time: TimeDelta) -> String {
    match time.num_minutes() {
        minutes @ ..120 => format!("{minutes} min"),
        minutes @ 120..2_880 => format!("{} h", minutes / 60),
        minutes => format!("{} d", minutes / 1_440),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{
        Datelike as _, FixedOffset, MappedLocalTime, NaiveDate, NaiveDateTime, Timelike as _,
    };
    use serde_json::{Value, json};

    use super::*;
    use crate::states::fake::{Answers, Server, id, state, table};

    const LINE: &str = "/api/v0/status-line";

    /// 12:00 where the person is.
    fn noon() -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-03-04T12:00:00-08:00").expect("a time")
    }

    /// A reading of Claude Code's `window` at 11:59, which resets at `resets_at`.
    fn reading(window: &str, used_percent: f64, resets_at: &str) -> Value {
        json!({
            "harness": "claude-code", "account": "a-1", "email": "me@example.com",
            "window": window, "used_percent": used_percent, "resets_at": resets_at,
            "fetched_at": "2026-03-04T19:59:00Z",
        })
    }

    fn today(cost: &str, billing: [&str; 4]) -> Value {
        let [included, metered, overflow, unknown] = billing;
        json!({
            "cost_usd": cost,
            "billing": {
                "metered": metered, "overflow": overflow, "included": included, "unknown": unknown,
            },
            "is_incomplete": false,
        })
    }

    /// Nobody waits, on one plan.
    fn quiet() -> Value {
        json!({
            "waiting": {},
            "unseen_approvals": 0,
            "today": today("12.4018", ["12.4018", "0", "0", "0"]),
            "quota": [
                reading("five_hour", 42.0, "2026-03-04T22:10:00Z"),
                reading("seven_day", 70.5, "2026-03-07T08:00:00Z"),
            ],
        })
    }

    /// `quiet` but for `part`.
    fn with(part: &str, value: Value) -> Value {
        let mut answer = quiet();
        answer[part] = value;
        answer
    }

    /// `quiet` with sessions in `kinds` of state.
    fn waiting(kinds: &[&str]) -> Value {
        let states = kinds.iter().zip(["19:48", "19:57", "17:30"]);
        let states = states.map(|(kind, at)| state(kind, &format!("2026-03-04T{at}:00Z")));
        with("waiting", table(states)["sessions"].take())
    }

    async fn status(answer: Value) -> Status<FixedOffset> {
        let server = Server::start([(LINE, answer)].into()).await;
        status_of(server.port).await
    }

    async fn status_of(port: u16) -> Status<FixedOffset> {
        let key = SignInKey::new("synthetic-key");
        #[expect(clippy::disallowed_methods, reason = "a test deadline")]
        let deadline = Instant::now() + Duration::from_secs(10);
        Status::fetch(port, &key, noon(), deadline).await
    }

    fn free_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
        listener.local_addr().expect("a bound address").port()
    }

    #[tokio::test]
    async fn default_width_keeps_the_prompt_and_bars_within_their_columns() {
        let status = status(waiting(&["needs_approval"])).await;
        for shape in [Shape::Plain, Shape::ClaudeCode] {
            assert_eq!(status.line(shape.width(None)), status.line(80));
        }
        for shape in [Shape::Waybar, Shape::Swiftbar] {
            assert_eq!(status.line(shape.width(None)), status.line(60));
        }
        assert_eq!(Shape::ClaudeCode.width(Some(40)), 36);
    }

    #[tokio::test]
    async fn every_format_of_every_case() {
        let mut nearly = quiet();
        nearly["quota"][0]["used_percent"] = json!(96.2);
        let loading = Server::start(Answers::new()).await;
        let three = ["needs_approval", "asked_question", "needs_approval"];
        let mut text = String::new();
        for (case, status) in [
            ("nobody waits", status(quiet()).await),
            (
                "one waits for an approval",
                status(waiting(&["needs_approval"])).await,
            ),
            ("three wait", status(waiting(&three)).await),
            ("a limit is nearly used", status(nearly).await),
            ("the server starts", status_of(loading.port).await),
            ("the server is down", status_of(free_port()).await),
        ] {
            writeln!(text, "# {case}, exit code {}\n", status.exit_code()).expect(WRITES);
            for width in [120, 80, 40] {
                let line = status.line(width);
                assert!(line.chars().count() <= width, "{line}");
                writeln!(text, "{width} columns: {line}").expect(WRITES);
            }
            let (waybar, json) = (status.waybar(60), status.json());
            let swiftbar = status.swiftbar(60, Some(4320));
            writeln!(
                text,
                "\nWaybar:\n{waybar}\n\nSwiftBar:\n{swiftbar}\n\nJSON:\n{json}\n"
            )
            .expect(WRITES);
        }
        insta::assert_snapshot!(text);
    }

    #[tokio::test]
    async fn a_line_says_how_the_cost_is_paid_and_what_it_lacks() {
        let none = ["0", "0", "0", "0"];
        for (cost, billing, is_incomplete, text) in [
            (
                "3",
                ["0", "3", "0", "0"],
                false,
                "≈$3.00 today (estimated charge)",
            ),
            (
                "1234.5",
                ["1200", "0", "34.5", "0"],
                false,
                "≈$1,234.50 today (≈$1,200.00 plan, not billed; ≈$34.50 past your plan, charged)",
            ),
            (
                "1",
                ["0", "0", "0", "1"],
                false,
                "≈$1.00 today (billing unknown)",
            ),
            ("0", none, false, "$0.00 today"),
            (
                "1",
                ["1", "0", "0", "0"],
                true,
                "≈$1.00 today, incomplete (plan, not billed)",
            ),
            ("0", none, true, "$0.00 today, incomplete"),
        ] {
            let mut today = today(cost, billing);
            today["is_incomplete"] = json!(is_incomplete);
            let status = status(with("today", today)).await;
            assert_eq!(status.cost_text(Detail::Full), text);
        }
        let mut unpriced = today("0", none);
        unpriced["cost_usd"] = Value::Null;
        let status = status(with("today", unpriced)).await;
        assert_eq!(status.cost_text(Detail::Full), "cost today unknown");
    }

    #[tokio::test]
    async fn a_line_says_which_login_a_window_is_of_and_how_old_its_reading_is() {
        let text = async |readings, windows| {
            let status = status(with("quota", readings)).await;
            status.quota_text(windows, Detail::Full)
        };
        let old = |at: &str| {
            let mut reading = reading("five_hour", 42.0, "2026-03-04T22:10:00Z");
            reading["fetched_at"] = json!(at);
            reading
        };
        let every = Windows::Every;
        for (fetched_at, shown) in [
            ("2026-03-04T19:50:00Z", "5-hour 58% left"),
            ("2026-03-04T19:35:00Z", "5-hour 58% left (25 min old)"),
            ("2026-03-04T16:30:00Z", "5-hour 58% left (3 h old)"),
            ("2026-03-01T20:00:00Z", "5-hour 58% left (3 d old)"),
        ] {
            assert_eq!(
                text(json!([old(fetched_at)]), every).await.as_deref(),
                Some(shown)
            );
        }
        for (used, resets_at, shown) in [
            (
                100.0,
                "2026-03-04T22:10:00Z",
                "5-hour used up (resets 14:10)",
            ),
            (
                99.5,
                "2026-03-06T22:10:00Z",
                "5-hour under 1% left (resets Fri 14:10)",
            ),
            (
                92.0,
                "2026-03-24T22:10:00Z",
                "5-hour 8% left (resets Mar 24)",
            ),
        ] {
            let readings = json!([reading("five_hour", used, resets_at)]);
            assert_eq!(text(readings, every).await.as_deref(), Some(shown));
        }

        let mut codex = reading("five_hour", 20.0, "2026-03-04T22:10:00Z");
        codex["harness"] = json!("codex");
        let mut other = reading("seven_day", 88.0, "2026-03-07T08:00:00Z");
        other["account"] = json!("0123456789");
        other["email"] = Value::Null;
        let mine = reading("five_hour", 42.0, "2026-03-04T22:10:00Z");
        let readings = json!([codex, other, mine]);
        assert_eq!(
            text(readings.clone(), every).await.as_deref(),
            Some(
                "Claude Code (01234567) 7-day 12% left · Claude Code (me@example.com) 5-hour 58% \
                 left · Codex 5-hour 80% left"
            )
        );
        assert_eq!(
            text(readings, Windows::TightestOfAll).await.as_deref(),
            Some("Claude Code (01234567) 7-day 12% left")
        );
        // Nothing is known of a window since it reset.
        let reset = reading("five_hour", 100.0, "2026-03-04T19:59:30Z");
        let week = reading("seven_day", 70.5, "2026-03-07T08:00:00Z");
        let shown = text(json!([reset, week]), every).await;
        assert_eq!(shown.as_deref(), Some("7-day 29% left"));
        assert_eq!(text(json!([reset]), every).await, None);
        // A window that isn't open has no share, which is not 0% left.
        let mut closed = reading("five_hour", 0.0, "2026-03-04T22:10:00Z");
        closed["used_percent"] = Value::Null;
        assert_eq!(text(json!([closed]), every).await, None);
        assert_eq!(text(json!([]), every).await, None);
    }

    #[tokio::test]
    async fn a_line_says_which_part_the_server_has_no_answer_for() {
        for (part, line) in [
            (
                "waiting",
                "sessions not ready · ≈$12.40 today (plan, not billed)",
            ),
            ("today", "0 waiting · cost not ready · 7-day 29% left"),
            (
                "quota",
                "0 waiting · ≈$12.40 today (plan, not billed) · quota not ready",
            ),
        ] {
            let status = status(with(part, Value::Null)).await;
            assert!(status.line(120).starts_with(line), "{}", status.line(120));
            assert_eq!(status.exit_code(), if part == "waiting" { 3 } else { 0 });
        }
    }

    #[tokio::test]
    async fn a_session_whose_approvals_scry_cant_see_is_told() {
        let status = status(with("unseen_approvals", json!(1))).await;
        let line = status.line(120);
        assert!(
            line.starts_with("0 waiting (1 can't show approvals) · "),
            "{line}"
        );
        assert_eq!(status.exit_code(), 3);
        assert!(!status.line(40).starts_with("0 waiting ·"));
        assert!(serde_json::from_str::<Value>(&status.json()).expect("JSON")["waiting"].is_null());
    }

    // An id or a login can hold anything: nothing of it reaches a terminal, a bar's markup or a
    // menu's links.
    #[tokio::test]
    async fn no_format_passes_on_control_characters_or_markup() {
        let mut answer = waiting(&["needs_approval"]);
        answer["waiting"][id(1)]["native_id"] = json!("<b>|\u{1b}[2J");
        let mut hostile = reading("five_hour", 42.0, "2026-03-04T22:10:00Z");
        hostile["account"] = json!("a-2");
        hostile["email"] = json!("<i>\n--x | bash=rm\u{7}");
        hostile["window"] = json!("five_hour_\n<i>|\u{1b}[2J\u{2028}next");
        let mine = reading("seven_day", 42.0, "2026-03-07T08:00:00Z");
        answer["quota"] = json!([hostile, mine]);
        let status = status(answer).await;

        for text in [
            status.line(500),
            status.swiftbar(500, Some(4320)),
            status.waybar(500),
        ] {
            assert!(!text.contains(['\u{1b}', '\u{7}', '\u{2028}']), "{text}");
        }
        assert_eq!(status.line(500).lines().count(), 1);
        let waybar: Value = serde_json::from_str(&status.waybar(500)).expect("JSON");
        for field in ["text", "tooltip"] {
            let text = waybar[field].as_str().expect("text");
            assert!(!text.contains(['<', '>', '\u{1b}', '\u{7}']), "{text}");
        }
        let menu = status.swiftbar(500, Some(4320));
        for line in menu.lines() {
            let links = line.split('|').skip(1).collect::<Vec<_>>();
            assert!(
                links.iter().all(|link| link.starts_with(" href=http")),
                "{line}"
            );
        }
    }

    #[test]
    fn only_a_higher_share_or_a_later_reset_is_news() {
        let account: NativeId = "a-1".parse().expect("an id");
        let now = noon().with_timezone(&Utc);
        let at = |text: &str| text.parse::<DateTime<Utc>>().expect("a time");
        let known = || {
            let known = json!([reading("five_hour", 42.5, "2026-03-04T22:10:00Z")]);
            serde_json::from_value::<Vec<Reading>>(known).expect("readings")
        };
        let window = |name: &str, used_percent, resets_at| Window {
            name: name.parse().expect("a window"),
            used_percent,
            resets_at: at(resets_at),
        };
        for (handed, is_news) in [
            (window("five_hour", 42, "2026-03-04T22:10:00Z"), false),
            (window("five_hour", 41, "2026-03-04T22:10:30Z"), false),
            (window("five_hour", 43, "2026-03-04T22:09:30Z"), true),
            (window("five_hour", 1, "2026-03-05T03:10:00Z"), true),
            (window("five_hour", 99, "2026-03-04T17:10:00Z"), false),
            (window("seven_day", 1, "2026-03-07T08:00:00Z"), true),
        ] {
            let mut quota = known();
            let told = take_news(&mut quota, std::slice::from_ref(&handed), &account, now);
            assert_eq!(!told.is_empty(), is_news, "{handed:?}");
            let shown = quota.iter().find(|reading| reading.window == handed.name);
            let shown = shown.expect("a reading");
            assert_eq!(shown.fetched_at == now, is_news, "{handed:?}");
            assert_eq!(
                shown.used_percent == Some(f64::from(handed.used_percent)),
                is_news,
                "{handed:?}"
            );
        }
        let other: NativeId = "a-2".parse().expect("an id");
        // What an idle session of the last login still has.
        let old = [window("five_hour", 42, "2026-03-04T22:10:30Z")];
        assert_eq!(take_news(&mut known(), &old, &other, now), Vec::new());
        let mut quota = known();
        let handed = [window("five_hour", 1, "2026-03-04T23:10:00Z")];
        assert_eq!(
            take_news(&mut quota, &handed, &other, now),
            [handed[0].name.clone()]
        );
        assert_eq!(quota.len(), 2);
    }

    #[test]
    fn a_day_starts_at_the_persons_midnight_or_when_the_clocks_skip_it() {
        /// UTC, where the clocks go from 0:00 to 1:00 on 8 March.
        #[derive(Clone)]
        struct Skips;
        impl TimeZone for Skips {
            type Offset = Utc;
            fn from_offset(_: &Utc) -> Self {
                Self
            }
            fn offset_from_local_date(&self, _: &NaiveDate) -> MappedLocalTime<Utc> {
                MappedLocalTime::Single(Utc)
            }
            fn offset_from_local_datetime(&self, at: &NaiveDateTime) -> MappedLocalTime<Utc> {
                if (at.day(), at.hour()) == (8, 0) {
                    MappedLocalTime::None
                } else {
                    MappedLocalTime::Single(Utc)
                }
            }
            fn offset_from_utc_date(&self, _: &NaiveDate) -> Utc {
                Utc
            }
            fn offset_from_utc_datetime(&self, _: &NaiveDateTime) -> Utc {
                Utc
            }
        }
        assert_eq!(day_start(&noon()).to_rfc3339(), "2026-03-04T08:00:00+00:00");
        let at = |day| {
            let noon = Skips.with_ymd_and_hms(2026, 3, day, 12, 0, 0);
            day_start(&noon.single().expect("a time")).to_rfc3339()
        };
        assert_eq!(at(7), "2026-03-07T00:00:00+00:00");
        assert_eq!(at(8), "2026-03-08T01:00:00+00:00");
    }

    #[tokio::test]
    async fn the_cost_is_that_of_the_persons_day() {
        let server = Server::start(Answers::new()).await;
        status_of(server.port).await;
        assert_eq!(
            server.asked(),
            [format!("{LINE}?from=2026-03-04T08:00:00Z")]
        );
    }

    #[tokio::test]
    async fn the_persons_own_status_line_comes_first() {
        for (command, printed) in [
            ("cat", Some("input")),
            ("printf 'two\\nlines\\n\\n'", Some("two\nlines")),
            ("true", None),
            ("echo broken; exit 1", None),
            ("no-such-command-here 2>/dev/null", None),
        ] {
            let input = watch::channel(Some(b"input".to_vec())).1;
            let own = own_line(Some(command), input).await;
            assert_eq!(own.as_deref(), printed, "{command}");
        }
        // One that reads no input doesn't wait for its end.
        let (_open, input) = watch::channel(None);
        assert_eq!(
            own_line(Some("echo mine"), input).await.as_deref(),
            Some("mine")
        );
    }

    proptest::proptest! {
        #[test]
        fn money_keeps_every_digit(cents in 1_u64..1_000_000_000_000) {
            let shown = money(format!("{}.{:02}", cents / 100, cents % 100).parse().expect("a number"));
            let digits: String = shown.chars().filter(char::is_ascii_digit).collect();
            proptest::prop_assert_eq!(digits.parse::<u64>().expect("digits"), cents);
            let whole = shown.trim_start_matches("≈$").split('.').next().expect("dollars");
            proptest::prop_assert!(whole.split(',').skip(1).all(|group| group.len() == 3));
            proptest::prop_assert!(!whole.starts_with(','));
        }
    }

    #[test]
    fn less_than_half_a_cent_is_neither_zero_nor_a_cent() {
        assert_eq!(money(0.0), "$0.00");
        assert_eq!(money(0.004), "<$0.01");
        assert_eq!(money(0.006), "≈$0.01");
    }
}
