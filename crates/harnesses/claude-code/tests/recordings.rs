//! Recorded sessions of each version, which `just record` makes with a stand-in for the model's
//! API: scry reads every record and counts the replies the session files hold as they were sent.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use scry_harness_claude_code::ClaudeCode;
use scry_pipeline::test_util::{
    recorded_files, recorded_scenarios, recording_problems, write_changed, write_recording,
};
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
const TOTALS: [(&str, &str); 6] = [
    ("input_uncached", "inputTokens"),
    ("cache_read", "cacheReadInputTokens"),
    ("cache_write_5m", "cacheCreationEphemeral5mInputTokens"),
    ("cache_write_1h", "cacheCreationEphemeral1hInputTokens"),
    ("output", "outputTokens"),
    ("output_reasoning", "thinkingTokens"),
];

/// The scenarios whose last `cost-state`, Claude Code's own total of a session's tokens, isn't
/// every reply the stand-in sent.
///
/// That total also holds the calls no line of a transcript names, which scry doesn't count
/// ([`scry_misses_only_the_calls_for_titles_and_compactions`]). So when it is every reply sent and
/// each recorded reply is counted, scry falls short of Claude Code by exactly those calls.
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
        let replies = sent_in(&scenario);
        for (at, (name, field)) in TOTALS.into_iter().enumerate() {
            let counts = replies.iter().map(|reply| reply["tokens"][name].as_u64());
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

/// Claude Code writes no line for the call that names a session or sums one up for a compaction, so
/// scry counts fewer tokens than Claude Code's own total. This fails once it leaves out others, or
/// starts to write these.
#[test]
fn scry_misses_only_the_calls_for_titles_and_compactions() {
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
