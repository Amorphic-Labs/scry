//! Fixed inputs. Reconstruct the histories in memory so a change to either side fails the test.

use std::fs;
use std::path::Path;

use scry_known_totals::{Harness, History, Trouble};
use serde_json::{Value, json};

fn cases(harness: Harness) -> [Trouble; 10] {
    let specific = match harness {
        Harness::ClaudeCode => [Trouble::Advisor, Trouble::PlaceholderOutput],
        Harness::Codex => [Trouble::OlderRelease, Trouble::MissingUsageRecords],
    };
    [
        Trouble::Subagent,
        Trouble::Resume,
        Trouble::ModelChange,
        Trouble::Fork,
        Trouble::ForkedSubagent,
        Trouble::UnmarkedFork,
        Trouble::ClockStep,
        Trouble::DecimalCounts,
        specific[0],
        specific[1],
    ]
}

fn notes(history: &History) -> Value {
    let mut notes = json!({});
    for (session, total) in history.totals() {
        let lines: Vec<_> = history
            .calls
            .iter()
            .filter(|call| call.session == session)
            .map(|call| json!([history.files[call.file].path, call.line]))
            .collect();
        notes[session] = json!({
            "rule": "Count each listed reply once at its final line. Sum its requests at their model prices on that day. Reasoning is part of output.",
            "file_and_line": lines,
            "calls": total.calls,
            "input_uncached": total.tokens.input_uncached,
            "cache_read": total.tokens.cache_read,
            "cache_write_5m": total.tokens.cache_write_5m,
            "cache_write_1h": total.tokens.cache_write_1h,
            "output": total.tokens.output,
            "reasoning": total.reasoning,
            "nano_usd": total.cost_nano_usd
        });
    }
    notes
}

#[test]
fn the_files_and_their_totals_still_match_the_calls_chosen_before_writing() {
    for harness in Harness::ALL {
        for (seed, trouble) in [1, 2, 43, 4, 5, 6, 27, 28, 9, 10]
            .into_iter()
            .zip(cases(harness))
        {
            let history = History::invent(harness, &[trouble], seed);
            let root = Path::new("tests/corpus")
                .join(harness.as_str())
                .join(seed.to_string());
            for file in &history.files {
                let path = root.join(&file.path);
                let bytes = fs::read(&path).expect("a fixed session file");
                assert!(bytes == file.bytes, "{} changed", path.display());
            }
            let totals: Value =
                serde_json::from_slice(&fs::read(root.join("totals.json")).expect("notes"))
                    .expect("totals");
            assert_eq!(totals, notes(&history), "{harness:?} {trouble:?}");
        }
    }
}

#[test]
fn planner_steps_and_completed_turns_add_up_to_their_notes() {
    for name in ["antigravity", "grok-build"] {
        let root = Path::new("tests/corpus").join(name);
        let notes: Value =
            serde_json::from_slice(&fs::read(root.join("totals.json")).expect("notes"))
                .expect("totals");
        for index in 1..=5 {
            let file = format!("{index}.jsonl");
            let bytes = fs::read_to_string(root.join(&file)).expect("a fixed session");
            let mut sums = [0; 6];
            for line in bytes.lines() {
                let record: Value = serde_json::from_str(line).expect("a session line");
                let update = &record["params"]["update"];
                let counts = if record["type"] == "PLANNER_RESPONSE" {
                    let get = |key: &str| record[key].as_u64().expect("a planner count");
                    [
                        1,
                        get("input_tokens"),
                        get("cache_read_tokens"),
                        0,
                        get("output_tokens"),
                        0,
                    ]
                } else if update["sessionUpdate"] == "turn_completed" {
                    let get = |key: &str| update["usage"][key].as_u64().expect("a turn count");
                    let read = get("cachedReadTokens");
                    let write = get("cacheCreationTokens");
                    [
                        get("modelCalls"),
                        get("inputTokens") - read - write,
                        read,
                        write,
                        get("outputTokens"),
                        get("reasoningTokens"),
                    ]
                } else {
                    continue;
                };
                for (sum, count) in sums.iter_mut().zip(counts) {
                    *sum += count;
                }
            }
            let note = &notes[&file];
            assert!(note["rule"].as_str().is_some_and(|rule| !rule.is_empty()));
            let expected = ["calls", "input", "read", "write", "output", "reasoning"].map(|key| {
                if name == "antigravity" && matches!(key, "write" | "reasoning") {
                    assert!(note.get(key).is_none());
                    0
                } else {
                    note[key].as_u64().expect("a total")
                }
            });
            assert_eq!(sums, expected, "{name}/{file}");
        }
    }
}

#[test]
fn the_fixed_files_have_clean_line_endings() {
    fn check(folder: &Path) {
        for entry in fs::read_dir(folder).expect("a corpus folder") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                check(&path);
                continue;
            }
            let text = fs::read_to_string(&path).expect("a fixed file");
            assert!(
                text.ends_with('\n') && !text.ends_with("\n\n"),
                "{}",
                path.display()
            );
            assert!(
                !text.contains('\r') && text.lines().all(|line| line.trim_end() == line),
                "{}",
                path.display()
            );
        }
    }
    check(Path::new("tests/corpus"));
}
