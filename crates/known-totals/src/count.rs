//! A count of the model calls in Claude Code's and Codex's session files, written apart from scry's
//! readers so that each can check the other.
//!
//! It reads leniently what scry's readers read strictly, and decides what a copy is from the whole
//! folder at once. It keeps no text. It leaves out what only the rollouts of Codex before 0.153.0
//! hold beside their running totals: a reviewer's calls copied into the reviewed thread count
//! twice.

mod readings;

use readings::{Reading, Readings};
pub use readings::{Source, Unlisted};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde_json::Value;
use thiserror::Error;

use crate::{Harness, HistoryFile, Tokens, Totals};

/// A request can't use ten times the prompt the largest model takes.
const COUNT_MAX: f64 = 10_000_000.0;

/// Cumulative usage can exceed one request. Keep every integer that a JSON double can distinguish.
const TOTAL_MAX: f64 = 9_007_199_254_740_991.0;

/// One model call, counted once however often the files repeat it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountedCall {
    /// Codex's cumulative buckets when the response has no id of its own.
    pub running: Option<[u64; 5]>,
    /// The session it belongs to, as the harness names it.
    pub session: String,
    /// The request's id, else the message's, or the running total after it.
    pub id: String,
    /// The file that holds it.
    pub path: PathBuf,
    /// The line that completes it, counted from 1.
    pub line: usize,
    /// When that line was written; `None` when it doesn't say.
    pub at: Option<DateTime<Utc>>,
    /// Model recorded on this request or its turn.
    pub model: Option<String>,
    /// Its tokens.
    pub tokens: Tokens,
    /// The part of its output spent reasoning.
    pub reasoning: u64,
}

/// The last complete Claude Code reading of a session that kept one counter.
#[derive(Debug, Clone)]
pub struct ClaudeTotal {
    /// The transcript containing the reading.
    pub path: PathBuf,
    /// The last cost-state line, counted from one.
    pub line: usize,
    /// When the counter started, in Unix milliseconds.
    pub start_ms: i64,
    /// All models, including usage without a listed request.
    pub tokens: Tokens,
}

/// What one harness's files hold.
#[derive(Clone, Debug, Default)]
pub struct CountedFiles {
    /// Claude Code readings covering the listed replies, by native session id.
    pub claude: BTreeMap<String, ClaudeTotal>,
    /// The calls, by session, then file and line.
    pub calls: Vec<CountedCall>,
    /// Increases the recorded calls leave unexplained or place between readings.
    pub unlisted: Vec<Unlisted>,
    /// The sessions with a file, as the harness names them, whether or not they made a call.
    pub sessions: BTreeSet<String>,
}

impl CountedFiles {
    /// Counts `files` of `harness`.
    pub fn of(harness: Harness, files: impl IntoIterator<Item = HistoryFile>) -> Self {
        Self::excluding(harness, files, &|_| false)
    }

    /// Ignore deleted holders before selecting the surviving copy of a request.
    pub fn excluding(
        harness: Harness,
        files: impl IntoIterator<Item = HistoryFile>,
        deleted: &dyn Fn(&str) -> bool,
    ) -> Self {
        let mut readings = Readings::default();
        let mut counted = match harness {
            Harness::ClaudeCode => claude_code(files, &mut readings, deleted),
            Harness::Codex => codex(files, &mut readings, deleted),
        };
        counted
            .calls
            .sort_by(|a, b| (&a.session, &a.path, a.line).cmp(&(&b.session, &b.path, b.line)));
        counted.unlisted = readings.unlisted(&counted.calls);
        counted
    }
}

/// The lines of `file` that hold a JSON value, each with its number, a last one without a newline
/// included. Bytes that are no UTF-8 and halves of a surrogate pair are replaced, so a line that is
/// whole but for them still counts.
fn lines(file: &HistoryFile) -> impl Iterator<Item = (usize, Value)> {
    let lines = file.bytes.split(|byte| *byte == b'\n').zip(1..);
    lines.filter_map(|(line, number)| {
        let text = String::from_utf8_lossy(line);
        let value = serde_json::from_str(&text)
            .or_else(|_| serde_json::from_str(&without_half_pairs(&text)))
            .ok()?;
        Some((number, value))
    })
}

/// JSON text `text` with each escaped surrogate replaced by U+FFFD: a pair's other half may be
/// missing, and no count is written with one.
fn without_half_pairs(text: &str) -> String {
    let mut parts = text.split("\\u");
    let mut whole = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let is_surrogate = part
            .get(..4)
            .and_then(|digits| u16::from_str_radix(digits, 16).ok())
            .is_some_and(|unit| (0xd800..0xe000).contains(&unit));
        whole.push_str(if is_surrogate { "\\ufffd" } else { "\\u" });
        whole.push_str(if is_surrogate { &part[4..] } else { part });
    }
    whole
}

/// The count `object` holds as `key`: 0 when it holds none, `None` when what it holds is no count.
fn count(object: &Value, key: &str) -> Option<u64> {
    bounded_count(object, key, COUNT_MAX)
}

fn bounded_count(object: &Value, key: &str, max: f64) -> Option<u64> {
    match &object[key] {
        Value::Null => Some(0),
        Value::Number(number) => number
            .as_f64()
            .filter(|count| (0.0..=max).contains(count) && count.fract() == 0.0)
            .map(|count| {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "a nonnegative whole number within the exact integer range"
                )]
                let count = count as u64;
                count
            }),
        _ => None,
    }
}

fn text(object: &Value, key: &str) -> Option<String> {
    object[key].as_str().map(str::to_owned)
}

/// When `line` was written, which both harnesses say under one name.
fn written_at(line: &Value) -> Option<DateTime<Utc>> {
    line["timestamp"].as_str()?.parse().ok()
}

/// Where a rollout's name starts to name its thread.
const THREAD_START: usize = "rollout-2026-08-20T09-00-00-".len();

/// One of the lines a transcript writes for a call while its reply streams.
struct TranscriptLine {
    call: CountedCall,
    message: Option<String>,
    /// Older interactive forks copy the first turn's timestamps but leave out its prompt marker.
    has_prompt_marker: bool,
    /// Whether the line is this session's own, and not copied from another.
    is_own: bool,
    /// Whether the reply had ended, so its output is final.
    has_ended: bool,
}

/// What the first line of a forked subagent's own says to it: every line before is a copy.
const FORK_STARTED: &str = "Fork started — that fork is you.";

fn claude_session(line: &Value, readings: &mut Readings) -> Option<String> {
    let session = text(line, "sessionId");
    if let Some(agent) = text(line, "agentId").filter(|_| line["isSidechain"] != false) {
        if let Some(parent) = session {
            readings.parents.insert(agent.clone(), parent);
        }
        return Some(agent);
    }
    session
}

#[derive(Default)]
struct ClaudeReadings {
    totals: BTreeMap<String, ClaudeTotal>,
    partial: BTreeSet<String>,
}

// Claude Code can mark the context size on a counter but omit it from replies.
fn claude_model(name: &str) -> &str {
    name.strip_suffix("[1m]").unwrap_or(name)
}

impl ClaudeReadings {
    fn observe(
        &mut self,
        readings: &mut Readings,
        session: &str,
        (path, number): (&Path, usize),
        line: &Value,
        (at, is_carried, switched): (Option<DateTime<Utc>>, bool, bool),
    ) {
        let start = line["startTime"].as_i64();
        let mut sum = Tokens::default();
        let mut models = BTreeMap::<_, Tokens>::new();
        for (model, usage) in line["modelUsage"].as_object().into_iter().flatten() {
            if let Some(total) = Tokens::claude_total(usage) {
                sum += total;
                if sum.prompt() + sum.output > 1 << 53 {
                    self.partial.insert(session.to_owned());
                    return;
                }
                // Subtract a reply only once even if both context sizes have a counter.
                *models.entry(claude_model(model)).or_default() += total;
            } else {
                self.partial.insert(session.to_owned());
            }
        }
        for (model, total) in models {
            readings.insert(
                session,
                Some(model.to_owned()),
                path.to_owned(),
                number,
                Reading {
                    model: Some(model.to_owned()),
                    total,
                    at,
                    is_carried,
                    switched,
                    start,
                },
            );
        }
        if let Some(start_ms) = start
            && line["modelUsage"].is_object()
        {
            if self.totals.get(session).is_some_and(|old| {
                old.start_ms != start_ms || old.tokens.remaining(sum) != Tokens::default()
            }) {
                self.partial.insert(session.to_owned());
            }
            self.totals.insert(
                session.to_owned(),
                ClaudeTotal {
                    path: path.to_owned(),
                    line: number,
                    start_ms,
                    tokens: sum,
                },
            );
        } else {
            self.partial.insert(session.to_owned());
        }
    }

    fn complete(mut self, calls: &[CountedCall]) -> BTreeMap<String, ClaudeTotal> {
        self.totals
            .retain(|session, _| !self.partial.contains(session));
        for call in calls {
            if self.totals.get(&call.session).is_some_and(|total| {
                call.path != total.path
                    || call.line > total.line
                    || call
                        .at
                        .is_none_or(|at| at.timestamp_millis() < total.start_ms)
            }) {
                self.totals.remove(&call.session);
            }
        }
        self.totals
    }
}

/// A transcript repeats a call once per content block of its reply, and a fork's holds its
/// original's calls: the original's own last line counts, or a copy's while the original is gone.
fn claude_code(
    files: impl IntoIterator<Item = HistoryFile>,
    readings: &mut Readings,
    deleted: &dyn Fn(&str) -> bool,
) -> CountedFiles {
    let mut sessions = BTreeSet::new();
    let mut first_times: HashMap<String, String> = HashMap::new();
    let mut by_id: BTreeMap<String, Vec<TranscriptLine>> = BTreeMap::new();
    let mut claude = ClaudeReadings::default();
    for file in files {
        let mut in_file: Vec<TranscriptLine> = Vec::new();
        let mut has_prompt_marker = false;
        let mut at = None;
        let mut carried = false;
        let mut last_model = None;
        let mut switched = false;
        for (number, line) in lines(&file) {
            at = written_at(&line).or(at);
            has_prompt_marker |= line["type"] == "last-prompt";
            let Some(session) = claude_session(&line, readings) else {
                continue;
            };
            if deleted(&session) {
                continue;
            }
            sessions.insert(session.clone());
            let original = text(&line, "requestSessionId")
                .filter(|_| line["isSidechain"] != true)
                .or_else(|| text(&line["forkedFrom"], "sessionId"))
                .filter(|original| *original != session);
            carried |= original.is_some() || line["subtype"] == "resume";
            if carried {
                claude.partial.insert(session.clone());
            }
            if line["type"] == "cost-state" {
                claude.observe(
                    readings,
                    &session,
                    (&file.path, number),
                    &line,
                    (at, carried, switched),
                );
                switched = false;
                carried = false;
            }
            if let (None, Some(time)) = (&original, text(&line, "timestamp")) {
                let first = first_times.entry(session.clone()).or_insert(time.clone());
                if time < *first {
                    *first = time;
                }
            }
            if !is_reply(&line, &mut in_file) {
                continue;
            }
            let model = text(&line["message"], "model");
            switched |= last_model.is_some() && model != last_model;
            last_model.clone_from(&model);
            let Some((id, tokens, reasoning, has_ended)) = reply_counts(&line) else {
                continue;
            };
            in_file.push(TranscriptLine {
                message: text(&line["message"], "id"),
                has_prompt_marker,
                is_own: original.is_none(),
                call: CountedCall {
                    running: None,
                    // A copied reply may be the only surviving record of the request.
                    session: original.unwrap_or(session),
                    id,
                    path: file.path.clone(),
                    line: number,
                    at,
                    model,
                    tokens,
                    reasoning,
                },
                has_ended,
            });
        }
        for line in in_file {
            let lines = by_id.entry(line.call.id.clone()).or_default();
            // Most calls have a line or two, so room for more would take most of the memory.
            lines.reserve_exact(1);
            lines.push(line);
        }
    }
    let mut calls = Vec::new();
    for lines in by_id.into_values() {
        each_message(lines, |lines| {
            calls.extend(select_reply(
                lines,
                &first_times,
                readings,
                &mut claude.partial,
            ));
        });
    }
    // A parent's total can include calls in a separate subagent file.
    claude.partial.extend(readings.parents.values().cloned());
    CountedFiles {
        claude: claude.complete(&calls),
        calls,
        sessions,
        unlisted: Vec::new(),
    }
}

// A gateway can reuse a request id for distinct messages. Only split on
// positive evidence, since a partial block can omit the message id.
fn each_message(lines: Vec<TranscriptLine>, mut select: impl FnMut(Vec<TranscriptLine>)) {
    let mut ids = lines.iter().filter_map(|line| line.message.as_deref());
    let first = ids.next();
    if ids.all(|id| Some(id) == first) {
        select(lines);
        return;
    }
    let mut messages = BTreeMap::<_, Vec<_>>::new();
    for mut line in lines {
        messages.entry(line.message.take()).or_default().push(line);
    }
    for group in messages.into_values() {
        select(group);
    }
}

fn is_reply(line: &Value, in_file: &mut [TranscriptLine]) -> bool {
    if is_fork_start(&line["message"]) {
        for copy in in_file {
            copy.is_own = false;
        }
    }
    line["type"] == "assistant"
        && line["isApiErrorMessage"] != true
        && line["message"]["model"] != "<synthetic>"
}

fn reply_counts(line: &Value) -> Option<(String, Tokens, u64, bool)> {
    let message = &line["message"];
    let id = text(line, "requestId").or_else(|| text(message, "id"))?;
    let mut tokens = claude_code_tokens(&message["usage"])?;
    let mut reasoning = count(
        &message["usage"]["output_tokens_details"],
        "thinking_tokens",
    )?;
    // A reply cut while streaming holds only a placeholder for its output.
    let has_ended = message["stop_reason"].is_string();
    if !has_ended {
        (tokens.output, reasoning) = (0, 0);
    }
    Some((id, tokens, reasoning, has_ended))
}

fn select_reply(
    mut lines: Vec<TranscriptLine>,
    first_times: &HashMap<String, String>,
    readings: &mut Readings,
    partial: &mut BTreeSet<String>,
) -> Option<CountedCall> {
    let owner = lines
        .iter()
        .min_by_key(|line| {
            let session = &line.call.session;
            let first = first_times.get(session);
            (!line.is_own, first, !line.has_prompt_marker, session)
        })
        .map(|line| line.call.session.clone())?;
    // Older forks copy both the original request and its cumulative balance
    // without a requester field. Only the first reading is inherited, and only
    // the session keeping the reply can compare its own listed sum.
    for line in &lines {
        if line.call.session != owner {
            readings.mark_initial(
                &line.call.session,
                line.call.model.as_deref().map(claude_model),
            );
            partial.insert(line.call.session.clone());
        }
    }
    lines.retain(|line| line.call.session == owner);
    let has_ended = lines.iter().any(|line| line.has_ended);
    lines.retain(|line| line.has_ended == has_ended);
    // Once a reply has ended, a later line of the same file corrects it.
    lines.dedup_by(|later, earlier| {
        let corrects = has_ended && later.call.path == earlier.call.path;
        if corrects {
            std::mem::swap(later, earlier);
        }
        corrects
    });
    lines
        .into_iter()
        .max_by_key(|line| {
            (
                line.is_own,
                line.call.tokens.prompt(),
                line.call.tokens.output,
            )
        })
        .map(|line| line.call)
}

fn is_fork_start(message: &Value) -> bool {
    let results = message["content"].as_array().into_iter().flatten();
    results
        .filter_map(|result| result["content"].as_array())
        .flatten()
        .any(|said| said["text"] == FORK_STARTED)
}

/// What `usage` counts, or the requests it was made of when it lists them.
fn claude_code_tokens(usage: &Value) -> Option<Tokens> {
    let requests = match usage["iterations"].as_array() {
        Some(iterations) if !iterations.is_empty() => iterations.as_slice(),
        _ => std::slice::from_ref(usage.as_object().map(|_| usage)?),
    };
    let mut tokens = Tokens::default();
    for request in requests {
        let one_hour = count(&request["cache_creation"], "ephemeral_1h_input_tokens")?;
        let five_minutes = count(&request["cache_creation"], "ephemeral_5m_input_tokens")?;
        let written = count(request, "cache_creation_input_tokens")?;
        tokens += Tokens {
            input_uncached: count(request, "input_tokens")?,
            cache_read: count(request, "cache_read_input_tokens")?,
            // What no lifetime is given for lasts five minutes.
            cache_write_5m: written.max(five_minutes + one_hour) - one_hour,
            cache_write_1h: one_hour,
            output: count(request, "output_tokens")?,
        };
    }
    Some(tokens)
}

/// What one thread's running totals tell.
struct RunningTotals {
    original: Option<String>,
    /// Every total, with a usage record beside it or not.
    totals: HashSet<String>,
    /// The calls that no usage record had named yet, each under the total after it.
    calls: Vec<CountedCall>,
}

/// A rollout names each call in a usage record, and before those existed told one only by a new
/// running total, which a fork's file repeats from its original's. A file is the thread's that its
/// name ends with, and when its first line names another thread, the fork's own first line is lost
/// and the copies start at once.
fn codex(
    files: impl IntoIterator<Item = HistoryFile>,
    readings: &mut Readings,
    deleted: &dyn Fn(&str) -> bool,
) -> CountedFiles {
    let mut records: BTreeMap<String, CountedCall> = BTreeMap::new();
    let mut recorded_totals: HashMap<String, HashSet<String>> = HashMap::new();
    let mut threads: BTreeMap<String, RunningTotals> = BTreeMap::new();
    for file in files {
        if thread_of(&file.path).as_deref().is_some_and(deleted) {
            continue;
        }
        count_rollout(
            &file,
            readings,
            &mut records,
            &mut recorded_totals,
            &mut threads,
        );
    }

    let mut calls: Vec<CountedCall> = records.into_values().collect();
    calls.extend(running_calls(&threads, &recorded_totals, readings));
    CountedFiles {
        claude: BTreeMap::new(),
        calls,
        sessions: threads.into_keys().collect(),
        unlisted: Vec::new(),
    }
}

#[derive(Default)]
struct Rollout {
    at: Option<DateTime<Utc>>,
    model: Option<String>,
    switched: bool,
    has_output: bool,
    has_records: bool,
}

impl Rollout {
    fn observe(&mut self, line: &Value) {
        self.at = written_at(line).or(self.at);
        let payload = &line["payload"];
        match line["type"].as_str() {
            Some("turn_context") => {
                let next = text(payload, "model");
                self.switched |= self.model.is_some() && self.model != next;
                self.model = next;
            }
            Some("response_item") => {
                self.has_output |= payload["role"] == "assistant"
                    || matches!(
                        payload["type"].as_str(),
                        Some("function_call" | "reasoning" | "custom_tool_call")
                    );
            }
            Some("token_usage_record") => {
                self.has_records = true;
                self.has_output = true;
            }
            _ => {}
        }
    }

    fn reading(&self, total: Tokens, is_carried: bool) -> Reading {
        Reading {
            at: self.at,
            model: self.model.clone(),
            total,
            is_carried,
            switched: self.switched,
            start: None,
        }
    }
}

fn count_rollout(
    file: &HistoryFile,
    readings: &mut Readings,
    records: &mut BTreeMap<String, CountedCall>,
    recorded_totals: &mut HashMap<String, HashSet<String>>,
    threads: &mut BTreeMap<String, RunningTotals>,
) {
    let mut thread = thread_of(&file.path);
    let mut original = None;
    let mut has_opened = false;
    let mut inherits_history = false;
    let mut context = Rollout::default();
    let mut totals = HashSet::new();
    let mut running: Vec<CountedCall> = Vec::new();
    for (number, line) in lines(file) {
        context.observe(&line);
        let payload = &line["payload"];
        let model = &context.model;
        let call = |session, id, usage| {
            let (tokens, reasoning) = codex_tokens(usage)?;
            Some(CountedCall {
                running: None,
                session,
                id,
                path: file.path.clone(),
                line: number,
                at: context.at,
                model: text(payload, "model").or_else(|| model.clone()),
                tokens,
                reasoning,
            })
        };
        match line["type"].as_str() {
            Some("session_meta") if !has_opened => {
                has_opened = true;
                inherits_history = payload["history_base"].is_object();
                let named = text(payload, "id");
                thread = thread.or_else(|| named.clone());
                original = if named == thread {
                    text(payload, "forked_from_id")
                } else {
                    named
                };
            }
            Some("token_usage_record") => {
                if let (Some(session), Some(id)) =
                    (text(payload, "thread_id"), text(payload, "response_id"))
                    && let Some(call) = call(session, id.clone(), &payload["usage"])
                {
                    // A resumed file can repeat this total before its first usage record.
                    let total = &payload["thread_token_usage"]["total_tokens"];
                    if let Some(total) = total.as_f64() {
                        let totals = recorded_totals.entry(call.session.clone()).or_default();
                        totals.insert(total.to_string());
                    }
                    // A file's later record corrects its earlier one.
                    if records.get(&id).is_none_or(|known| known.path == call.path) {
                        records.insert(id, call);
                    }
                }
            }
            Some("event_msg") if payload["type"] == "token_count" => {
                let info = &payload["info"];
                // A long thread's total passes what one call's count can.
                let total = info["total_token_usage"]["total_tokens"].as_f64();
                let (Some(session), Some(total)) = (&thread, total) else {
                    continue;
                };
                // An old total can't identify a second request, but a reset can reach it again.
                let new = totals.insert(total.to_string());
                // Before any model output a resumed rollout can repeat the prior file's last reply.
                let baseline = std::mem::take(&mut inherits_history)
                    || !context.has_output && (original.is_some() || context.model.is_some());
                if let Some(total) = codex_buckets(&info["total_token_usage"], TOTAL_MAX) {
                    let reading = context.reading(total, baseline);
                    context.switched = false;
                    readings.insert(session, None, file.path.clone(), number, reading);
                }
                if new
                    && !baseline
                    && !context.has_records
                    && let Some(mut call) = call(
                        session.clone(),
                        total.to_string(),
                        &info["last_token_usage"],
                    )
                    && call.tokens != Tokens::default()
                {
                    call.running = Some(running_total(&info["total_token_usage"]));
                    running.push(call);
                }
            }
            _ => {}
        }
    }
    if let Some(thread) = thread {
        let thread = threads.entry(thread).or_insert(RunningTotals {
            original,
            totals: HashSet::new(),
            calls: Vec::new(),
        });
        thread.totals.extend(totals);
        thread.calls.extend(running);
    }
}

/// The parts of a thread's total that name the call it came with.
fn running_total(usage: &Value) -> [u64; 5] {
    [
        "input_tokens",
        "cached_input_tokens",
        "cache_write_input_tokens",
        "output_tokens",
        "reasoning_output_tokens",
    ]
    .map(|name| bounded_count(usage, name, TOTAL_MAX).unwrap_or_default())
}

/// The calls of `threads` that only running totals name, and no usage record with its total in
/// `recorded`: a total seen before, in the thread or in one it was forked from, is no new call.
fn running_calls(
    threads: &BTreeMap<String, RunningTotals>,
    recorded: &HashMap<String, HashSet<String>>,
    readings: &mut Readings,
) -> Vec<CountedCall> {
    let recorded = |id: &String| recorded.get(id).into_iter().flatten();
    let mut calls = Vec::new();
    for (id, thread) in threads {
        let mut seen = HashSet::new();
        let mut originals = HashSet::new();
        let mut original = thread.original.as_ref();
        while let Some(of) = original.filter(|of| originals.insert(*of))
            && let Some(thread) = threads.get(of)
        {
            // A process that ended at a reply's record never wrote the line of the total after it.
            let totals = thread.totals.iter().chain(recorded(of));
            seen.extend(totals.map(String::as_str));
            original = thread.original.as_ref();
        }
        readings.mark_copies(id, &seen);
        seen.extend(recorded(id).map(String::as_str));
        let new = thread.calls.iter().filter(|call| seen.insert(&call.id));
        calls.extend(new.cloned());
    }
    calls
}

/// The thread a rollout's name ends with, `rollout-2026-08-20T09-00-00-<thread>.jsonl`.
fn thread_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let (_, thread) = name.split_once('.')?.0.split_at_checked(THREAD_START)?;
    Some(thread.to_owned())
}

/// Codex's `usage`, whose input holds the cached tokens, and the part of its output spent reasoning.
fn codex_tokens(usage: &Value) -> Option<(Tokens, u64)> {
    let tokens = codex_buckets(usage, COUNT_MAX)?;
    Some((tokens, count(usage, "reasoning_output_tokens")?))
}

fn codex_buckets(usage: &Value, max: f64) -> Option<Tokens> {
    let cache_read = bounded_count(usage, "cached_input_tokens", max)?;
    let cache_write_5m = bounded_count(usage, "cache_write_input_tokens", max)?;
    let input = bounded_count(usage, "input_tokens", max)?;
    Some(Tokens {
        input_uncached: input.checked_sub(cache_read + cache_write_5m)?,
        cache_read,
        cache_write_5m,
        cache_write_1h: 0,
        output: bounded_count(usage, "output_tokens", max)?,
    })
}

/// One call as scry stores it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCall {
    session: String,
    id: String,
    tokens: Tokens,
    reasoning: u64,
}

/// A row that isn't one of `scry-calls.sql`'s.
#[derive(Debug, PartialEq, Eq, Error)]
#[error("a row without a session, an id and six counts")]
pub struct ParseStoredCallError;

impl FromStr for StoredCall {
    type Err = ParseStoredCallError;

    /// Reads a row of `scry-calls.sql`.
    fn from_str(row: &str) -> Result<Self, Self::Err> {
        let columns: Vec<&str> = row.split('\t').collect();
        let [session, id, counts @ ..] = columns.as_slice() else {
            return Err(ParseStoredCallError);
        };
        let counts: Result<Vec<u64>, _> = counts.iter().map(|count| count.parse()).collect();
        let Ok(
            [
                input_uncached,
                cache_read,
                cache_write_5m,
                cache_write_1h,
                output,
                reasoning,
            ],
        ) = counts.as_deref().map_err(|_| ParseStoredCallError)
        else {
            return Err(ParseStoredCallError);
        };
        Ok(Self {
            session: (*session).to_owned(),
            // scry names a call without an id of its own by all its running totals.
            id: id.rsplit('/').next().unwrap_or(id).to_owned(),
            tokens: Tokens {
                input_uncached: *input_uncached,
                cache_read: *cache_read,
                cache_write_5m: *cache_write_5m,
                cache_write_1h: *cache_write_1h,
                output: *output,
            },
            reasoning: *reasoning,
        })
    }
}

/// Two counts of the same sessions. Neither holds a cost.
#[derive(Debug, Default)]
pub struct Comparison {
    /// What the files hold.
    pub files: Totals,
    /// What scry stores of the sessions the files hold.
    pub scry: Totals,
    /// The sessions the two part on.
    pub partings: Vec<Parting>,
    /// How many of scry's sessions have no file, since a harness deletes old files.
    pub fileless_sessions: usize,
    /// How many of the files' calls are too new to compare.
    pub new_calls: usize,
}

/// A session the two counts part on.
#[derive(Debug)]
pub struct Parting {
    session: String,
    files: Totals,
    scry: Totals,
    /// The first call they part on, in file order.
    first: Difference,
}

#[derive(Debug)]
enum Difference {
    NotInScry(CountedCall),
    Otherwise(CountedCall, StoredCall),
    NotInFiles(StoredCall),
}

impl Comparison {
    /// Compares what the `files` hold with what scry `stored` of them, leaving out the calls since
    /// `end`, which scry may not have stored yet.
    pub fn new(files: &CountedFiles, stored: &[StoredCall], end: DateTime<Utc>) -> Self {
        let new: HashSet<(&str, &str)> = files
            .calls
            .iter()
            .filter(|call| call.at.is_some_and(|at| at >= end))
            .map(|call| (&*call.session, &*call.id))
            .collect();
        let is_compared = |session: &str, id: &str| !new.contains(&(session, id));

        let mut sessions: BTreeMap<&str, (Vec<&CountedCall>, Vec<&StoredCall>)> = files
            .sessions
            .iter()
            .map(|session| (&**session, Default::default()))
            .collect();
        for call in &files.calls {
            if is_compared(&call.session, &call.id) {
                sessions.entry(&call.session).or_default().0.push(call);
            }
        }
        let mut fileless = HashSet::new();
        for call in stored {
            let Some((_, compared)) = sessions.get_mut(&*call.session) else {
                fileless.insert(&*call.session);
                continue;
            };
            if is_compared(&call.session, &call.id) {
                compared.push(call);
            }
        }

        let mut comparison = Self {
            fileless_sessions: fileless.len(),
            new_calls: new.len(),
            ..Self::default()
        };
        for (session, (found, stored)) in sessions {
            let files = sum(found.iter().map(|call| (call.tokens, call.reasoning)));
            let scry = sum(stored.iter().map(|call| (call.tokens, call.reasoning)));
            comparison.files += files;
            comparison.scry += scry;
            if let Some(first) = first_difference(&found, &stored) {
                comparison.partings.push(Parting {
                    session: session.to_owned(),
                    files,
                    scry,
                    first,
                });
            }
        }
        comparison
    }
}

/// The first of the `found` calls that `stored` lacks or has otherwise, else one it has beyond them;
/// a call stored twice is one too many.
fn first_difference(found: &[&CountedCall], stored: &[&StoredCall]) -> Option<Difference> {
    let mut unmatched: BTreeMap<&str, Vec<&StoredCall>> = BTreeMap::new();
    for call in stored {
        unmatched.entry(&call.id).or_default().push(call);
    }
    for call in found {
        let Some(stored) = unmatched.get_mut(&*call.id).and_then(Vec::pop) else {
            return Some(Difference::NotInScry((*call).clone()));
        };
        if (stored.tokens, stored.reasoning) != (call.tokens, call.reasoning) {
            return Some(Difference::Otherwise((*call).clone(), stored.clone()));
        }
    }
    let extra = unmatched.into_values().flatten().next()?;
    Some(Difference::NotInFiles(extra.clone()))
}

fn sum(calls: impl Iterator<Item = (Tokens, u64)>) -> Totals {
    let mut totals = Totals::default();
    for (tokens, reasoning) in calls {
        totals += Totals {
            calls: 1,
            tokens,
            reasoning,
            cost_nano_usd: 0,
        };
    }
    totals
}

impl fmt::Display for Parting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            session,
            files,
            scry,
            first,
        } = self;
        writeln!(f, "session {session}\n  files: {files}\n  scry:  {scry}")?;
        let at = |call: &CountedCall| format!("{}:{}", call.path.display(), call.line);
        match first {
            Difference::NotInScry(call) => {
                write!(f, "  {}: scry has no call {}", at(call), call.id)
            }
            Difference::Otherwise(call, stored) => write!(
                f,
                "  {}: call {} is {} (reasoning {}), and scry has {} (reasoning {})",
                at(call),
                call.id,
                call.tokens,
                call.reasoning,
                stored.tokens,
                stored.reasoning
            ),
            Difference::NotInFiles(stored) => {
                write!(
                    f,
                    "  scry has call {} once more than this session's files do",
                    stored.id
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{History, Trouble};

    /// A count of `history`'s files as its own totals give it, without the cost.
    fn counted(harness: Harness, history: &History) -> BTreeMap<String, Totals> {
        let mut totals: BTreeMap<String, Totals> = BTreeMap::new();
        for call in CountedFiles::of(harness, history.files.clone()).calls {
            *totals.entry(call.session).or_default() +=
                sum(std::iter::once((call.tokens, call.reasoning)));
        }
        totals
    }

    #[test]
    fn every_trouble_counts_as_the_history_was_made() {
        for harness in Harness::ALL {
            let alone = Trouble::of(harness).iter().map(std::slice::from_ref);
            // Two kinds of rollout can't be written at once, and both are counted alone.
            let all: Vec<Trouble> = Trouble::of(harness)
                .iter()
                .copied()
                .filter(|trouble| *trouble != Trouble::OlderRelease)
                .collect();
            for (troubles, seed) in alone
                .chain([&[][..], &all])
                .flat_map(|troubles| (0..20).map(move |seed| (troubles, seed)))
            {
                let history = History::invent(harness, troubles, seed);
                let expected: BTreeMap<String, Totals> = history
                    .totals()
                    .into_iter()
                    .map(|(session, totals)| {
                        let unpriced = Totals {
                            cost_nano_usd: 0,
                            ..totals
                        };
                        (session.to_owned(), unpriced)
                    })
                    .collect();
                assert_eq!(
                    counted(harness, &history),
                    expected,
                    "{harness:?} {troubles:?}, seed {seed}"
                );
            }
        }
    }

    #[test]
    fn a_copied_answer_names_its_requester_when_only_the_fork_survives() {
        let harness = Harness::ClaudeCode;
        let history = History::invent(harness, &[Trouble::UnmarkedFork], 1);
        let [_, fork] = &history.files[..] else {
            panic!("an original and a fork");
        };
        let calls = CountedFiles::of(harness, [fork.clone()]).calls;
        assert_eq!(calls.len(), history.calls.len());
        for call in &history.calls {
            assert!(
                calls
                    .iter()
                    .any(|found| found.id == call.id && found.session == call.session)
            );
        }
    }

    #[test]
    fn a_fork_repeats_no_call_of_a_file_that_ends_at_its_record() {
        // Half the seeds number the threads' lines, whose fork copies none.
        for seed in 0..20 {
            let troubles = [Trouble::Fork, Trouble::MissingFinalNewline];
            let history = History::invent(Harness::Codex, &troubles, seed);
            let calls: u64 = counted(Harness::Codex, &history)
                .values()
                .map(|totals| totals.calls)
                .sum();
            assert_eq!(calls, history.calls.len() as u64, "seed {seed}");
        }
    }

    #[test]
    fn each_call_is_found_on_the_line_the_history_wrote_it() {
        for harness in Harness::ALL {
            let troubles = [Trouble::Resume, Trouble::Fork, Trouble::HalfAnEmoji];
            let history = History::invent(harness, &troubles, 1);
            let mut expected: Vec<_> = history
                .calls
                .iter()
                .map(|call| (&*call.id, &*history.files[call.file].path, call.line))
                .collect();
            let calls = CountedFiles::of(harness, history.files.clone()).calls;
            let mut found: Vec<_> = calls
                .iter()
                .map(|call| (&*call.id, &*call.path, call.line))
                .collect();
            expected.sort_unstable();
            found.sort_unstable();
            assert_eq!(found, expected, "{harness:?}");
        }
    }

    /// The calls of `files` as scry would store them.
    fn stored(files: &CountedFiles) -> Vec<StoredCall> {
        let rows = files.calls.iter().map(stored_row);
        rows.map(|row| row.parse().expect("a row")).collect()
    }

    /// Compares every call, however new.
    fn compared(files: &CountedFiles, stored: &[StoredCall]) -> Comparison {
        Comparison::new(files, stored, DateTime::<Utc>::MAX_UTC)
    }

    #[test]
    fn a_comparison_names_the_line_the_counts_part_on() {
        let history = History::invent(Harness::ClaudeCode, &[], 3);
        let files = CountedFiles::of(Harness::ClaudeCode, history.files);
        let stored = stored(&files);
        let same = compared(&files, &stored);
        assert_eq!(same.files, same.scry);
        assert!(same.partings.is_empty(), "{:?}", same.partings);

        let last = files.calls.last().expect("a call");
        let place = format!("{}:{}: ", last.path.display(), last.line);
        let missing = compared(&files, &stored[..stored.len() - 1]);
        let [parting] = &*missing.partings else {
            panic!("one session: {missing:?}")
        };
        let said = parting.to_string();
        assert!(said.contains(&format!("{place}scry has no call")), "{said}");

        let mut otherwise = stored.clone();
        otherwise.last_mut().expect("a call").tokens.output += 1;
        let said = compared(&files, &otherwise).partings[0].to_string();
        assert!(said.contains(&format!("{place}call {}", last.id)), "{said}");

        // A session whose file is gone says nothing against either count.
        let gone = compared(&CountedFiles::default(), &stored);
        assert_eq!((gone.fileless_sessions, gone.partings.len()), (1, 0));
    }

    #[test]
    fn a_call_stored_twice_is_one_too_many() {
        for harness in Harness::ALL {
            let history = History::invent(harness, &[], 3);
            let files = CountedFiles::of(harness, history.files);
            let twice = [stored(&files), stored(&files)].concat();
            let comparison = compared(&files, &twice);
            assert_eq!(comparison.scry.calls, 2 * comparison.files.calls);
            let [parting] = &*comparison.partings else {
                panic!("one session: {comparison:?}")
            };
            let said = parting.to_string();
            assert!(
                said.contains("once more than this session's files do"),
                "{said}"
            );
        }
    }

    #[test]
    fn calls_stored_in_a_fork_that_made_none_are_too_many() {
        for harness in Harness::ALL {
            // A fork that was opened and never answered: its file ends before its first reply.
            let mut history = History::invent(harness, &[Trouble::Fork], 2);
            let fork = history.files.len() - 1;
            let own = history.calls.iter().find(|call| call.file == fork);
            let own = own.expect("the fork's first call");
            let text = String::from_utf8_lossy(&history.files[fork].bytes);
            let before = text.lines().take_while(|line| !line.contains(&own.id));
            let bytes = before.flat_map(|line| [line, "\n"]).collect::<String>();
            history.files[fork].bytes = bytes.into_bytes();
            let fork = own.session.clone();

            let files = CountedFiles::of(harness, history.files);
            assert!(files.calls.iter().all(|call| call.session != fork));
            let mut stored = stored(&files);
            assert!(compared(&files, &stored).partings.is_empty());

            let again: Vec<_> = stored
                .iter()
                .map(|call| StoredCall {
                    session: fork.clone(),
                    ..call.clone()
                })
                .collect();
            stored.extend(again);
            let comparison = compared(&files, &stored);
            assert_eq!(comparison.fileless_sessions, 0, "{harness:?}");
            let sessions: Vec<&str> = comparison
                .partings
                .iter()
                .map(|parting| &*parting.session)
                .collect();
            assert_eq!(sessions, [&*fork], "{harness:?}");
        }
    }

    #[test]
    fn a_call_made_since_the_rows_were_read_is_left_out() {
        let history = History::invent(Harness::ClaudeCode, &[Trouble::ModelChange], 3);
        let files = CountedFiles::of(Harness::ClaudeCode, history.files);
        let stored = stored(&files);
        let last = files.calls.last().expect("a call");
        let end = last.at.expect("a line's time");
        // Whether scry had stored it by then or not.
        for stored in [&*stored, &stored[..stored.len() - 1]] {
            let comparison = Comparison::new(&files, stored, end);
            assert!(comparison.partings.is_empty(), "{comparison:?}");
            assert_eq!(comparison.new_calls, 1);
            assert_eq!(comparison.scry.calls, files.calls.len() as u64 - 1);
        }
    }

    /// `call` as `scry-calls.sql` prints it.
    fn stored_row(call: &CountedCall) -> String {
        let Tokens {
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            output,
        } = call.tokens;
        let (session, id, reasoning) = (&call.session, &call.id, call.reasoning);
        format!(
            "{session}\t{id}\t{input_uncached}\t{cache_read}\t{cache_write_5m}\t{cache_write_1h}\t{output}\t{reasoning}"
        )
    }

    #[test]
    fn a_resumed_rollout_repeats_the_last_recorded_total_in_either_file_order() {
        let mut history = History::invent(Harness::Codex, &[Trouble::Resume], 0);
        let mut first = history.files.remove(0);
        let offset = first
            .bytes
            .split_inclusive(|b| *b == b'\n')
            .take_while(|line| !String::from_utf8_lossy(line).contains("2026-08-21"))
            .map(<[u8]>::len)
            .sum();
        let resumed = HistoryFile {
            path: Path::new("archived_sessions").join(first.path.file_name().unwrap()),
            bytes: first.bytes.split_off(offset),
        };
        let mut files = [first, resumed];
        for _ in 0..2 {
            let counted = CountedFiles::of(Harness::Codex, files.clone());
            assert_eq!(counted.calls.len(), history.calls.len());
            assert!(
                history
                    .calls
                    .iter()
                    .all(|call| counted.calls.iter().any(|c| c.id == call.id))
            );
            files.reverse();
        }
    }

    #[test]
    fn a_thread_counts_on_past_a_total_no_call_can_reach() {
        let usage = |total: u64| {
            serde_json::json!({
                "input_tokens": 400_000, "cached_input_tokens": 300_000, "output_tokens": 50,
                "total_tokens": total,
            })
        };
        let total = |total: u64| {
            let info = serde_json::json!({
                "total_token_usage": usage(total), "last_token_usage": usage(400_050),
            });
            serde_json::json!({
                "type": "event_msg", "payload": { "type": "token_count", "info": info },
            })
        };
        let lines = [
            serde_json::json!({ "type": "session_meta", "payload": { "id": "thread" } }),
            total(9_800_000),
            total(10_200_050),
            total(10_200_050),
        ];
        let file = HistoryFile {
            path: PathBuf::from("rollout.jsonl"),
            bytes: lines.map(|line| line.to_string()).join("\n").into_bytes(),
        };
        let calls = CountedFiles::of(Harness::Codex, [file]).calls;
        let found: Vec<_> = calls.iter().map(|call| (&*call.id, call.line)).collect();
        assert_eq!(found, [("9800000", 2), ("10200050", 3)]);
    }

    #[test]
    fn only_a_whole_row_is_a_call() {
        for row in ["", "s\tr", "s\tr\t1\t2\t3\t4\t5", "s\tr\t1\t2\t3\t4\t5\t-6"] {
            assert_eq!(
                row.parse::<StoredCall>(),
                Err(ParseStoredCallError),
                "{row:?}"
            );
        }
    }
}
