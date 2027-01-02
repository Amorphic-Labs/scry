//! Offline usage reports from the harnesses' own session files.

mod cache;
mod output;

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::terminal::{Failure, Next, Printable};
use anyhow::{Context as _, ensure};
use chrono::{Datelike as _, Days, Local, NaiveDate};
use clap::{Args, ValueEnum};
use scry_count::{Cost, CountedCall, LAST_PRICE_CHECK, Marks, Sum};
use scry_schema::{HarnessKind, ModelId, SessionId};
use scry_store::WorktreeSlug;
use serde::Serialize;

pub(crate) use cache::History;
pub(crate) use output::{agent_name, folder, grouped};

#[derive(Debug, Args)]
pub(crate) struct ReportArgs {
    /// Choose today, week or month. Weeks start on
    /// Monday. The default is the last seven days.
    #[arg(verbatim_doc_comment, value_enum, hide_possible_values = true, conflicts_with_all = ["since", "until", "all"])]
    period: Option<Period>,
    /// First local day to include, YYYY-MM-DD.
    #[arg(long)]
    since: Option<NaiveDate>,
    /// Last local day to include, YYYY-MM-DD.
    #[arg(long)]
    until: Option<NaiveDate>,
    /// Include every day in the files.
    #[arg(long, conflicts_with_all = ["since", "until"])]
    all: bool,
    /// Group by day (default), model, project, session,
    /// agent or subagent. Days run in date order.
    /// Undated usage counts toward the total when
    /// the agent reports it within the period.
    /// Other rows show the highest costs first.
    /// Started counts sessions beginning that day.
    /// Sessions show the start date, project and the
    /// shortest unique native ID prefix (at least 8
    /// characters). Use --json for full IDs.
    /// Subagents share a row by kind. Missing kinds
    /// are unnamed. Other calls appear under none.
    #[arg(verbatim_doc_comment, long, value_enum, hide_possible_values = true, hide_default_value = true, default_value_t = By::Day)]
    by: By,
    /// IANA time zone. Overrides TZ and local time.
    #[arg(long)]
    time_zone: Option<String>,
    /// Skip claude-code, codex, antigravity or
    /// grok-build. Repeat to skip more than one.
    #[arg(verbatim_doc_comment, long, value_parser = agent)]
    exclude: Vec<HarnessKind>,
    /// List skipped files and lines with reasons
    /// across all days.
    #[arg(verbatim_doc_comment, long, conflicts_with = "json")]
    uncounted: bool,
    /// Print JSON version 1. Dates use YYYY-MM-DD.
    /// since and until are inclusive or null if open.
    /// Each row has a name and usage. Session rows
    /// give the full native ID as name, plus agent,
    /// project and started (local date).
    /// Agents use their short IDs.
    /// usage and total hold sessions, calls, tokens
    /// and `cost_usd` (exact estimate as text).
    /// A session counts at its first included usage.
    /// Null usage means no token data.
    /// undated is usage whose day isn't known. Only
    /// --by day has it, when there is some.
    /// `first_day` is the oldest usage date.
    /// unpriced maps models to tokens left out of cost.
    /// `skipped_records`, `unread_paths` and
    /// `uncertain_owners` count gaps across the files.
    /// `prices_checked` dates the last price check.
    /// `without_tokens` lists agents whose files
    /// lack token counts.
    /// Optional warnings apply across all dates.
    #[arg(verbatim_doc_comment, long)]
    json: bool,
}

fn agent(name: &str) -> Result<HarnessKind, String> {
    match name.parse() {
        Ok(kind) if !matches!(kind, HarnessKind::Other(_)) => Ok(kind),
        _ => Err("expected claude-code, codex, antigravity or grok-build".into()),
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Period {
    Today,
    Week,
    Month,
}

#[derive(Clone, Copy, Debug, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
enum By {
    Day,
    Model,
    Project,
    Session,
    Agent,
    Subagent,
}

#[derive(Debug, thiserror::Error)]
#[error("unknown time zone {}", Printable(zone))]
struct UnknownZoneError {
    zone: String,
}

impl ReportArgs {
    /// Apply an explicit zone before chrono reads the process's local zone. Replacing
    /// the process avoids mutating its environment while other threads might read it.
    pub(crate) fn set_zone(&self) -> anyhow::Result<()> {
        let env = std::env::var("TZ").ok();
        let Some(zone) = self.time_zone.as_deref().or_else(|| {
            env.as_deref().map(|name| match name {
                "" => "UTC",
                other => other.strip_prefix(':').unwrap_or(other),
            })
        }) else {
            return Ok(());
        };
        let path = Path::new("/usr/share/zoneinfo").join(zone);
        ensure!(
            zone.split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..")
                && std::fs::read(path).is_ok_and(|bytes| bytes.starts_with(b"TZif")),
            Failure::of(
                UnknownZoneError {
                    zone: zone.to_owned()
                },
                Next::run("check the time zone with ", "scry report --help", "")
            )
        );
        if env.as_deref() != Some(zone) {
            let error = std::process::Command::new(std::env::current_exe()?)
                .args(std::env::args_os().skip(1))
                .env("TZ", zone)
                .exec();
            return Err(error).context("cannot set the report time zone");
        }
        Ok(())
    }

    fn dates(&self, today: NaiveDate) -> anyhow::Result<Dates> {
        if self.all || self.since.is_some() || self.until.is_some() {
            ensure!(
                !matches!((self.since,self.until), (Some(a),Some(b)) if a > b),
                Failure::new(
                    "--since must be on or before --until",
                    Next::run("", "scry report --help", " shows the date options")
                )
            );
            return Ok(Dates {
                since: self.since,
                until: self.until,
            });
        }
        let days = match self.period {
            Some(Period::Today) => 0,
            Some(Period::Week) => today.weekday().num_days_from_monday(),
            Some(Period::Month) => today.day0(),
            None => 6,
        };
        Ok(Dates {
            since: today.checked_sub_days(Days::new(days.into())),
            until: Some(today),
        })
    }

    fn period_name(&self) -> &'static str {
        match self.period {
            Some(Period::Today) => "Today",
            Some(Period::Week) => "This week",
            Some(Period::Month) => "This month",
            None if self.all => "All time",
            None if self.since.is_some() || self.until.is_some() => "",
            None => "Last 7 days",
        }
    }

    /// Read the local files without starting any service or loading an install's settings.
    pub(crate) async fn run(
        &self,
        worktree: Option<WorktreeSlug>,
        state: PathBuf,
    ) -> anyhow::Result<ExitCode> {
        let site = crate::Site::new(worktree, crate::Config::default(), state);
        let roots = crate::up::roots(&site)?;
        #[expect(
            clippy::disallowed_methods,
            reason = "calendar periods end today in the selected zone"
        )]
        let dates = self.dates(Local::now().date_naive())?;
        let history = History::read(&roots, &site, &self.exclude, output::announce).await?;
        if self.uncounted {
            crate::print(output::listing(&history))?;
        } else {
            let report = Report::new(&history, self.by, dates);
            if self.json {
                let body = serde_json::to_string(&report)?;
                crate::print(format_args!("{}\n", crate::terminal::PrintableJson(&body)))?;
            } else {
                crate::print(report.text(output::columns(), self.period_name()))?;
            }
        }
        Ok(ExitCode::SUCCESS)
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
struct Dates {
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
}

impl Dates {
    fn includes(self, day: NaiveDate) -> bool {
        self.since.is_none_or(|start| start <= day) && self.until.is_none_or(|end| day <= end)
    }
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct Usage {
    sessions: u64,
    calls: u64,
    tokens: u64,
    cost_usd: Cost,
    #[serde(skip)]
    priced: bool,
}

impl Usage {
    fn add(&mut self, sum: Sum, first: bool) {
        self.sessions += u64::from(first);
        self.calls += sum.calls;
        self.tokens += sum.tokens.iter().sum::<u64>();
        self.cost_usd += sum.cost;
        self.priced |= sum.unpriced == 0;
    }
}

#[derive(Debug, Serialize)]
struct Row {
    name: String,
    #[serde(flatten)]
    session: Option<SessionLabel>,
    usage: Option<Usage>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct SessionLabel {
    agent: HarnessKind,
    project: String,
    started: NaiveDate,
    // Missing or unsafe native IDs may share a label but never a row.
    #[serde(skip)]
    id: SessionId,
}

#[derive(Debug, Serialize)]
struct Report {
    version: u8,
    by: By,
    #[serde(flatten)]
    dates: Dates,
    rows: Vec<Row>,
    /// Usage of this period whose day isn't known, such as a running total's rise across midnight.
    #[serde(skip_serializing_if = "Option::is_none")]
    undated: Option<Usage>,
    total: Usage,
    first_day: Option<NaiveDate>,
    #[serde(skip)]
    files_from: Option<NaiveDate>,
    #[serde(skip)]
    last_day: Option<NaiveDate>,
    #[serde(skip)]
    has_files: bool,
    #[serde(skip)]
    has_deletions: bool,
    #[serde(skip)]
    starts: BTreeMap<String, u64>,
    unpriced: BTreeMap<String, u64>,
    skipped_records: usize,
    unread_paths: usize,
    uncertain_owners: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<&'static str>,
    prices_checked: &'static str,
    without_tokens: Vec<String>,
}

impl By {
    /// The name to show for a call's model, checked only where it will be.
    fn model<'a>(self, call: &CountedCall<'a>) -> &'a str {
        let name = call.cell.model.as_ref().map(ModelId::as_str);
        let is_shown = matches!(self, Self::Model) || call.sum.unpriced > 0;
        name.filter(|name| is_shown && cache::label(name))
            .unwrap_or("unknown")
    }

    fn group(
        self,
        id: SessionId,
        kind: &HarnessKind,
        place: &cache::Place,
        model: &str,
        day: NaiveDate,
        started: NaiveDate,
    ) -> (String, Option<SessionLabel>) {
        let project = place.project.as_deref().unwrap_or("unknown");
        let name = match self {
            Self::Day => day.to_string(),
            Self::Model => model.to_owned(),
            Self::Project => project.to_owned(),
            Self::Session => {
                let native = place.native.as_ref().map_or("unknown", |id| id.as_str());
                return (
                    native.to_owned(),
                    Some(SessionLabel {
                        id,
                        agent: kind.clone(),
                        project: project.to_owned(),
                        started,
                    }),
                );
            }
            Self::Agent => kind.to_string(),
            Self::Subagent if place.subagent => {
                place.role.as_deref().unwrap_or("unnamed").to_owned()
            }
            Self::Subagent => "none".to_owned(),
        };
        (name, None)
    }
}

fn note_gaps(warnings: &mut BTreeSet<&'static str>, marks: Marks) {
    if marks.day_uncertain != 0 {
        warnings.insert("Some copies lack the original call date.");
    }
    if marks.disagree != 0 {
        warnings.insert("Some calls have conflicting usage or billing records.");
    }
    if marks.copied_without_counts {
        warnings.insert("Some copies have no counts and no original session.");
    }
}

impl Report {
    fn new(history: &History, by: By, dates: Dates) -> Self {
        let mut groups = BTreeMap::<_, Usage>::new();
        let mut undated = None;
        let mut total = Usage::default();
        let mut first_day = None;
        let mut files_from = None;
        let mut starts = BTreeMap::new();
        let mut last_day = None;
        let mut uncertain_owners = 0;
        let mut warnings = BTreeSet::new();
        let mut unpriced = BTreeMap::<String, u64>::new();
        // Resolve ownership across *all* files before applying any date or grouping.
        for session in history.table.sessions() {
            let (kind, place) = history.places.get(&session).expect("a place per holder");
            let marks = history.table.marks(session).unwrap_or_default();
            uncertain_owners += marks.owner_uncertain;
            note_gaps(&mut warnings, marks);
            let calls = history.table.calls(session);
            let Some(earliest) = calls.first() else {
                continue;
            };
            // A prompt can fall inside the period while its reply falls outside,
            // or vice versa. Count the start independently of the charged calls.
            let start = place
                .started
                .unwrap_or(earliest.at)
                .with_timezone(&Local)
                .date_naive();
            files_from = Some(start.min(files_from.unwrap_or(start)));
            if matches!(by, By::Day) && dates.includes(start) {
                *starts.entry(start.to_string()).or_default() += 1;
            }
            let mut first = true;
            for call in calls {
                let day = call.at.with_timezone(&Local).date_naive();
                let known_day = call.cell.day_in(&Local);
                first_day = first_day.into_iter().chain(known_day).min();
                last_day = Some(day.max(last_day.unwrap_or(day)));
                if !dates.includes(day) {
                    continue;
                }
                let model = by.model(&call);
                if call.sum.unpriced > 0 {
                    *unpriced.entry(model.to_owned()).or_default() +=
                        call.sum.tokens.iter().sum::<u64>();
                }
                let usage = if matches!(by, By::Day) && known_day.is_none() {
                    undated.get_or_insert_default()
                } else {
                    groups
                        .entry(by.group(session, kind, place, model, day, start))
                        .or_default()
                };
                usage.add(call.sum, first);
                total.add(call.sum, first);
                first = false;
            }
        }
        let mut rows: Vec<_> = groups
            .into_iter()
            .map(|((name, session), usage)| Row {
                name,
                session,
                usage: Some(usage),
            })
            .collect();
        let without_tokens: Vec<_> = history
            .without_tokens
            .iter()
            .map(ToString::to_string)
            .collect();
        if matches!(by, By::Agent) {
            rows.extend(without_tokens.iter().map(|name| Row {
                name: name.clone(),
                session: None,
                usage: None,
            }));
        }
        Self {
            version: 1,
            has_files: history.has_files,
            has_deletions: history.has_deletions,
            last_day,
            starts,
            by,
            dates,
            rows,
            undated,
            total,
            first_day,
            files_from: files_from.into_iter().chain(first_day).min(),
            unpriced,
            skipped_records: history.skipped.values().map(Vec::len).sum(),
            unread_paths: history.unread.len(),
            uncertain_owners,
            warnings: warnings.into_iter().collect(),
            prices_checked: LAST_PRICE_CHECK,
            without_tokens,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;
    use scry_count::{CallList, CallTable, PriceBook, count};
    use scry_harness_claude_code::ClaudeCode;
    use scry_harness_codex::Codex;
    use scry_known_totals::{Harness as Agent, History as Invented, Trouble};
    use scry_pipeline::test_util::{recorded_files, recorded_scenarios};
    use scry_pipeline::{DeletedSessions, Harness, Roots};
    use serde_json::json;
    use std::fs;
    use std::sync::Arc;

    #[test]
    fn periods_use_calendar_days_including_today() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 11).unwrap();
        for (period, first) in [
            (None, 5),
            (Some("today"), 11),
            (Some("week"), 9),
            (Some("month"), 1),
        ] {
            let cli =
                crate::Cli::try_parse_from(["scry", "report"].into_iter().chain(period)).unwrap();
            let crate::Command::Report(args) = cli.command else {
                panic!("a report")
            };
            let dates = args.dates(today).unwrap();
            assert_eq!(dates.since, today.with_day(first));
            assert_eq!(dates.until, Some(today));
        }
    }

    /// What the server counts from the same files: each record goes through the readers it uses.
    fn on_the_server(home: &Path) -> CallTable {
        let (claude, codex) = (ClaudeCode::default(), Codex::default());
        let mut lines = BTreeMap::<SessionId, Vec<_>>::new();
        for (harness, root) in [(&claude as &dyn Harness, ".claude"), (&codex, ".codex")] {
            let root = home.join(root);
            if !root.exists() {
                continue;
            }
            let records = recorded_files(harness, &root)
                .into_iter()
                .flat_map(|mut file| {
                    // The path is part of the identity of a line that has no id.
                    file.path = root.join(file.path);
                    file.records(harness)
                });
            for record in records {
                let record = record.readable();
                let stream = harness
                    .call_streams()
                    .iter()
                    .find(|s| s.stream == record.stream.as_str())
                    .unwrap();
                for line in (stream.read)(&record).unwrap_or_default() {
                    lines.entry(line.session).or_default().push(line);
                }
            }
        }
        let mut whole = Vec::new();
        let mut batches = Vec::new();
        for (session, lines) in lines {
            // A replay can deliver the end of a file before its beginning.
            let mut replay = CallList::new(session);
            for batch in lines.rchunks(3) {
                replay.join(batch.iter().cloned()).unwrap();
            }
            batches.push(Arc::new(replay));
            let mut list = CallList::new(session);
            list.join(lines).unwrap();
            whole.push(Arc::new(list));
        }
        let server = count(&whole, PriceBook::built_in());
        assert_alike(&count(&batches, PriceBook::built_in()), &server, "replay");
        server
    }

    /// Everything a count shows. The ids it keeps of the files differ, because the server's also
    /// name the host.
    fn assert_alike(report: &CallTable, server: &CallTable, name: &str) {
        assert!(report.sessions().eq(server.sessions()), "{name}");
        for id in server.sessions() {
            assert_eq!(report.calls(id), server.calls(id), "{name}");
            assert_eq!(report.marks(id), server.marks(id), "{name}");
            assert_eq!(report.disagreements(id), server.disagreements(id), "{name}");
            assert_eq!(report.tools(id), server.tools(id), "{name}");
            assert_eq!(report.parent(id), server.parent(id), "{name}");
        }
    }

    /// Report on these files, each path under the home folder, when half of each file's lines
    /// exist, when all do and again from the saved lists. Each must match the server's count.
    async fn counted(files: &[(PathBuf, Vec<u8>)], name: &str) -> History {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::new(home.path().to_owned(), |_| None, None);
        let site = crate::Site::new(None, crate::Config::default(), home.path().join("state"));
        for is_whole in [false, true] {
            for (path, bytes) in files {
                let path = home.path().join(path);
                let lines: Vec<_> = bytes.split_inclusive(|b| *b == b'\n').collect();
                let end = if is_whole {
                    lines.len()
                } else {
                    lines.len() / 2
                };
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, lines[..end].concat()).unwrap();
            }
            let history = History::read(&roots, &site, &[], |_, _| {}).await.unwrap();
            assert_alike(&history.table, &on_the_server(home.path()), name);
        }
        let lists = DeletedSessions::report_dir(&site.deleted_sessions_path());
        assert_eq!(fs::read_dir(lists).unwrap().count(), files.len(), "{name}");
        let saved = History::read(&roots, &site, &[], |_, _| {}).await.unwrap();
        assert_alike(&saved.table, &on_the_server(home.path()), name);
        let cold = crate::Site::new(None, crate::Config::default(), home.path().join("fresh"));
        let fresh = History::read(&roots, &cold, &[], |_, _| {}).await.unwrap();
        assert_eq!(fresh.table, saved.table, "{name}");
        saved
    }

    #[tokio::test]
    async fn the_report_and_the_server_count_the_same_files_alike() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let copies = crates.join("cli/tests/fixtures/copies");
        let mut scenarios: Vec<_> = fs::read_dir(copies)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(scenarios.len(), 32);
        for harness in ["claude-code", "codex"] {
            let recordings = crates
                .join("harnesses")
                .join(harness)
                .join("tests/recordings");
            // Every recorded version has the same scenarios. The newest has the most kinds of line.
            let recorded = recorded_scenarios(&recordings);
            let newest = recorded.last().unwrap().parent();
            scenarios.extend(recorded.iter().filter(|s| s.parent() == newest).cloned());
        }
        for scenario in scenarios {
            let (harness, root): (Box<dyn Harness>, _) = if scenario.join("sessions").exists() {
                (Box::new(Codex::default()), ".codex")
            } else {
                (Box::new(ClaudeCode::default()), ".claude")
            };
            let files: Vec<_> = recorded_files(&*harness, &scenario)
                .iter()
                .map(|file| {
                    let bytes = fs::read(scenario.join(&file.path)).unwrap();
                    (Path::new(root).join(&file.path), bytes)
                })
                .collect();
            assert_ne!(files, []);
            counted(&files, &scenario.to_string_lossy()).await;
        }
        for (agent, root) in [(Agent::ClaudeCode, ".claude"), (Agent::Codex, ".codex")] {
            let single = Trouble::of(agent).iter().map(|trouble| {
                (
                    format!("{trouble:?}"),
                    Invented::invent(agent, &[*trouble], 1),
                )
            });
            let mixed = (0..8).map(|seed| {
                (
                    format!("{agent:?} seed {seed}"),
                    Invented::mixed(agent, seed),
                )
            });
            for (name, history) in single.chain(mixed) {
                let files: Vec<_> = history
                    .files
                    .into_iter()
                    // The recorded-file reader takes only text.
                    .map(|file| (file.path, String::from_utf8_lossy(&file.bytes).into_owned()))
                    .map(|(path, text)| (Path::new(root).join(path), text.into_bytes()))
                    .collect();
                counted(&files, &name).await;
            }
        }
    }

    #[tokio::test]
    async fn corrections_and_running_totals_read_in_parts_match_the_server() {
        const MODEL: &str = "claude-haiku-5-5";
        let reply = |request: &str, second: u32, output: u32| {
            json!({"type":"assistant","sessionId":"a","uuid":request,"requestId":request,
                "timestamp":format!("2026-01-01T18:14:{second:02}Z"),
                "message":{"id":request,"model":MODEL,"stop_reason":"end_turn","content":[],
                "usage":{"input_tokens":10,"output_tokens":output}}})
        };
        let total = |input: u32| {
            json!({"type":"cost-state","sessionId":"a","startTime":1_767_290_400_000_u64,
                "modelUsage":{(MODEL):{"inputTokens":input}}})
        };
        let later = |second: u32| {
            json!({"type":"system","sessionId":"a",
                "timestamp":format!("2026-01-01T18:16:{second:02}Z")})
        };
        for (name, lines, tokens, calls) in [
            // The later line of a file corrects the earlier, whatever time either gives.
            (
                "a correction",
                vec![reply("r", 9, 30), reply("r", 9, 20)],
                30,
                1,
            ),
            (
                "an earlier time",
                vec![reply("r", 9, 30), reply("r", 8, 20)],
                30,
                1,
            ),
            (
                "three corrections",
                vec![
                    reply("r", 1, 20),
                    reply("r", 1, 40),
                    reply("r", 1, 30),
                    reply("r", 1, 25),
                ],
                35,
                1,
            ),
            (
                "a rise",
                vec![reply("r", 1, 5), total(10), later(1), total(1017)],
                1022,
                1,
            ),
            (
                // The first total of a session with no reply yet can hold an earlier run's usage.
                "a reset",
                vec![total(100), later(1), total(117), total(9)],
                26,
                0,
            ),
        ] {
            let lines: Vec<_> = lines.iter().map(ToString::to_string).collect();
            let text = lines.join("\n") + "\n";
            let file = PathBuf::from(".claude/projects/demo/a.jsonl");
            let history = counted(&[(file, text.into_bytes())], name).await;
            let dates = Dates {
                since: None,
                until: None,
            };
            let report = Report::new(&history, By::Model, dates);
            assert_eq!(
                (report.total.tokens, report.total.calls),
                (tokens, calls),
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn mixed_histories_match_the_exact_table_before_and_after_caching() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::new(home.path().to_owned(), |_| None, None);
        let site = crate::Site::new(None, crate::Config::default(), home.path().join("state"));
        for (agent, root) in [(Agent::ClaudeCode, ".claude"), (Agent::Codex, ".codex")] {
            for seed in 0..5 {
                for file in Invented::mixed(agent, seed).files {
                    let path = home.path().join(root).join(file.path);
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, file.bytes).unwrap();
                }
            }
        }
        let history = History::read(&roots, &site, &[], output::announce)
            .await
            .unwrap();
        let warm = History::read(&roots, &site, &[], output::announce)
            .await
            .unwrap();
        assert_eq!(history.table, warm.table);
        let all = chrono::DateTime::UNIX_EPOCH..chrono::DateTime::<chrono::Utc>::MAX_UTC;
        let sums = history.table.sum_by(all, |cell| Some(cell.session));
        assert!(!sums.is_empty());
        let mut counted = Usage::default();
        for sum in sums.into_values() {
            counted.add(sum, true);
        }
        for by in By::value_variants() {
            let report = Report::new(
                &warm,
                *by,
                Dates {
                    since: None,
                    until: None,
                },
            );
            assert_eq!(report.total, counted);
        }
    }
}
