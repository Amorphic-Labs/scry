//! The conversation normalizers and linkers over this machine's real Claude Code transcripts.
//! It prints counts only, never a value. Run it with
//! `cargo test -p scry-harness-claude-code --features test-util --test conversation_real -- --ignored --nocapture`
//! and keep its output out of the repository. `SCRY_REAL_DAYS` picks how many days of
//! recently written files it reads (1 by default).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use scry_harness_claude_code::ClaudeCode;
use scry_harness_claude_code::fixture::{transcript_record, transcript_surface};
use scry_pipeline::{
    Counted, FileContext, Harness, JsonlTail, LinkInput, Normalized, Normalizer, RecordOutcome,
    Related, test_util,
};
use scry_sanitizer::Policy;
use scry_schema::{
    CompactionTrigger, CoreRow, CoreTable, EdgeKind, EventId, Link, MessageRole, TableRows, TurnId,
    Unit, UnitKind,
};

/// The transcript files under `config` written in the last `days` days.
fn recent_transcripts(config: &Path, days: u64) -> Vec<PathBuf> {
    test_util::recent_files(&config.join("projects"), days, |path| {
        path.extension()
            .is_some_and(|extension| extension == "jsonl")
    })
}

/// What the check reads from a line before mapping it.
struct LineFacts {
    kind: String,
    /// Whether it is an `api-request` line without a non-empty `requestDigest`, which the retry
    /// rule links attempts by.
    is_attempt_without_digest: bool,
}

impl LineFacts {
    fn parse(line: &str) -> Self {
        let value: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
        let kind = value["type"].as_str().unwrap_or("<none>").to_owned();
        let has_digest = value["requestDigest"]
            .as_str()
            .is_some_and(|digest| !digest.is_empty());
        Self {
            is_attempt_without_digest: kind == "api-request" && !has_digest,
            kind,
        }
    }
}

/// What mapping the files gave: outcomes per (version, outcome), unmapped lines per
/// (version, type), lines per (kind, field path) their kind doesn't declare, `api-request` lines
/// without a digest, and the rows the linkers read. Of every transcript normalizer: the lines
/// keeping each (kind, path) as an extra field, those whose value passed 64 KiB, each (kind,
/// version)'s distinct extra paths, and the time `Normalized::new` took over the lines.
#[derive(Default)]
struct Mapped {
    outcomes: BTreeMap<(String, &'static str), u64>,
    unmapped: BTreeMap<(String, String), u64>,
    undeclared: BTreeMap<(String, String), u64>,
    attempts_without_digest: u64,
    rows: Vec<CoreRow>,
    lines: u64,
    extra: BTreeMap<(String, String), u64>,
    extra_over_64_kib: BTreeMap<(String, String), u64>,
    extra_paths: BTreeMap<(String, String), BTreeSet<String>>,
    map_time: Duration,
    secrets: test_util::SecretCheck,
}

/// The most bytes of a value an extra-field row keeps.
const VALUE_BYTES_MAX: usize = 64 * 1024;

fn map_files(
    harness: &ClaudeCode,
    surface: &JsonlTail,
    normalizers: &[Box<dyn Normalizer>],
    normalizer: &dyn Normalizer,
    files: &[PathBuf],
    policy: &Policy,
) -> Mapped {
    let inventory = &normalizer
        .inputs()
        .iter()
        .find(|input| input.inventory.stream() == &surface.stream)
        .expect("the normalizer reads the transcript")
        .inventory;
    let mut mapped = Mapped::default();
    for path in files {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let mut offset = 0_u64;
        let mut context = FileContext::default();
        for line in text.split_inclusive('\n') {
            let body = line.trim_end_matches('\n');
            let line_offset = offset;
            offset += u64::try_from(line.len()).expect("a line fits u64");
            if body.trim().is_empty() {
                continue;
            }
            // The agent updates the file's context from each line and stamps it on that line.
            harness.file_context(surface, body.as_bytes(), &mut context);
            let facts = LineFacts::parse(body);
            if facts.is_attempt_without_digest {
                mapped.attempts_without_digest += 1;
            }
            let raw = transcript_record(body, line_offset, &context);
            // The check tags its own copy, as the agent would, and leaves this one untagged.
            mapped.secrets.add(policy, normalizers, raw.clone());
            let kind = inventory
                .kind_of(&raw)
                .map_or_else(|| "<none>".to_owned(), |kind| kind.to_string());
            for field in test_util::undeclared_fields(inventory, &raw) {
                *mapped.undeclared.entry((kind.clone(), field)).or_default() += 1;
            }
            let label = context
                .harness_version()
                .map_or_else(|| "<before version>".to_owned(), ToString::to_string);
            mapped.lines += 1;

            // Every normalizer takes the line, as the loop does, and the one counting it keeps
            // its extra fields.
            #[expect(
                clippy::disallowed_methods,
                reason = "a manual check times the map pass"
            )]
            let started = Instant::now();
            let taken: Vec<_> = normalizers
                .iter()
                .map(|reader| (reader.id(), Normalized::new(reader.as_ref(), &raw)))
                .collect();
            mapped.map_time += started.elapsed();
            let mut own = Normalized::default();
            for (id, normalized) in taken {
                let extra_fields = normalized
                    .counted
                    .iter()
                    .flat_map(|counted| &counted.extra_fields);
                for field in extra_fields {
                    let key = (kind.clone(), field.path.clone());
                    if field.value.len() > VALUE_BYTES_MAX {
                        *mapped.extra_over_64_kib.entry(key.clone()).or_default() += 1;
                    }
                    *mapped.extra.entry(key).or_default() += 1;
                    mapped
                        .extra_paths
                        .entry((kind.clone(), label.clone()))
                        .or_default()
                        .insert(field.path.clone());
                }
                if id == normalizer.id() {
                    own = normalized;
                }
            }

            // A line another normalizer counts isn't tallied here.
            let Normalized { rows, counted, .. } = own;
            if let Some(rows) = rows {
                // Content is the bulk and no linker reads it.
                let kept = rows.into_rows().into_vec().into_iter();
                mapped
                    .rows
                    .extend(kept.filter(|row| row.table() != CoreTable::ContentMessages));
            }
            let Some(Counted { outcome, .. }) = counted else {
                continue;
            };
            let outcome = match outcome {
                RecordOutcome::Mapped => "mapped",
                RecordOutcome::KnownCopy(_) => "copy",
                RecordOutcome::Skipped(_) => "skipped",
                RecordOutcome::Unmapped => {
                    *mapped
                        .unmapped
                        .entry((label.clone(), facts.kind))
                        .or_default() += 1;
                    "unmapped"
                }
                RecordOutcome::Malformed => "malformed",
                RecordOutcome::Oversized => "oversized",
            };
            *mapped.outcomes.entry((label, outcome)).or_default() += 1;
        }
    }
    mapped
}

/// What the session linkers made: link kinds and their counts, and the attempts they linked.
struct Linked {
    counts: BTreeMap<String, u64>,
    attempts: BTreeSet<EventId>,
}

/// Each session linker over each session unit.
fn link_sessions(harness: &ClaudeCode, rows: &[CoreRow]) -> Linked {
    let mut by_session: BTreeMap<_, Vec<&CoreRow>> = BTreeMap::new();
    for row in rows {
        if let Some(session) = row.session_id() {
            by_session.entry(session).or_default().push(row);
        }
    }
    let sessions: Vec<CoreRow> = rows
        .iter()
        .filter(|row| row.table() == CoreTable::Session)
        .cloned()
        .collect();
    let mut linked = Linked {
        counts: BTreeMap::new(),
        attempts: BTreeSet::new(),
    };
    let linkers = harness.linkers();
    let session_linkers = linkers
        .iter()
        .filter(|linker| linker.unit() == UnitKind::Session);
    for linker in session_linkers {
        let related: &[CoreRow] = match linker.related() {
            Related::SessionAncestors => &sessions,
            Related::Nothing | Related::CodexSpanTraces | Related::MessagesSinceLastAssistant => {
                &[]
            }
        };
        for (session, unit_rows) in &by_session {
            let read: Vec<CoreRow> = unit_rows
                .iter()
                .filter(|row| linker.reads().contains(&row.table()))
                .map(|row| (*row).clone())
                .collect();
            let input = LinkInput {
                unit: Unit::Session(*session),
                rows: &read,
                related,
                raw: scry_pipeline::RawLines::Read(&[]),
            };
            for link in linker.link(&input) {
                let kind = match link {
                    Link::Edge { kind, child, .. } => {
                        if kind == EdgeKind::AttemptOf {
                            linked.attempts.insert(child);
                        }
                        kind.as_str()
                    }
                    Link::Mark { kind, .. } => kind.as_str(),
                    Link::Hash { kind, .. } => kind.as_str(),
                };
                *linked
                    .counts
                    .entry(format!("{} {kind}", linker.id()))
                    .or_default() += 1;
            }
        }
    }
    linked
}

/// A chain's failed attempts that no link reached: an orphan has a later call of its prompt, an
/// abandoned request has none.
#[derive(Debug, Default)]
struct Unlinked {
    orphaned: u64,
    abandoned: u64,
    /// Of those, the attempts in a subagent's chain.
    subagent_orphaned: u64,
    subagent_abandoned: u64,
}

/// One line of a chain, as the orphan count reads it.
enum CountedLine {
    User(Option<TurnId>),
    Attempt(EventId),
    Call(Option<EventId>),
}

fn unlinked_attempts(rows: &[CoreRow], linked: &BTreeSet<EventId>) -> Unlinked {
    let subagent_attempts: BTreeSet<EventId> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ClaudeCodeApiRequest(attempt) if attempt.agent_id.is_some() => {
                Some(attempt.header.event_id)
            }
            _ => None,
        })
        .collect();
    let mut chains: BTreeMap<_, Vec<(u64, CountedLine)>> = BTreeMap::new();
    for row in rows {
        let placed = match row {
            CoreRow::Message(message) if message.role == MessageRole::User => message
                .source_offset
                .map(|offset| (offset, CountedLine::User(message.turn_id))),
            CoreRow::ClaudeCodeApiRequest(attempt) => Some((
                attempt.source_offset,
                CountedLine::Attempt(attempt.header.event_id),
            )),
            CoreRow::LlmCall(call) => call.source_offset.map(|offset| {
                let own = call.claude_code_api_request_id.map(EventId::from);
                (offset, CountedLine::Call(own))
            }),
            _ => None,
        };
        if let (Some(placed), Some(session)) = (placed, row.session_id()) {
            chains.entry(session).or_default().push(placed);
        }
    }
    let mut unlinked = Unlinked::default();
    for chain in chains.values_mut() {
        chain.sort_by_key(|(offset, _)| *offset);
        // Each attempt takes the prompt of the nearest user line above it.
        let mut prompt = None;
        let mut attempts = Vec::new();
        let mut calls = Vec::new();
        for (position, (_, placed)) in chain.iter().enumerate() {
            match placed {
                CountedLine::User(turn) => prompt = turn.or(prompt),
                CountedLine::Attempt(id) => attempts.push((position, *id, prompt)),
                CountedLine::Call(own) => calls.push((position, *own)),
            }
        }
        let prompt_of = |id: EventId| {
            attempts
                .iter()
                .find(|(_, attempt, _)| *attempt == id)
                .map(|(_, _, prompt)| *prompt)
        };
        let owned: BTreeSet<EventId> = calls.iter().filter_map(|(_, own)| *own).collect();
        for (position, id, prompt) in &attempts {
            if owned.contains(id) || linked.contains(id) {
                continue;
            }
            let has_later_call = calls
                .iter()
                .any(|(at, own)| at > position && own.and_then(prompt_of) == Some(*prompt));
            let is_subagent = subagent_attempts.contains(id);
            if has_later_call {
                unlinked.orphaned += 1;
                unlinked.subagent_orphaned += u64::from(is_subagent);
            } else {
                unlinked.abandoned += 1;
                unlinked.subagent_abandoned += u64::from(is_subagent);
            }
        }
    }
    unlinked
}

/// Auto-compactions at the threshold, and how many have a failed attempt of their session in
/// the 10 minutes before them: a retry case the retry linker's test chains don't cover.
struct AutoCompactions {
    total: usize,
    after_failure: usize,
}

fn auto_compactions(rows: &[CoreRow], linked: &BTreeSet<EventId>) -> AutoCompactions {
    let window = chrono::TimeDelta::minutes(10);
    let failed_attempts: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ClaudeCodeApiRequest(attempt) => Some(attempt),
            _ => None,
        })
        .filter(|attempt| {
            linked.contains(&attempt.header.event_id)
                || !rows.iter().any(|row| matches!(row, CoreRow::LlmCall(call)
                    if call.claude_code_api_request_id.map(EventId::from) == Some(attempt.header.event_id)))
        })
        .collect();
    let auto: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Compaction(compaction)
                if compaction.trigger == Some(CompactionTrigger::Auto) =>
            {
                Some(compaction)
            }
            _ => None,
        })
        .collect();
    let after_failure = auto
        .iter()
        .filter(|compaction| {
            failed_attempts.iter().any(|attempt| {
                attempt.session_id == compaction.step.session_id
                    && attempt.header.ts <= compaction.header.ts
                    && compaction.header.ts - attempt.header.ts <= window
            })
        })
        .count();
    AutoCompactions {
        total: auto.len(),
        after_failure,
    }
}

/// The extra fields `mapped` kept, their cost and their bound: counts and path names only.
#[expect(
    clippy::print_stdout,
    reason = "the check's report: counts and path names only"
)]
fn print_extra_fields(mapped: &Mapped) {
    for ((kind, path), count) in &mapped.extra {
        println!("extra field {kind} {path}: {count}");
    }
    println!(
        "extra-field rows before the range bound: {}",
        mapped.extra.values().sum::<u64>()
    );
    for ((kind, path), count) in &mapped.extra_over_64_kib {
        println!("extra field over 64 KiB {kind} {path}: {count}");
    }
    // Over the whole run, an upper bound on any one range's distinct paths.
    for ((kind, version), paths) in &mapped.extra_paths {
        println!("extra paths {kind} {version}: {}", paths.len());
    }
    println!(
        "map pass over {} lines: {:?}, {:?} per line",
        mapped.lines,
        mapped.map_time,
        mapped.map_time / u32::try_from(mapped.lines.max(1)).expect("lines fit u32")
    );
}

#[test]
#[ignore = "reads this machine's real transcripts"]
#[expect(
    clippy::print_stdout,
    reason = "the check's report: counts and type names only"
)]
fn conversation_counts_over_real_transcripts() {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .expect("HOME is set");
    let config = std::env::var_os("CLAUDE_CONFIG_DIR").map_or(home.join(".claude"), PathBuf::from);
    let days = std::env::var("SCRY_REAL_DAYS")
        .ok()
        .and_then(|days| days.parse().ok())
        .unwrap_or(1);
    let harness = ClaudeCode::default();
    let surface = transcript_surface();
    let normalizers = harness.normalizers();
    let transcript = normalizers
        .iter()
        .find(|normalizer| {
            normalizer
                .inputs()
                .iter()
                .any(|input| *input.inventory.stream() == surface.stream)
        })
        .expect("the transcript normalizer");

    let files = recent_transcripts(&config, days);
    let policy = Policy::local();
    let mut mapped = map_files(
        &harness,
        surface,
        &normalizers,
        transcript.as_ref(),
        &files,
        &policy,
    );
    // The loop keeps the first row per table and id.
    let groups = TableRows::group(std::mem::take(&mut mapped.rows));
    let rows: Vec<CoreRow> = groups
        .iter()
        .flat_map(|group| group.rows().iter().cloned())
        .collect();

    println!("files: {}", files.len());
    print!("{}", mapped.secrets);
    for ((version, outcome), count) in &mapped.outcomes {
        println!("lines {version} {outcome}: {count}");
    }
    for ((version, kind), count) in &mapped.unmapped {
        println!("unmapped {version} {kind}: {count}");
    }
    // Field names only, as the harness spells them: never a value.
    for ((kind, field), count) in &mapped.undeclared {
        println!("undeclared field {kind} {field}: {count}");
    }
    print_extra_fields(&mapped);
    for group in &groups {
        println!("rows {}: {}", group.table(), group.rows().len());
    }
    // Assistant lines carry no `promptId`, so a call's turn comes from its file's context.
    let mut turns: BTreeMap<(&str, bool), u64> = BTreeMap::new();
    for row in &rows {
        if let CoreRow::LlmCall(call) = row {
            let chain = if call.claude_code_agent_id.is_some() {
                "subagent"
            } else {
                "main"
            };
            *turns
                .entry((chain, call.step.turn_id.is_some()))
                .or_default() += 1;
        }
    }
    for ((chain, has_turn), count) in &turns {
        println!("calls in {chain} chains with a turn={has_turn}: {count}");
    }
    let linked = link_sessions(&harness, &rows);
    for (kind, count) in &linked.counts {
        println!("links {kind}: {count}");
    }
    let unlinked = unlinked_attempts(&rows, &linked.attempts);
    println!(
        "failed attempts left unlinked: {} orphaned, {} abandoned",
        unlinked.orphaned, unlinked.abandoned
    );
    let subagent_linked = rows
        .iter()
        .filter(|row| {
            matches!(row, CoreRow::ClaudeCodeApiRequest(attempt)
                if attempt.agent_id.is_some() && linked.attempts.contains(&attempt.header.event_id))
        })
        .count();
    println!(
        "subagent chains' failed attempts: {subagent_linked} linked, {} orphaned, {} abandoned",
        unlinked.subagent_orphaned, unlinked.subagent_abandoned
    );
    let auto = auto_compactions(&rows, &linked.attempts);
    println!(
        "auto compactions: {}, of them with a failed attempt in the 10 minutes before: {}",
        auto.total, auto.after_failure
    );
    println!(
        "api-request lines without requestDigest: {}",
        mapped.attempts_without_digest
    );
    assert_eq!(
        mapped.attempts_without_digest, 0,
        "Claude Code stopped writing requestDigest"
    );
}
