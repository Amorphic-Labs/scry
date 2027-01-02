//! A narrow table keeps the estimate visible even when other columns do not fit.

use std::cmp::Reverse;
use std::fmt::Write as _;
use std::io;

use chrono::NaiveDate;
use clap::ValueEnum as _;
use scry_count::rounding;

use super::{By, History, Report, Row, Usage};
use crate::terminal::Printable;

pub(super) fn columns() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .or_else(|| {
            rustix::termios::tcgetwinsize(io::stdout())
                .ok()
                .map(|w| usize::from(w.ws_col))
        })
        .filter(|&n| n > 0)
        .unwrap_or(80)
}

pub(super) fn listing(history: &History) -> String {
    if history.skipped.is_empty() && history.unread.is_empty() {
        return "Everything scry has read is counted.\n".to_owned();
    }
    let mut text = String::new();
    for (path, reason) in &history.unread {
        let why = crate::uncounted::path_reason((*reason).into());
        writeln!(text, "{}: {why}", Printable(&path.to_string_lossy())).expect("writes to String");
    }
    // The server knows when it received an undated record. Offline only
    // the file and line are known, so list those last in file order.
    let mut records: Vec<_> = history
        .skipped
        .iter()
        .flat_map(|(path, skipped)| skipped.iter().map(move |record| (path, record)))
        .collect();
    records.sort_by_key(|(_, record)| Reverse(record.at));
    for (path, record) in records {
        writeln!(
            text,
            "{}:{}: {}",
            Printable(&path.to_string_lossy()),
            record.line,
            crate::uncounted::record_reason(record.reason.into())
        )
        .expect("writes to String");
    }
    text
}

pub(crate) fn agent_name(id: &str) -> &str {
    match id {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "grok-build" => "Grok Build",
        other => other,
    }
}

/// `root` with the home folder as `~`, safe to print.
pub(crate) fn folder(root: &std::path::Path) -> String {
    let display = crate::config::home_dir()
        .ok()
        .and_then(|home| root.strip_prefix(home).ok())
        .map(|relative| std::path::Path::new("~").join(relative));
    Printable(&display.as_deref().unwrap_or(root).to_string_lossy()).to_string()
}

pub(super) fn announce(kind: &str, root: &std::path::Path) {
    crate::eprint(format_args!(
        "{}  {}  (skip with --exclude {kind})",
        agent_name(kind),
        folder(root)
    ));
}

fn date(day: NaiveDate) -> String {
    day.format("%-d %b %Y").to_string()
}

fn zone() -> String {
    std::env::var("TZ")
        .ok()
        .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
        .or_else(|| {
            let path = std::fs::canonicalize("/etc/localtime").ok()?;
            crate::config::zoneinfo_name(&path).map(String::from)
        })
        .unwrap_or_else(|| "local time".to_owned())
}

pub(crate) fn grouped(number: impl ToString + Copy) -> String {
    let mut digits = number.to_string();
    for i in (1..digits.len()).rev().skip(2).step_by(3) {
        digits.insert(i, ',');
    }
    digits
}

fn money(cents: i128) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let amount = cents.unsigned_abs();
    format!("{sign}${}.{:02}", grouped(amount / 100), amount % 100)
}

#[test]
fn small_costs_and_large_numbers_stay_distinct() {
    let mut usage = Usage {
        calls: 1234,
        tokens: 123_456_789,
        priced: true,
        ..Usage::default()
    };
    assert_eq!(
        numbers(Some(&usage), None),
        ["0", "1,234", "123,456,789", "$0.00"]
    );
    usage.cost_usd = scry_count::Cost(9_999_999_999_999);
    assert_eq!(numbers(Some(&usage), None)[3], "<$0.01");
    usage.cost_usd = scry_count::Cost(10_000_000_000_000);
    assert_eq!(numbers(Some(&usage), None)[3], "$0.01");
    assert_eq!(money(123_456_789), "$1,234,567.89");
    assert_eq!(money(-1), "-$0.01");
}

fn numbers(usage: Option<&Usage>, started: Option<u64>) -> [String; 4] {
    let Some(usage) = usage else {
        return std::array::from_fn(|_| "-".to_owned());
    };
    let cost = if (1..10_000_000_000_000).contains(&usage.cost_usd.0) {
        "<$0.01".to_owned()
    } else if usage.priced || usage.sessions == 0 && usage.tokens == 0 && usage.calls == 0 {
        money(usage.cost_usd.cents())
    } else {
        "-".to_owned()
    };
    [
        grouped(started.unwrap_or(usage.sessions)),
        grouped(usage.calls),
        grouped(usage.tokens),
        cost,
    ]
}

fn short(name: &str, width: usize) -> String {
    // Reserve two cells per non-ASCII character, including wide folder names.
    let mut remaining = width;
    let mut label = String::new();
    for ch in name.chars() {
        let size = if ch.is_ascii() || ch == '…' { 1 } else { 2 };
        if size > remaining {
            if remaining > 0 || label.pop().is_some() {
                label.push('…');
            }
            break;
        }
        remaining -= size;
        label.push(ch);
    }
    label
}

// Session rows arrive in native ID order. Only the two neighbours can force
// a longer prefix. Work out its length before ordering the table by cost.
fn prefix(rows: &[Row], index: usize) -> &str {
    let id = &rows[index].name;
    let mut length = 8;
    for other in [
        index.checked_sub(1).and_then(|i| rows.get(i)),
        rows.get(index + 1),
    ]
    .into_iter()
    .flatten()
    {
        let common = id
            .bytes()
            .zip(other.name.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        length = length.max(common + 1);
    }
    // Cached native IDs pass billing_id, which accepts only ASCII.
    &id[..length.min(id.len())]
}

struct Line {
    name: String,
    suffix: String,
    cells: [String; 4],
}

impl Line {
    fn new(name: &str, cells: [String; 4]) -> Self {
        Self {
            name: name.to_owned(),
            suffix: String::new(),
            cells,
        }
    }
}

impl Report {
    fn heading(&self, period: &str, width: usize) -> String {
        let range = match (self.dates.since, self.dates.until) {
            (Some(from), Some(to)) => Some((from, to)),
            (None, None) => self.files_from.zip(self.last_day),
            (Some(from), None) => {
                return short(&format!("Since {}, {}", date(from), zone()), width);
            }
            (None, Some(to)) => return short(&format!("Through {}, {}", date(to), zone()), width),
        };
        let mut parts = Vec::new();
        if !period.is_empty() {
            parts.push(period.to_owned());
        }
        if let Some((from, to)) = range {
            parts.push(if from == to {
                date(from)
            } else {
                format!("{} to {}", date(from), date(to))
            });
        }
        parts.push(zone());
        // A long zone name can need the space occupied by the period shortcut.
        // The exact range still identifies the period.
        if parts.len() == 3 && parts.join(", ").len() > width {
            parts.remove(0);
        }
        short(&parts.join(", "), width)
    }

    fn lines(&self) -> Vec<Line> {
        let mut title = self
            .by
            .to_possible_value()
            .expect("a grouping")
            .get_name()
            .to_owned();
        title[..1].make_ascii_uppercase();
        let sessions = if matches!(self.by, By::Day) {
            "Started"
        } else {
            "Sessions"
        };
        let mut lines = vec![Line::new(
            &title,
            [sessions, "Calls", "Tokens", "Cost"].map(str::to_owned),
        )];
        let mut rows: Vec<_> = self.rows.iter().enumerate().collect();
        let days = matches!(self.by, By::Day);
        if !days {
            rows.sort_by_key(|(_, row)| {
                (
                    matches!(row.name.as_str(), "none" | "unknown"),
                    Reverse(row.usage.as_ref().map(|u| u.cost_usd)),
                )
            });
        }
        let mut costs = Vec::new();
        for (index, row) in rows {
            if let Some(usage) = &row.usage {
                costs.push(usage.cost_usd);
            }
            let started = days.then(|| self.starts.get(&row.name).copied().unwrap_or_default());
            let mut line = Line::new(&row.name, numbers(row.usage.as_ref(), started));
            match self.by {
                By::Day => line.name = date(row.name.parse().expect("a day")),
                By::Agent => agent_name(&row.name).clone_into(&mut line.name),
                By::Session => {
                    let session = row.session.as_ref().expect("a session");
                    line.name = format!("{}  {}", date(session.started), session.project);
                    line.suffix = if row.name == "unknown" {
                        format!("  unknown #{}", index + 1)
                    } else {
                        format!("  {}", prefix(&self.rows, index))
                    };
                }
                By::Project | By::Subagent | By::Model => {}
            }
            lines.push(line);
        }
        if let Some(usage) = &self.undated {
            costs.push(usage.cost_usd);
            lines.push(Line::new("Undated", numbers(Some(usage), Some(0))));
        }
        let adjustment = rounding(&costs, self.total.cost_usd);
        if adjustment != 0 {
            lines.push(Line::new(
                "rounding",
                [
                    String::new(),
                    String::new(),
                    String::new(),
                    money(adjustment),
                ],
            ));
        }
        let started = days.then(|| self.starts.values().sum());
        lines.push(Line::new("Total", numbers(Some(&self.total), started)));
        lines
    }

    pub(super) fn text(mut self, width: usize, period: &str) -> String {
        // A prompt can start before midnight and get its first answer the next day.
        // Show that start even if no call was charged on its date.
        for day in self.starts.keys() {
            if let Err(index) = self.rows.binary_search_by(|row| row.name.cmp(day)) {
                self.rows.insert(
                    index,
                    Row {
                        name: day.clone(),
                        session: None,
                        usage: Some(Usage::default()),
                    },
                );
            }
        }
        let mut text = self.heading(period, width);
        text.push('\n');
        if !self.has_files && self.unread_paths == 0 {
            text.push_str("No session files found in the folders listed above.\nRun a coding agent, then try scry report again.\n");
            return text;
        }
        let lines = self.lines();
        let widths: [usize; 4] = std::array::from_fn(|i| {
            lines
                .iter()
                .map(|line| line.cells[i].len())
                .max()
                .unwrap_or_default()
        });
        let mut first = usize::from(matches!(self.by, By::Model | By::Session));
        let mut used = widths[first..].iter().map(|w| w + 2).sum::<usize>();
        // Preserve the date and the unique ID. Shorten only the project between them.
        let minimum = lines
            .iter()
            .map(|line| {
                if line.suffix.is_empty() {
                    11
                } else {
                    17 + line.suffix.len()
                }
            })
            .max()
            .unwrap_or_default();
        while first < 3 && used + minimum > width {
            used -= widths[first] + 2;
            first += 1;
        }
        let label = lines
            .iter()
            .map(|line| line.name.len() + line.suffix.len())
            .max()
            .unwrap_or_default()
            .max(10)
            .min(width.saturating_sub(used));
        for line in lines {
            let mut name = short(&line.name, label.saturating_sub(line.suffix.len()));
            name.push_str(&line.suffix);
            let name = short(&name, label);
            let cells_used: usize = name
                .chars()
                .map(|c| if c.is_ascii() || c == '…' { 1 } else { 2 })
                .sum();
            text.push_str(&name);
            text.extend(std::iter::repeat_n(' ', label.saturating_sub(cells_used)));
            for (cell, size) in line.cells.iter().zip(widths).skip(first) {
                write!(text, "  {cell:>size$}").expect("writes to String");
            }
            text.push('\n');
        }
        self.notes(&mut text, width);
        text
    }

    fn notes(&self, text: &mut String, width: usize) {
        if self.undated.is_some() {
            text.push_str("The total includes usage with no known date.\n");
        }
        if self.has_deletions {
            text.push_str("The report excludes deleted and expired sessions.\n");
        }
        if self.total.sessions == 0 && self.without_tokens.is_empty() {
            text.push_str("No usage counted in this period.\n");
        }
        if let Some(day) = self.files_from {
            writeln!(text, "The files reach back to {}.", date(day)).expect("writes to String");
        }
        for (model, tokens) in &self.unpriced {
            let unit = if *tokens == 1 { "token" } else { "tokens" };
            let before = format!("Cost excludes {} unpriced {unit} of ", grouped(tokens));
            let after = ".";
            writeln!(
                text,
                "{before}{}{after}",
                short(model, width.saturating_sub(before.len() + after.len()))
            )
            .expect("writes to String");
        }
        if (self.dates.since.is_some() || self.dates.until.is_some())
            && (self.skipped_records != 0
                || self.unread_paths != 0
                || self.uncertain_owners != 0
                || !self.warnings.is_empty())
        {
            text.push_str("The following gaps cover all dates.\n");
        }
        for warning in &self.warnings {
            writeln!(text, "{warning}").expect("writes to String");
        }
        if self.skipped_records != 0 {
            let unit = if self.skipped_records == 1 {
                "record"
            } else {
                "records"
            };
            writeln!(
                text,
                "Skipped {} {unit}. Run scry report --uncounted.",
                grouped(self.skipped_records)
            )
            .expect("writes to String");
        }
        if self.unread_paths != 0 {
            let unit = if self.unread_paths == 1 {
                "path"
            } else {
                "paths"
            };
            writeln!(
                text,
                "Could not read {} {unit}. Run scry report --uncounted.",
                grouped(self.unread_paths)
            )
            .expect("writes to String");
        }
        if self.uncertain_owners != 0 {
            let phrase = if self.uncertain_owners == 1 {
                "call has an uncertain owner"
            } else {
                "calls have uncertain owners"
            };
            writeln!(text, "{} {phrase}.", grouped(self.uncertain_owners))
                .expect("writes to String");
        }
        for kind in &self.without_tokens {
            writeln!(
                text,
                "{} keeps no token counts in its files.",
                agent_name(kind)
            )
            .expect("writes to String");
        }
        if self.total.priced {
            writeln!(
                text,
                "Estimates use list prices. Latest check {}.",
                date(self.prices_checked.parse().expect("a price date"))
            )
            .expect("writes to String");
        }
    }
}
