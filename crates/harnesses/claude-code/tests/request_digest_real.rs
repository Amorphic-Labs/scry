//! Every request this machine's real Claude Code transcripts record, rebuilt from their request
//! replay records and compared with Claude Code's own `requestDigest`. It prints counts only,
//! never a value. Run it with
//! `cargo test -p scry-harness-claude-code --features test-util --test request_digest_real -- --ignored --nocapture`
//! and keep its output out of the repository. `SCRY_REAL_DAYS` picks how many days of recently
//! written files it reads (every file, by default).

use std::path::PathBuf;

use scry_harness_claude_code::{DigestTally, check_transcript};
use scry_pipeline::test_util;

#[test]
#[ignore = "reads this machine's real transcripts"]
#[expect(clippy::print_stdout, reason = "a manual check reports its counts")]
fn every_recorded_request_rebuilds_to_its_digest() {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .expect("HOME is set");
    let config = std::env::var_os("CLAUDE_CONFIG_DIR").map_or(home.join(".claude"), PathBuf::from);
    let days = std::env::var("SCRY_REAL_DAYS")
        .ok()
        .and_then(|days| days.parse().ok())
        // A century back reads every file.
        .unwrap_or(36_500);
    let files = test_util::recent_files(&config.join("projects"), days, |path| {
        path.extension()
            .is_some_and(|extension| extension == "jsonl")
    });
    // A machine with no transcripts, as CI's, has nothing to check; one with files must rebuild
    // every request they record.
    if files.is_empty() {
        println!("no transcript files: nothing to check");
        return;
    }

    // Four threads, each a share of the files: the check is per file.
    let tally = std::thread::scope(|scope| {
        let workers: Vec<_> = files
            .chunks(files.len().div_ceil(4).max(1))
            .map(|share| {
                scope.spawn(move || {
                    let mut tally = DigestTally::default();
                    for file in share {
                        let bytes = std::fs::read(file).expect("a transcript file reads");
                        tally += check_transcript(&bytes);
                    }
                    tally
                })
            })
            .collect();
        let mut tally = DigestTally::default();
        for worker in workers {
            tally += worker.join().expect("a worker finishes");
        }
        tally
    });
    let DigestTally {
        files,
        requests,
        matched,
        unresolved,
        non_utf8_lines,
        unparsed_lines,
        unparsed_requests,
    } = tally;
    println!(
        "{files} files: {requests} requests, {matched} rebuilt to their digest, {unresolved} whose \
         parts the file lacks; {non_utf8_lines} lines not UTF-8, {unparsed_lines} not JSON \
         ({unparsed_requests} of them request lines)"
    );
    assert!(
        tally.is_complete(),
        "at least one file and one request, and every request rebuilds to its digest"
    );
}
