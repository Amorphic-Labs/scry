//! Recorded sessions of each version, which `just record` makes with a stand-in for the model's
//! API: scry reads every record and counts the replies the session files hold as they were sent.

use std::path::{Path, PathBuf};

use scry_harness_codex::Codex;
use scry_pipeline::test_util::{recording_problems, write_changed, write_recording};

fn committed() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recordings")
}

fn assert_read_in_full(recordings: &Path) {
    let problems = recording_problems(&Codex::default(), recordings);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn every_recording_is_read_in_full() {
    assert_read_in_full(&committed());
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
        write_recording(&Codex::default(), &version.path(), &kept);
    }
    assert_read_in_full(&made);
    assert_read_in_full(&committed());
}

#[test]
fn an_unknown_field_beside_a_calls_tokens_is_named() {
    let scenario = "0.180.0/reply";
    for (old, new, field) in [
        ("turn_token_usage", "novel_tokens", "payload.novel_tokens"),
        (
            "last_token_usage",
            "billed_tokens",
            "payload.info.billed_tokens",
        ),
    ] {
        let copy = tempfile::tempdir().expect("a folder");
        let (from, to) = (committed().join(scenario), copy.path().join(scenario));
        let (old, new) = (format!(r#""{old}":"#), format!(r#""{new}":1,"{old}":"#));
        write_changed(&Codex::default(), &from, &to, &old, &new);
        let found = recording_problems(&Codex::default(), copy.path());
        let problem = format!("has the unknown field {field}");
        assert!(
            found.len() == 2 && found.iter().all(|line| line.ends_with(&problem)),
            "{problem}: {found:#?}"
        );
    }
}
