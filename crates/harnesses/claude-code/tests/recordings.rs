//! Recorded sessions of each version, which `just record` makes with a stand-in for the model's
//! API: scry reads every record and counts the replies the session files hold as they were sent.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use scry_harness_claude_code::ClaudeCode;
use scry_pipeline::Harness;
use scry_pipeline::fixture::counted_calls;
use scry_pipeline::test_util::{
    recorded_files, recorded_scenarios, recording_problems, rows, write_changed, write_recording,
};
use scry_schema::{CoreRow, Owner, SessionId};
use serde_json::Value;

fn committed() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recordings")
}

fn problems(recordings: &Path) -> Vec<String> {
    let mut problems = recording_problems(&ClaudeCode::default(), recordings);
    problems.extend(total_problems(recordings));
    problems
}

fn assert_read_in_full(recordings: &Path) {
    let problems = problems(recordings);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The replies the stand-in sent in `scenario`, whether a session file holds them or not.
fn sent_in(scenario: &Path) -> Vec<Value> {
    let replies = std::fs::read_to_string(scenario.join("replies.jsonl")).expect("reads");
    let replies = replies.lines();
    replies
        .map(|line| serde_json::from_str(line).expect("JSON"))
        .collect()
}

/// Each count of Claude Code's own total, under the stand-in's name for it.
const TOTALS: [(&str, &str); 7] = [
    ("input_uncached", "inputTokens"),
    ("cache_read", "cacheReadInputTokens"),
    ("output", "outputTokens"),
    ("output_reasoning", "thinkingTokens"),
    ("cache_write", "cacheCreationInputTokens"),
    ("cache_write_5m", "cacheCreationEphemeral5mInputTokens"),
    ("cache_write_1h", "cacheCreationEphemeral1hInputTokens"),
];

/// The scenarios whose last `cost-state` differs from the replies Claude Code includes in it.
///
/// That total also holds the calls no line of a transcript names
/// ([`only_the_calls_for_titles_and_compactions_have_no_line`]). So when it is every reply sent and
/// each recorded reply is counted, what it holds past those is exactly the calls without a line,
/// which scry counts from it (scry-query's call lines).
fn total_problems(recordings: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    for scenario in recorded_scenarios(recordings) {
        let harness = ClaudeCode::default();
        let files = recorded_files(&harness, &scenario);
        // Each total goes on from the one before, also in a resumed or forked session.
        let last = files
            .iter()
            .flat_map(|file| file.text.lines())
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["type"] == "cost-state")
            .map(|line| TOTALS.map(|(_, field)| total(&line["modelUsage"], field)))
            .max();
        // A killed agent never gets to write one.
        if scenario.ends_with("killed") && last.is_none() {
            continue;
        }
        // Older cost-state records combine cache lifetimes and omit interrupted calls.
        // The transcript checks still require both lifetimes and every interrupted input.
        let patch = scenario
            .parent()
            .and_then(Path::file_name)
            .and_then(|version| version.to_str()?.strip_prefix("2.1.")?.parse::<u32>().ok());
        let mut replies = sent_in(&scenario);
        if patch.is_some_and(|p| p <= 325) {
            replies.retain(|reply| reply["kind"] != "cut");
        }
        let totals = if patch.is_some_and(|p| p <= 310) {
            &TOTALS[..5]
        } else {
            &TOTALS[..]
        };
        for (at, &(name, field)) in totals.iter().enumerate() {
            let counts = replies.iter().map(|reply| {
                let tokens = &reply["tokens"];
                if name == "cache_write" {
                    Some(tokens["cache_write_5m"].as_u64()? + tokens["cache_write_1h"].as_u64()?)
                } else {
                    tokens[name].as_u64()
                }
            });
            let sent: u64 = counts.clone().flatten().sum();
            let total = last.map(|last| last[at]);
            // Claude Code estimates the count of a reply that ended before naming it.
            let is_estimated = counts.clone().any(|count| count.is_none());
            if total != Some(sent) && !(is_estimated && total > Some(sent)) {
                problems.push(format!(
                    "claude-code {}: {sent} {name} were sent, and its own {field} is {total:?}",
                    scenario
                        .strip_prefix(recordings)
                        .expect("under it")
                        .display(),
                ));
            }
        }
    }
    problems
}

/// The sum of `field` over the models of a `cost-state`'s `model_usage`.
fn total(model_usage: &Value, field: &str) -> u64 {
    let models = model_usage.as_object().into_iter().flatten();
    models.filter_map(|(_, usage)| usage[field].as_u64()).sum()
}

#[test]
fn every_recording_is_read_in_full() {
    assert_read_in_full(&committed());
}

/// Each side of a fork asks once. Without a marker the fork also writes the original's
/// call under its own session. The first file wins in one scan and separate scans can count both.
#[test]
fn only_unmarked_forks_claim_the_originals_call() {
    let harness = ClaudeCode::default();
    let normalizers = harness.normalizers();
    let unmarked = ["2.1.302", "2.1.310", "2.1.316", "2.1.319", "2.1.325"];
    for scenario in recorded_scenarios(&committed()) {
        if !(scenario.ends_with("fork") || scenario.ends_with("script")) {
            continue;
        }
        // Count by the session that would be charged. A copy can supply the original's
        // call even when the original file is gone.
        let mut claims = BTreeMap::new();
        let mut per_file = Vec::new();
        for file in recorded_files(&harness, &scenario) {
            let native = harness.file_session(&file.path).expect("a session file");
            let session = SessionId::derive(Owner::Harness(&harness.def().kind), &[&native]);
            let mut last = None;
            let records = file.records(&harness);
            per_file.push(counted_calls(&normalizers, &records).len());
            for record in &records {
                for row in rows(&normalizers, record) {
                    if let CoreRow::LlmCall(call) = row {
                        last = Some(call.step.session_id);
                        claims
                            .entry(call.step.session_id)
                            .or_insert_with(BTreeSet::new)
                            .insert(call.request_id);
                    }
                }
            }
            assert_eq!(last, Some(session), "{}", scenario.display());
        }
        // Interactive forks retain a billable copy even if only the fork survives.
        per_file.sort_unstable();
        let written = if scenario.ends_with("fork") {
            [1, 2]
        } else {
            [1, 1]
        };
        assert_eq!(per_file, written, "{}", scenario.display());
        let mut counts: Vec<_> = claims.values().map(BTreeSet::len).collect();
        counts.sort_unstable();
        let claims_copy = unmarked
            .iter()
            .any(|version| scenario.ends_with(Path::new(version).join("fork")));
        let expected = if claims_copy { [1, 2] } else { [1, 1] };
        assert_eq!(counts, expected, "{}", scenario.display());
    }
}

/// Claude Code writes no line for the call that names a session or sums one up for a compaction, so
/// scry knows them only as what Claude Code's own total holds past the listed calls. This fails once
/// it leaves out others, or starts to write these.
#[test]
fn only_the_calls_for_titles_and_compactions_have_no_line() {
    let missed: BTreeSet<String> = recorded_scenarios(&committed())
        .iter()
        .filter(|scenario| !scenario.ends_with("killed"))
        .flat_map(|scenario| sent_in(scenario))
        .filter(|reply| reply["is_recorded"] == false)
        .map(|reply| reply["kind"].as_str().expect("a kind").to_owned())
        .collect();
    assert_eq!(missed, ["compaction", "side"].map(str::to_owned).into());
}

/// Keeps the recordings in the folder `SCRY_RECORDINGS` names, with their texts replaced, and checks
/// both them and what it kept.
#[test]
#[ignore = "`just record` runs it on the recording it made"]
fn a_new_recording_is_read_in_full() {
    let made = PathBuf::from(std::env::var_os("SCRY_RECORDINGS").expect("SCRY_RECORDINGS is set"));
    for version in std::fs::read_dir(&made).expect("the recordings list") {
        let version = version.expect("a version's folder");
        let kept = committed().join(version.file_name());
        write_recording(&ClaudeCode::default(), &version.path(), &kept);
    }
    assert_read_in_full(&made);
    assert_read_in_full(&committed());
}

/// What is found in the copy of `scenario` whose session files hold `new` in place of `old`.
fn problems_after(scenario: &str, old: &str, new: &str) -> Vec<String> {
    let copy = tempfile::tempdir().expect("a folder");
    let (from, to) = (committed().join(scenario), copy.path().join(scenario));
    write_changed(&ClaudeCode::default(), &from, &to, old, new);
    problems(copy.path())
}

#[test]
fn whatever_scry_would_miss_is_named() {
    let cases = [
        (
            "2.1.358/reply",
            r#""type":"mode""#,
            r#""type":"novel""#,
            "(novel) is Unmapped",
        ),
        (
            "2.1.358/reply",
            r#""speed":"#,
            r#""novel_tokens":1,"speed":"#,
            "has the unknown field message.usage.novel_tokens",
        ),
        (
            "2.1.358/reply",
            r#""usage":{"#,
            r#""billed":{"novel_tokens":1},"usage":{"#,
            "has the unknown field message.billed",
        ),
        (
            "2.1.358/reply",
            r#""outputTokens":215"#,
            r#""outputTokens":216"#,
            "215 output were sent, and its own outputTokens is Some(216)",
        ),
        (
            "2.1.302/reply",
            r#""cacheCreationInputTokens":240"#,
            r#""cacheCreationInputTokens":241"#,
            "240 cache_write were sent, and its own cacheCreationInputTokens is Some(241)",
        ),
        (
            "2.1.358/tools",
            r#""tool_use_id":"#,
            r#""novel_id":"#,
            "called and not read with its result: Edit",
        ),
    ];
    for (scenario, old, new, problem) in cases {
        let found = problems_after(scenario, old, new);
        let place = format!("claude-code {scenario}: ");
        assert!(
            found.iter().all(|line| line.starts_with(&place))
                && found.iter().any(|line| line.ends_with(problem)),
            "{problem}: {found:#?}"
        );
    }
}

#[test]
fn a_changed_count_and_an_unread_text_are_each_named() {
    let starts_after = |old: &str, new: &str| -> Vec<String> {
        problems_after("2.1.358/reply", old, new)
            .iter()
            .filter_map(|line| Some(line.split(": ").nth(1)?.to_owned()))
            .collect()
    };
    assert_eq!(
        starts_after(r#""output_tokens":42"#, r#""output_tokens":43"#),
        ["sent and not counted", "counted and not sent"]
    );
    assert_eq!(
        starts_after(r#""type":"text"}]"#, r#""type":"novel"}]"#),
        ["sent and not read as a message"; 2]
    );
}

#[test]
fn interrupted_input_counts_even_when_the_session_total_omits_it() {
    let found = problems_after(
        "2.1.302/interrupted",
        r#""input_tokens":12"#,
        r#""input_tokens":13"#,
    );
    assert!(
        found
            .iter()
            .any(|line| line.contains("sent and not counted")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|line| line.contains("counted and not sent")),
        "{found:?}"
    );
}
