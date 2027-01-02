//! Offline usage reports from the harnesses' own session files.

mod cache;
mod output;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context as _, ensure};
use chrono::{Datelike as _, Days, Local, NaiveDate};
use clap::{Args, ValueEnum};
use scry_count::{Cost, LAST_PRICE_CHECK, Marks, Sum};
use scry_schema::{HarnessKind, ModelId, SessionId};
use scry_store::WorktreeSlug;
use serde::Serialize;

use cache::History;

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
            "unknown time zone {}",
            crate::Printable(zone)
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
                "--since must be on or before --until"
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
        let history = History::read(&roots, &site, &self.exclude).await?;
        let text = if self.uncounted {
            output::listing(&history)
        } else {
            let report = Report::new(&history, self.by, dates);
            if self.json {
                serde_json::to_string(&report)? + "\n"
            } else {
                report.text(output::columns(), self.period_name())
            }
        };
        match io::stdout().lock().write_all(text.as_bytes()) {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(ExitCode::SUCCESS),
            result => result
                .context("cannot write the report")
                .map(|()| ExitCode::SUCCESS),
        }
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
                first_day = Some(day.min(first_day.unwrap_or(day)));
                last_day = Some(day.max(last_day.unwrap_or(day)));
                if !dates.includes(day) {
                    continue;
                }
                let model = call
                    .cell
                    .model
                    .as_ref()
                    .map(ModelId::as_str)
                    .filter(|m| {
                        (matches!(by, By::Model) || call.sum.unpriced > 0) && cache::label(m)
                    })
                    .unwrap_or("unknown");
                if call.sum.unpriced > 0 {
                    *unpriced.entry(model.to_owned()).or_default() +=
                        call.sum.tokens.iter().sum::<u64>();
                }
                groups
                    .entry(by.group(session, kind, place, model, day, start))
                    .or_default()
                    .add(call.sum, first);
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
    use scry_known_totals::{Harness, History as Invented};
    use scry_pipeline::Roots;
    use std::fs;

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

    #[tokio::test]
    async fn mixed_histories_match_the_exact_table_before_and_after_caching() {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots::new(home.path().to_owned(), |_| None, None);
        let site = crate::Site::new(None, crate::Config::default(), home.path().join("state"));
        for (agent, root) in [(Harness::ClaudeCode, ".claude"), (Harness::Codex, ".codex")] {
            for seed in 0..5 {
                for file in Invented::mixed(agent, seed).files {
                    let path = home.path().join(root).join(file.path);
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, file.bytes).unwrap();
                }
            }
        }
        let history = History::read(&roots, &site, &[]).await.unwrap();
        let warm = History::read(&roots, &site, &[]).await.unwrap();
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
