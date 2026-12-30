//! The real shape check: walks this machine's Codex rollouts, prints each record type and key
//! path with its count, never a value, and fails on a record type the fixtures don't cover.
//! Run by hand, keeping the output out of the repository:
//! `cargo test -p scry-harness-codex --test shape -- --ignored --nocapture > .context/codex-shape.txt`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use scry_harness_codex::{Codex, Fixture};
use scry_pipeline::{Harness, JsonlTail, Roots, SurfaceSpec, is_compressed};
use serde_json::Value;

/// A rollout line's record type: its `type`, and its payload's `type` when it has one.
fn record_type(line: &Value) -> String {
    let kind = line["type"].as_str().unwrap_or("<no type>");
    match line["payload"]["type"].as_str() {
        Some(payload) => format!("{kind}/{payload}"),
        None => kind.to_owned(),
    }
}

/// A key's path under its object's `path`.
fn field_path(path: &str, key: &str) -> String {
    format!("{path}.{key}")
}

/// The path an array's elements share under the array's `path`.
fn item_path(path: &str) -> String {
    format!("{path}[]")
}

/// Every key path in `line`, to the report's depth.
fn key_paths(line: &Value) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    add_key_paths(&mut paths, line, "", DEPTH);
    paths
}

fn add_key_paths(paths: &mut BTreeSet<String>, value: &Value, path: &str, depth: usize) {
    match value {
        Value::Object(fields) if depth > 0 => {
            for (key, field) in fields {
                let path = field_path(path, key);
                add_key_paths(paths, field, &path, depth - 1);
                paths.insert(path);
            }
        }
        Value::Array(items) if depth > 0 => {
            for item in items {
                add_key_paths(paths, item, &item_path(path), depth - 1);
            }
        }
        _ => {}
    }
}

/// Adds one to `counts` for every key path under `value` with its JSON type, to `depth` levels.
/// A key whose path isn't in `known`, the fixture's paths for the record type, reads `<key>`, so
/// no key from a real file reaches the report, a file path or an id used as a key included.
fn count_paths(
    counts: &mut BTreeMap<String, u64>,
    value: &Value,
    path: &str,
    depth: usize,
    known: &BTreeSet<String>,
) {
    let kind = match value {
        Value::Object(fields) if depth > 0 => {
            for (key, field) in fields {
                let named = field_path(path, key);
                let path = if known.contains(&named) {
                    named
                } else {
                    field_path(path, "<key>")
                };
                count_paths(counts, field, &path, depth - 1, known);
            }
            return;
        }
        Value::Array(items) if depth > 0 => {
            for item in items {
                count_paths(counts, item, &item_path(path), depth - 1, known);
            }
            "array"
        }
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    *counts.entry(format!("{path}: {kind}")).or_default() += 1;
}

/// The depth the report walks to.
const DEPTH: usize = 4;

/// The fixture's key paths per record type.
fn fixture_paths(fixture: &Fixture) -> BTreeMap<String, BTreeSet<String>> {
    let mut known: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for line in fixture.rollouts.values().flat_map(|text| text.lines()) {
        let line: Value = serde_json::from_str(line).expect("a fixture line is JSON");
        known
            .entry(record_type(&line))
            .or_default()
            .extend(key_paths(&line));
    }
    known
}

/// The files under `folder`, a folder under `root`, that `surface` matches, in path order.
fn matching(root: &Path, folder: &Path, surface: &JsonlTail) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .flat_map(|path| {
            let relative = path.strip_prefix(root).expect("under the root");
            if path.is_file() && surface.matches(relative) {
                vec![path]
            } else if path.is_dir() && surface.can_hold(relative) {
                matching(root, &path, surface)
            } else {
                Vec::new()
            }
        })
        .collect()
}

/// A rollout's text, decoded when Codex compressed it.
fn rollout_text(file: &Path) -> String {
    let bytes = fs::read(file).expect("a readable rollout");
    let bytes = if is_compressed(file) {
        zstd::decode_all(bytes.as_slice()).expect("a valid compressed rollout")
    } else {
        bytes
    };
    String::from_utf8(bytes).expect("a UTF-8 rollout")
}

/// Every rollout the Codex harness's tailed surfaces match on the site `roots` describes.
fn rollout_files(roots: &Roots) -> Vec<PathBuf> {
    let codex = Codex::default();
    let def = codex.def();
    def.surfaces
        .iter()
        .filter_map(|surface| match surface {
            SurfaceSpec::JsonlTail(surface) => Some(surface),
            SurfaceSpec::Otlp(_) | SurfaceSpec::Hook(_) => None,
        })
        .flat_map(|surface| {
            let root = roots.resolve(&(&def.kind).into(), &surface.root);
            matching(&root, &root, surface)
        })
        .collect()
}

#[test]
#[ignore = "reads this machine's ~/.codex; run by hand"]
#[expect(clippy::print_stdout, reason = "the shape report is the test's output")]
fn real_rollouts_hold_only_record_types_the_fixtures_cover() {
    let home = std::env::var_os("HOME").expect("HOME is set");
    let roots = Roots::new(PathBuf::from(home), |name| std::env::var_os(name), None);

    // The record types and key paths the fixture generator writes.
    let known = fixture_paths(&Fixture::new(PathBuf::from("/codex-home")));
    let none = BTreeSet::new();

    let files = rollout_files(&roots);
    let mut types: BTreeMap<String, (u64, BTreeMap<String, u64>)> = BTreeMap::new();
    let mut unparsed = 0_u64;
    for file in &files {
        let text = rollout_text(file);
        for line in text.lines() {
            let Ok(line) = serde_json::from_str::<Value>(line) else {
                unparsed += 1;
                continue;
            };
            let kind = record_type(&line);
            let fixture_keys = known.get(&kind).unwrap_or(&none);
            let (count, paths) = types.entry(kind).or_default();
            *count += 1;
            count_paths(paths, &line, "", DEPTH, fixture_keys);
        }
    }

    println!("{} rollout files, {unparsed} unparsed lines", files.len());
    for (record_type, (count, paths)) in &types {
        println!("{record_type} {count}");
        for (path, count) in paths {
            println!("  {path} {count}");
        }
    }
    let uncovered: Vec<&String> = types
        .keys()
        .filter(|kind| !known.contains_key(*kind))
        .collect();
    assert!(
        uncovered.is_empty(),
        "record types no fixture covers: {uncovered:?}"
    );
}

#[test]
fn only_a_key_the_fixture_has_reaches_the_report() {
    let known = fixture_paths(&Fixture::new(PathBuf::from("/codex-home")));
    let known = &known["event_msg/item_completed"];
    // Keys that are data: a path, a name that reads like a field, and an id.
    let line: Value = serde_json::from_str(
        r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"changes":{
            "/users/someone/notes.txt":{"type":"add"},"private-client":{"type":"add"},
            "c0ffee00-0000-7000-8000-000000000001":{"type":"add"}}}}}"#,
    )
    .expect("JSON");
    let mut counts = BTreeMap::new();
    count_paths(&mut counts, &line, "", DEPTH, known);
    assert_eq!(
        counts,
        BTreeMap::from([
            (".payload.item.<key>.<key>: object".to_owned(), 3),
            (".payload.turn_id: string".to_owned(), 1),
            (".payload.type: string".to_owned(), 1),
            (".type: string".to_owned(), 1),
        ])
    );
}

#[test]
fn the_walk_finds_each_rollout_the_surfaces_declare() {
    let dir = tempfile::tempdir().expect("tempdir");
    // A worktree site resolves Codex's home to `<worktree>/codex`.
    let fixture = Fixture::new(dir.path().join("codex"));
    fixture.write_rollouts().expect("writes");
    for stray in [
        "sessions/2000/01/01/notes.txt",
        "archived_sessions/other.jsonl",
        "archived_sessions/rollout-old.jsonl.gz",
    ] {
        fs::write(fixture.home.join(stray), "{}").expect("writes");
    }
    // A rollout Codex compressed once it went untouched for a week.
    let compressed = fixture
        .home
        .join("archived_sessions/rollout-2000-01-01T00-00-00-cold.jsonl.zst");
    fs::write(
        &compressed,
        zstd::encode_all(&b"{}\n"[..], 0).expect("compresses"),
    )
    .expect("writes");
    let roots = Roots::new(dir.path().to_owned(), |_| None, Some(dir.path().to_owned()));
    let mut found = rollout_files(&roots);
    found.sort();
    let mut expected: Vec<PathBuf> = fixture
        .rollouts
        .keys()
        .map(|path| fixture.home.join(path))
        .chain([compressed.clone()])
        .collect();
    expected.sort();
    assert_eq!(found, expected);
    assert_eq!(rollout_text(&compressed), "{}\n");

    // A live rollout Codex moves to the archive is found at its new path.
    let live = expected
        .iter()
        .find(|path| path.starts_with(fixture.home.join("sessions")))
        .expect("a live rollout");
    let archived = fixture
        .home
        .join("archived_sessions")
        .join(live.file_name().expect("a file name"));
    fs::rename(live, &archived).expect("moves");
    let found = rollout_files(&roots);
    assert!(
        found.contains(&archived) && !found.contains(live),
        "{found:?}"
    );
}
