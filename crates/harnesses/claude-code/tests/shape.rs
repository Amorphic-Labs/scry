//! The real shape check: walks this machine's Claude Code transcripts and prints each record
//! type and each key path with its count, never a value, then fails on a record type the
//! committed fixtures don't cover. Run it with
//! `cargo test -p scry-harness-claude-code --test shape -- --ignored --nocapture` and keep its
//! output out of the repository.
//!
//! A record type is a line's `type`, with its `subtype` after a slash when it has one
//! (`system/compact_boundary`). Attachment kinds are listed too, without failing. A key that
//! reads as data rather than a name (a file path, a model name or a tool-use id used as a map
//! key) prints as `<key>`. A short data key without digits can still print, which is why the
//! output stays out of the repository.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// How deep key paths go.
const MAX_DEPTH: usize = 4;

/// Counts over a set of transcript files.
#[derive(Default)]
struct Shape {
    files: usize,
    unparsed_lines: usize,
    /// Lines before their file's first line that names a `version`.
    lines_before_version: usize,
    record_types: BTreeMap<String, usize>,
    key_paths: BTreeMap<(String, String), usize>,
    attachment_kinds: BTreeMap<String, usize>,
}

impl Shape {
    fn add_file(&mut self, path: &Path) {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        self.files += 1;
        let mut has_version = false;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let Ok(Value::Object(record)) = serde_json::from_str::<Value>(line) else {
                self.unparsed_lines += 1;
                continue;
            };
            has_version |= record.get("version").is_some_and(Value::is_string);
            if !has_version {
                self.lines_before_version += 1;
            }
            let record_type = record_type(&record);
            *self.record_types.entry(record_type.clone()).or_default() += 1;
            let kind = record
                .get("attachment")
                .and_then(|attachment| attachment.get("type")?.as_str());
            if let Some(kind) = kind {
                *self.attachment_kinds.entry(type_name(kind)).or_default() += 1;
            }
            for path in key_paths(&record) {
                *self
                    .key_paths
                    .entry((record_type.clone(), path))
                    .or_default() += 1;
            }
        }
    }
}

/// `type`, with `/subtype` when the line has one.
fn record_type(record: &Map<String, Value>) -> String {
    let kind = record
        .get("type")
        .and_then(Value::as_str)
        .map_or("<none>".to_owned(), type_name);
    match record.get("subtype").and_then(Value::as_str) {
        Some(subtype) => format!("{kind}/{}", type_name(subtype)),
        None => kind,
    }
}

/// `name` when it reads as one of Claude Code's type names (`api-request`,
/// `stop_hook_summary`), else `<type>`.
fn type_name(name: &str) -> String {
    let is_type_name = name.len() <= 40
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if is_type_name {
        name.to_owned()
    } else {
        "<type>".to_owned()
    }
}

/// `key` when it reads as a field name, else `<key>`. A name is an identifier whose
/// `_`-separated words are short or free of digits; a long word with a digit is an id, as in
/// `toolu_01ABCdef…`, while `ephemeral_1h_input_tokens` stays a name.
fn key_name(key: &str) -> String {
    let is_identifier = key.len() <= 40
        && key.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let is_id = key
        .split('_')
        .any(|word| word.len() >= 8 && word.contains(|c: char| c.is_ascii_digit()));
    if is_identifier && !is_id {
        key.to_owned()
    } else {
        "<key>".to_owned()
    }
}

/// The key paths under `record`, arrays as `[]`, to `MAX_DEPTH` levels.
fn key_paths(record: &Map<String, Value>) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    object_paths(&mut paths, record, "", 1);
    paths
}

fn object_paths(
    paths: &mut BTreeSet<String>,
    object: &Map<String, Value>,
    prefix: &str,
    depth: usize,
) {
    for (key, value) in object {
        let path = format!("{prefix}{}", key_name(key));
        nested_paths(paths, value, &path, depth);
        paths.insert(path);
    }
}

fn nested_paths(paths: &mut BTreeSet<String>, value: &Value, path: &str, depth: usize) {
    if depth >= MAX_DEPTH {
        return;
    }
    match value {
        Value::Object(object) => object_paths(paths, object, &format!("{path}."), depth + 1),
        Value::Array(items) => {
            for item in items {
                nested_paths(paths, item, &format!("{path}[]"), depth);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// The transcript files of every surface under `projects`: `*/*.jsonl`, `*/*/subagents/*.jsonl`
/// and `*/*/subagents/workflows/*/agent-*.jsonl`.
fn transcripts(projects: &Path) -> Vec<PathBuf> {
    let folders = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.path()))
            .collect()
    };
    let is_jsonl = |path: &PathBuf| {
        path.extension()
            .is_some_and(|extension| extension == "jsonl")
            && !path.ends_with("journal.jsonl")
    };
    let mut files = Vec::new();
    for project in folders(projects) {
        for entry in folders(&project) {
            if entry.is_dir() {
                let subagents = entry.join("subagents");
                let mut agent_folders = folders(&subagents.join("workflows"));
                agent_folders.push(subagents);
                files.extend(
                    agent_folders
                        .iter()
                        .flat_map(|folder| folders(folder))
                        .filter(is_jsonl),
                );
            } else if is_jsonl(&entry) {
                files.push(entry);
            }
        }
    }
    files.sort();
    files
}

fn shape_of(projects: &Path) -> Shape {
    let mut shape = Shape::default();
    for file in transcripts(projects) {
        shape.add_file(&file);
    }
    shape
}

fn fixture_projects() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/config/projects")
}

#[test]
fn the_fixtures_shape_covers_the_surfaces() {
    let shape = shape_of(&fixture_projects());
    assert_eq!(shape.files, 3);
    assert_eq!(shape.unparsed_lines, 0);
    assert!(
        !shape.record_types.contains_key("<none>"),
        "a line without a type"
    );
    for record_type in [
        "system/compact_boundary",
        "api-request",
        "fork-context-ref",
        "frame-link",
        "system/informational",
        "system/model_refusal_no_fallback",
    ] {
        assert!(
            shape.record_types.contains_key(record_type),
            "{record_type}"
        );
    }
    // The keys nearly every real assistant line carries.
    for path in [
        "message.usage.cache_creation.ephemeral_1h_input_tokens",
        "message.usage.speed",
        "message.usage.server_tool_use.web_search_requests",
        "message.usage.iterations[].type",
        "message.usage.output_tokens_details.thinking_tokens",
        "requestedModel",
        "effort",
        "isApiErrorMessage",
    ] {
        assert!(
            shape
                .key_paths
                .contains_key(&("assistant".to_owned(), path.to_owned())),
            "{path}"
        );
    }
}

#[test]
fn a_key_that_reads_as_data_prints_as_a_placeholder() {
    let cases = [
        ("input_tokens", "input_tokens"),
        ("ephemeral_1h_input_tokens", "ephemeral_1h_input_tokens"),
        ("sourceToolAssistantUUID", "sourceToolAssistantUUID"),
        ("utf8", "utf8"),
        ("toolu_01ABCdefGHIjklMNOpqr", "<key>"),
        ("msg_01XyZabc123", "<key>"),
        ("a1b2c3d4", "<key>"),
        ("/work/demo", "<key>"),
        ("claude-opus-5-5", "<key>"),
        ("", "<key>"),
    ];
    for (key, printed) in cases {
        assert_eq!(key_name(key), printed, "{key:?}");
    }
}

#[test]
#[ignore = "reads this machine's ~/.claude/projects; run by hand"]
#[expect(
    clippy::print_stdout,
    reason = "the check's report: counts and key names only"
)]
fn real_transcripts_hold_only_record_types_the_fixtures_cover() {
    let config = std::env::var_os("CLAUDE_CONFIG_DIR").map_or_else(
        || PathBuf::from(std::env::var_os("HOME").expect("HOME is set")).join(".claude"),
        PathBuf::from,
    );
    let real = shape_of(&config.join("projects"));
    let fixture = shape_of(&fixture_projects());

    println!(
        "files {}, unparsed lines {}, lines before their file's first version {}",
        real.files, real.unparsed_lines, real.lines_before_version
    );
    println!("\nrecord types");
    for (record_type, count) in &real.record_types {
        let covered = if fixture.record_types.contains_key(record_type) {
            ""
        } else {
            "  NOT IN FIXTURES"
        };
        println!("{count:>9} {record_type}{covered}");
    }
    println!("\nattachment kinds");
    for (kind, count) in &real.attachment_kinds {
        println!("{count:>9} {kind}");
    }
    println!("\nkey paths");
    for ((record_type, path), count) in &real.key_paths {
        println!("{count:>9} {record_type} {path}");
    }

    let uncovered: Vec<&String> = real
        .record_types
        .keys()
        .filter(|record_type| !fixture.record_types.contains_key(*record_type))
        .collect();
    assert!(
        uncovered.is_empty(),
        "record types the fixtures don't cover: {uncovered:?}"
    );
}
