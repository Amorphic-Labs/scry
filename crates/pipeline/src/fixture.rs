//! Session files as test input: what scry counts in one, and a copy of one with every text, path
//! and name replaced, so a session scry miscounts can become a test.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use chrono::DateTime;
use regex::Regex;
use scry_schema::{CoreRow, NativeId, TenantId, TokenBuckets, ToolKind};
use serde_json::{Map, Value};

use crate::{
    Field, FieldFate, FileContext, Harness, JsonlTail, KindDeclaration, Normalized, Normalizer,
    RawLog, RawRecord, RawSignal, StreamInventory, envelope, fields,
};

/// One JSONL file a harness wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionFile<'a> {
    /// The surface that reads it.
    pub surface: &'a JsonlTail,
    /// Its path under the surface's root.
    pub path: PathBuf,
    /// Its lines, as the harness wrote them.
    pub text: String,
}

impl SessionFile<'_> {
    /// Its lines as raw records, each stamped with the file's context as the agent stamps it. The
    /// tenant is an invented one.
    pub fn records(&self, harness: &dyn Harness) -> Vec<RawRecord> {
        let mut context = FileContext::default();
        let mut offset = 0;
        let mut records = Vec::new();
        let mut lines = self.text.split_inclusive('\n').peekable();
        while let Some(line) = lines.next() {
            let body = line.trim_end_matches('\n');
            if !body.trim().is_empty() {
                harness.file_context(self.surface, body.as_bytes(), &mut context);
                if let Some(finish) = harness.following_line(&context)
                    && let Some(next) = lines.peek()
                {
                    finish(&mut context, next.as_bytes());
                }
                records.push(
                    self.surface
                        .record(&self.path, body, offset as u64, &context),
                );
            }
            offset += line.len();
        }
        records
    }
}

impl JsonlTail {
    /// An offline record for a harness reader. No install is involved, so the tenant is synthetic.
    pub fn record(&self, path: &Path, body: &str, offset: u64, context: &FileContext) -> RawRecord {
        let version = context
            .harness_version()
            .map(|version| (envelope::HARNESS_VERSION.to_owned(), version.to_string()));
        let stamped = context
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_owned()));
        RawRecord {
            block: 1,
            offset: 0,
            tenant_id: *TENANT,
            stream: self.stream.clone(),
            resource: version.into_iter().chain(stamped).collect(),
            host: None,
            harness_version: context.harness_version().cloned(),
            signal: RawSignal::Log(RawLog {
                timestamp: DateTime::UNIX_EPOCH,
                event_name: String::new(),
                body: body.to_owned(),
                attributes: BTreeMap::from([
                    (envelope::FILE.to_owned(), path.display().to_string()),
                    (envelope::OFFSET.to_owned(), offset.to_string()),
                ]),
                trace_id: None,
                span_id: None,
            }),
        }
    }
}

static TENANT: LazyLock<TenantId> = LazyLock::new(|| {
    "00000000-0000-4000-8000-000000000001"
        .parse()
        .expect("a valid tenant")
});

/// The files under `root` that `surface` reads, as paths under it, in path order. A folder that
/// isn't there holds none, and one that can't be listed goes to `on_unlisted`.
pub fn files_of(
    surface: &JsonlTail,
    root: &Path,
    mut on_unlisted: impl FnMut(&Path, io::Error),
) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let listed =
            std::fs::read_dir(root.join(&folder)).and_then(Iterator::collect::<io::Result<Vec<_>>>);
        let entries = match listed {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                on_unlisted(&root.join(&folder), error);
                continue;
            }
        };
        for entry in entries {
            let path = folder.join(entry.file_name());
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if surface.can_hold(&path) {
                    folders.push(path);
                }
            } else if surface.matches(&path) {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// A model call scry counts.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CountedCall {
    /// The request id the call is keyed on.
    pub request_id: NativeId,
    /// Its tokens, each under its name in [`TOKEN_NAMES`]; `None` when the harness names no count.
    pub tokens: [Option<u64>; 6],
}

/// What each of [`CountedCall::tokens`] is. Reasoning is a part of the output.
pub const TOKEN_NAMES: [&str; 6] = [
    "input_uncached",
    "cache_read",
    "cache_write_5m",
    "cache_write_1h",
    "output",
    "output_reasoning",
];

/// The rows `normalizers` map `record` to.
fn rows(normalizers: &[Box<dyn Normalizer>], record: &RawRecord) -> Vec<CoreRow> {
    normalizers
        .iter()
        .filter_map(|normalizer| Normalized::new(normalizer.as_ref(), record).rows)
        .flat_map(|rows| rows.into_rows().into_vec())
        .collect()
}

/// The model calls `normalizers` count in `records`, by request id. A call that two records write
/// under one key is counted once, as in the store.
pub fn counted_calls(
    normalizers: &[Box<dyn Normalizer>],
    records: &[RawRecord],
) -> Vec<CountedCall> {
    let mut calls = BTreeMap::new();
    let mut ends = BTreeMap::new();
    for row in records.iter().flat_map(|record| rows(normalizers, record)) {
        match row {
            CoreRow::LlmCall(call) => {
                calls.insert(call.header.event_id, call);
            }
            CoreRow::ClaudeCodeLlmCallEnd(end) => {
                ends.insert(end.header.event_id, end);
            }
            _ => {}
        }
    }
    let mut counted: Vec<CountedCall> = calls
        .into_iter()
        .map(|(id, call)| {
            let end = ends.get(&id);
            let TokenBuckets {
                input_uncached,
                cache_read,
                cache_write_5m,
                cache_write_1h,
                output,
            } = call.tokens;
            CountedCall {
                request_id: call.request_id,
                tokens: [
                    input_uncached,
                    cache_read,
                    cache_write_5m,
                    cache_write_1h,
                    output.or_else(|| end?.output),
                    call.output_reasoning.or_else(|| end?.output_reasoning),
                ],
            }
        })
        .collect();
    counted.sort();
    counted
}

/// The fields of `record` that its kind doesn't declare, when a model call's tokens are read from
/// that kind.
///
/// So a new count is found wherever it stands in the record. Each is the path of the highest
/// undeclared field, which stands for all it holds.
pub fn unknown_usage_fields(inventory: &StreamInventory, record: &RawRecord) -> BTreeSet<String> {
    let declaration = inventory
        .kind_of(record)
        .and_then(|kind| inventory.declaration(&kind));
    let Some(KindDeclaration::Read { fields, .. }) = declaration else {
        return BTreeSet::new();
    };
    let is_output = |field: &Field| field.fate == FieldFate::Column("core_llm_call.output");
    if !fields.iter().any(is_output) {
        return BTreeSet::new();
    }
    fields::highest_undeclared_fields(record, fields).collect()
}

/// Words of the harnesses' formats that no inventory declares, since they are values or parts of a
/// message's content: who wrote a line, what a block holds, how a reply was served and how it ended.
const FORMAT_WORDS: &str = "\
    user assistant system developer human external cli sdk-cli typed sdk scheduled peer unknown \
    task-notification task_notification auto_continuation host_synthetic coordinator harness \
    text thinking redacted_thinking tool_use tool_result tool_reference image document input id \
    is_error tool_use_id signature caller direct source_tool_use_id \
    input_text output_text input_image summary_text reasoning_text encrypted_content annotations \
    Text UserMessage AgentMessage Reasoning call_id arguments namespace collaboration functions \
    cmd command description prompt subagent_type run_in_background file_path task_name message \
    end_turn stop_sequence max_tokens refusal model_context_window_exceeded pause_turn compaction \
    standard priority default flex fast ultrafast batch global us \
    none minimal low medium high xhigh max \
    completed failed declined in_progress async_launched interrupted accept allow deny reject \
    user-rejected permission-rule automode-blocked automode-unavailable automode-parsing-error \
    cancelled started inProgress secs nanos \
    manual auto local session root exec subagent general-purpose Explore \
    <synthetic> \
    modelUsage inputTokens outputTokens thinkingTokens cacheReadInputTokens \
    cacheCreationInputTokens cacheCreationEphemeral5mInputTokens \
    cacheCreationEphemeral1hInputTokens webSearchRequests costUSD \
    web_search_requests web_fetch_requests";
/// The lines Claude Code writes where a person stopped it, which end a turn.
const INTERRUPTIONS: [&str; 2] = [
    "[Request interrupted by user]",
    "[Request interrupted by user for tool use]",
];

/// Replaces every text, path and name of a harness's session files.
///
/// A value stays only when it says nothing about the person: a number, a time, a version, the name
/// of a public model or a built-in tool, or a word of the harness's own format. Equal values get
/// equal replacements, so records that named the same thing still do. A field the harness added to
/// a record that holds a call's tokens keeps its name ([`unknown_usage_fields`]), since a new one
/// there is what a miscount is about.
#[derive(Debug)]
pub struct Replacements {
    /// The words of the format: the record kinds and fields the harness's inventories declare,
    /// its built-in tools and [`FORMAT_WORDS`].
    known: HashSet<String>,
    /// The models anyone can call, by id.
    public_models: HashSet<String>,
    replaced: HashMap<String, String>,
}

impl Replacements {
    /// Replacements for `files` of `harness`. A model keeps its name only when it is one of
    /// `public_models`, with or without a release date: a deployment's own name can name a person's
    /// employer.
    pub fn new(
        harness: &dyn Harness,
        files: &[SessionFile<'_>],
        public_models: impl IntoIterator<Item = String>,
    ) -> Self {
        let normalizers = harness.normalizers();
        let inventories: Vec<&StreamInventory> = normalizers
            .iter()
            .flat_map(|normalizer| normalizer.inputs())
            .map(|input| &*input.inventory)
            .collect();
        let mut known: HashSet<String> = FORMAT_WORDS
            .split_whitespace()
            .chain(INTERRUPTIONS)
            .map(str::to_owned)
            .collect();
        let mut add = |name: &str| {
            let words = name.split(['.', '/', '[', ']']);
            known.extend(words.filter(|word| !word.is_empty()).map(str::to_owned));
        };
        for (kind, declaration) in inventories.iter().flat_map(|inventory| inventory.kinds()) {
            add(kind.as_str());
            if let KindDeclaration::Read { fields, .. } = declaration {
                fields.iter().for_each(|field| add(field.path));
            }
        }
        for record in files.iter().flat_map(|file| file.records(harness)) {
            let of_stream = |inventory: &&&StreamInventory| *inventory.stream() == record.stream;
            if let Some(inventory) = inventories.iter().find(of_stream) {
                // The kind stays even when no inventory declares it, since that is what to report.
                let kind = inventory.kind_of(&record);
                if let Some(kind) = kind.filter(|kind| KIND.is_match(kind.as_str())) {
                    add(kind.as_str());
                }
                for path in unknown_usage_fields(inventory, &record) {
                    add(path.rsplit('.').next().unwrap_or(&path));
                }
            }
            for row in rows(&normalizers, &record) {
                // A category says the harness registers the tool, so its name is no person's.
                if let CoreRow::ToolCall(call) = row
                    && call.kind != ToolKind::Mcp
                    && call.category.is_some()
                {
                    add(call.name.as_str());
                }
            }
        }
        Self {
            known,
            public_models: public_models.into_iter().collect(),
            replaced: HashMap::new(),
        }
    }

    /// `file` with its path and every line replaced. A line that isn't JSON stays one that isn't.
    pub fn file<'a>(&mut self, file: &SessionFile<'a>) -> SessionFile<'a> {
        let text = file
            .text
            .split_inclusive('\n')
            .map(|line| {
                let body = line.trim_end_matches('\n');
                let end = &line[body.len()..];
                let body = match serde_json::from_str(body) {
                    Ok(value) => self.value("", value).to_string(),
                    Err(_) if body.trim().is_empty() => body.to_owned(),
                    Err(_) => format!("{{{}", self.replacement(body)),
                };
                body + end
            })
            .collect();
        SessionFile {
            surface: file.surface,
            path: self.path(file.surface, &file.path),
            text,
        }
    }

    /// `path` with what each `*` of the surface's pattern matched replaced.
    fn path(&mut self, surface: &JsonlTail, path: &Path) -> PathBuf {
        path.components()
            .zip(surface.pattern.split('/'))
            .map(|(component, pattern)| {
                let Component::Normal(name) = component else {
                    return PathBuf::new();
                };
                let name = name.to_string_lossy();
                let Some((prefix, suffix)) = pattern.split_once('*') else {
                    return PathBuf::from(pattern);
                };
                let matched = name
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.split_once(suffix).filter(|_| !suffix.is_empty()))
                    .map_or(&*name, |(matched, _)| matched);
                PathBuf::from(format!("{prefix}{}{suffix}", self.file_name(matched)))
            })
            .collect()
    }

    /// A file name's own part: its ids replaced as they are in the lines, its date kept.
    fn file_name(&mut self, name: &str) -> String {
        let Some(id) = UUID.find(name) else {
            return if name.bytes().all(|byte| byte.is_ascii_digit()) {
                name.to_owned()
            } else {
                self.replacement(name)
            };
        };
        let (before, after) = (&name[..id.start()], &name[id.end()..]);
        let is_date = |part: &str| {
            part.bytes()
                .all(|byte| byte.is_ascii_digit() || b"-T".contains(&byte))
        };
        if is_date(before) && after.is_empty() {
            format!("{before}{}", self.replacement(id.as_str()))
        } else {
            self.replacement(name)
        }
    }

    /// `value`, the value of `key`, replaced.
    fn value(&mut self, key: &str, value: Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(key, text)),
            Value::Array(items) => items
                .into_iter()
                .map(|item| self.value(key, item))
                .collect(),
            Value::Object(entries) => {
                let entries = entries.into_iter().map(|(name, value)| {
                    let value = self.value(&name, value);
                    (self.text(key, name), value)
                });
                Value::Object(entries.collect::<Map<_, _>>())
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => value,
        }
    }

    /// `text`, a value of `key` or the name of an entry of it, replaced unless it may stay.
    pub fn text(&mut self, key: &str, text: String) -> String {
        let is_harmless = text.is_empty()
            || self.known.contains(&text)
            || DateTime::parse_from_rfc3339(&text).is_ok()
            || (key.to_ascii_lowercase().contains("model")
                && self.public_models.contains(&*RELEASE.replace(&text, "")))
            || (key.ends_with("version") && VERSION.is_match(&text));
        if is_harmless {
            return text;
        }
        // A tool's arguments can be JSON inside a string, which a normalizer parses.
        match serde_json::from_str(&text) {
            Ok(inner @ (Value::Object(_) | Value::Array(_))) => self.value(key, inner).to_string(),
            _ => self.replacement(&text),
        }
    }

    /// What `value` is replaced with everywhere.
    fn replacement(&mut self, value: &str) -> String {
        if let Some(known) = self.replaced.get(value) {
            return known.clone();
        }
        let number = self.replaced.len() + 1;
        let replacement = if UUID.find(value).is_some_and(|id| id.len() == value.len()) {
            // The version and a version 7's time stay, since Codex orders its ids by them.
            let time = if value.as_bytes()[14] == b'7' {
                &value[..13]
            } else {
                "00000000-0000"
            };
            format!("{time}-{}000-8000-{number:012x}", &value[14..15])
        } else if DIGEST.is_match(value) {
            format!("{number:0width$x}", width = value.len())
        } else if let Some(path) = value.strip_prefix("file://") {
            format!("file://{}", self.replacement(path))
        } else if value.starts_with('/') {
            format!("/path-{number}")
        } else {
            format!("text-{number}")
        };
        self.replaced.insert(value.to_owned(), replacement.clone());
        replacement
    }
}

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a valid pattern")
}

static UUID: LazyLock<Regex> =
    LazyLock::new(|| pattern("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"));
static DIGEST: LazyLock<Regex> = LazyLock::new(|| pattern("^[0-9a-f]{40,128}$"));
static KIND: LazyLock<Regex> = LazyLock::new(|| pattern("^[a-zA-Z_/-]{1,80}$"));
static VERSION: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\d+\.\d+\.\d+$"));
/// What can follow a model's id in its name: a release date and the size of its context window.
static RELEASE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(-\d{8}|-\d{4}-\d{2}-\d{2})?(\[1m\])?$"));
