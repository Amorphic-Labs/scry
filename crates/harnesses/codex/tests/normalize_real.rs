//! Codex's normalizers over this machine's real rollouts: every line routed and counted as the
//! normalize loop counts it. It prints counts, kinds, rule names and field paths only, never a
//! value. Run it with
//! `cargo test -p scry-harness-codex --test normalize_real -- --ignored --nocapture` and keep its
//! output out of the repository. It reads `$CODEX_HOME/sessions`, else `~/.codex/sessions`, and
//! `SCRY_REAL_DAYS` picks how many days of recently written rollouts (1 by default).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::DateTime;
use scry_harness_codex::Codex;
use scry_pipeline::{
    FileContext, Harness, JsonlTail, RawLog, RawRecord, RawSignal, RecordOutcome, SurfaceSpec,
    envelope, is_compressed, test_util,
};
use scry_sanitizer::Policy;
use scry_schema::RawTable;

/// The one tenant the check's records belong to.
const TENANT: &str = "0b1d6f5e-3c2a-4f7b-9e8d-1a2b3c4d5e6f";

/// The rollouts under `sessions` written in the last `days` days, in path order.
fn recent_rollouts(sessions: &Path, days: u64) -> Vec<PathBuf> {
    test_util::recent_files(sessions, days, |path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("rollout-"))
    })
}

/// A rollout's text, decoded when Codex compressed it; `None` when it can't be read.
fn rollout_text(file: &Path) -> Option<String> {
    let bytes = std::fs::read(file).ok()?;
    let bytes = if is_compressed(file) {
        zstd::decode_all(bytes.as_slice()).ok()?
    } else {
        bytes
    };
    String::from_utf8(bytes).ok()
}

/// A rollout line as the agent sends it from `file`: stamped with the file's context as of the
/// line, its path and its offset.
fn rollout_record(
    surface: &JsonlTail,
    file: &Path,
    offset: usize,
    context: &FileContext,
    line: &str,
) -> RawRecord {
    let resource = context
        .harness_version()
        .map(|version| (envelope::HARNESS_VERSION.to_owned(), version.to_string()))
        .into_iter()
        .chain(
            context
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_owned())),
        )
        .collect();
    let attributes = BTreeMap::from([
        (envelope::FILE.to_owned(), file.display().to_string()),
        (envelope::OFFSET.to_owned(), offset.to_string()),
    ]);
    RawRecord {
        block: 1,
        offset: 0,
        tenant_id: TENANT.parse().expect("a valid tenant"),
        stream: surface.stream.clone(),
        resource,
        host: None,
        harness_version: context.harness_version().cloned(),
        signal: RawSignal::Log(RawLog {
            timestamp: DateTime::UNIX_EPOCH,
            event_name: String::new(),
            body: line.to_owned(),
            attributes,
            trace_id: None,
            span_id: None,
        }),
    }
}

/// A field path the report may print: one made of field names, as Codex names its fields, so a
/// key that holds data, such as a file path or an email address, never reaches the report.
fn printable(path: &str) -> &str {
    let is_field_name = path.len() <= 128
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-[]*".contains(&byte));
    if is_field_name {
        path
    } else {
        "<a key that holds data>"
    }
}

/// What the normalizers made of the lines: lines per (version, outcome), skipped lines per rule,
/// unmapped and malformed lines per (version, kind), and lines per (kind, field path) their kind
/// doesn't declare.
#[derive(Default)]
struct Counts {
    outcomes: BTreeMap<(String, &'static str), u64>,
    skipped: BTreeMap<&'static str, u64>,
    unmapped: BTreeMap<(String, String), u64>,
    malformed: BTreeMap<(String, String), u64>,
    undeclared: BTreeMap<(String, String), u64>,
}

fn rollouts() -> Vec<PathBuf> {
    let home = std::env::var_os("CODEX_HOME").map_or_else(
        || {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".codex"))
                .expect("HOME is set")
        },
        PathBuf::from,
    );
    let days = std::env::var("SCRY_REAL_DAYS")
        .ok()
        .and_then(|days| days.parse().ok())
        .unwrap_or(1);
    recent_rollouts(&home.join("sessions"), days)
}

#[test]
#[ignore = "reads this machine's real rollouts"]
#[expect(
    clippy::print_stdout,
    reason = "the check's report: counts, kinds, rule names and field paths only"
)]
fn normalize_counts_over_real_rollouts() {
    let harness = Codex::default();
    let surface = harness
        .def()
        .surfaces
        .iter()
        .find_map(|surface| match surface {
            SurfaceSpec::JsonlTail(surface) => Some(surface),
            SurfaceSpec::Otlp(_) | SurfaceSpec::Hook(_) => None,
        })
        .expect("a rollout surface");
    let normalizers = harness.normalizers();
    let inventory = normalizers
        .iter()
        .flat_map(|normalizer| normalizer.inputs())
        .map(|input| &input.inventory)
        .find(|inventory| {
            inventory.table() == RawTable::Logs && inventory.stream() == &surface.stream
        })
        .expect("a normalizer reads the rollout");

    let files = rollouts();
    let policy = Policy::local();
    let mut secrets = test_util::SecretCheck::default();
    let mut counts = Counts::default();
    let mut unreadable = 0_u64;
    for file in &files {
        let Some(text) = rollout_text(file) else {
            unreadable += 1;
            continue;
        };
        let mut context = FileContext::default();
        let mut offset = 0;
        let mut lines = text.lines().peekable();
        while let Some(line) = lines.next() {
            harness.file_context(surface, line.as_bytes(), &mut context);
            if let Some(finish) = harness.following_line(&context)
                && let Some(next) = lines.peek()
            {
                finish(&mut context, next.as_bytes());
            }
            let record = rollout_record(surface, file, offset, &context, line);
            // The check tags its own copy, as the agent would, and leaves this one untagged.
            secrets.add(&policy, &normalizers, record.clone());
            offset += line.len() + 1;
            let version = context
                .harness_version()
                .map_or_else(|| "<before version>".to_owned(), ToString::to_string);
            let kind = inventory
                .kind_of(&record)
                .map_or_else(|| "<none>".to_owned(), |kind| kind.to_string());
            for path in test_util::undeclared_fields(inventory, &record) {
                let key = (kind.clone(), printable(&path).to_owned());
                *counts.undeclared.entry(key).or_default() += 1;
            }
            // Every normalizer takes the line, as the loop does, and exactly one counts it.
            let counted = test_util::counted(&normalizers, &record);
            let outcome = match counted.outcome {
                RecordOutcome::Mapped => "mapped",
                RecordOutcome::KnownCopy(_) => "copy",
                RecordOutcome::Skipped(rule) => {
                    *counts.skipped.entry(rule.name.as_str()).or_default() += 1;
                    "skipped"
                }
                RecordOutcome::Unmapped => {
                    let key = (version.clone(), kind);
                    *counts.unmapped.entry(key).or_default() += 1;
                    "unmapped"
                }
                RecordOutcome::Malformed => {
                    let key = (version.clone(), kind);
                    *counts.malformed.entry(key).or_default() += 1;
                    "malformed"
                }
                RecordOutcome::Oversized => "oversized",
            };
            *counts.outcomes.entry((version, outcome)).or_default() += 1;
        }
    }

    println!("rollouts: {}, unreadable: {unreadable}", files.len());
    for ((version, outcome), count) in &counts.outcomes {
        println!("lines {version} {outcome}: {count}");
    }
    for (rule, count) in &counts.skipped {
        println!("skipped {rule}: {count}");
    }
    for ((version, kind), count) in &counts.unmapped {
        println!("unmapped {version} {kind}: {count}");
    }
    for ((version, kind), count) in &counts.malformed {
        println!("malformed {version} {kind}: {count}");
    }
    for ((kind, path), count) in &counts.undeclared {
        println!("undeclared field {kind} {path}: {count}");
    }
    print!("{secrets}");
}
