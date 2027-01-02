//! Check the independent counter against the replies sent by the recorder's stand-in.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use scry_known_totals::{CountedFiles, Harness, HistoryFile, Tokens};
use serde_json::Value;

fn entries(folder: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(folder)
        .expect("a recording folder")
        .map(|entry| entry.expect("a directory entry").path())
}

fn collect_files(folder: &Path, files: &mut Vec<HistoryFile>) {
    for path in entries(folder) {
        if path.is_dir() {
            collect_files(&path, files);
        } else if !path.ends_with("replies.jsonl") {
            let bytes = fs::read(&path).expect("a session file");
            files.push(HistoryFile { path, bytes });
        }
    }
}

/// The stand-in knows request ids but not session ids. Match them by the file that holds
/// the reply. In the two Claude Code fork scripts each session makes exactly one request,
/// the last in its file, after any copies of the original's.
fn sessions(scenario: &Path, files: &[HistoryFile]) -> BTreeMap<String, String> {
    let mut sessions = BTreeMap::new();
    for file in files {
        let text = std::str::from_utf8(&file.bytes).expect("UTF-8");
        let mut requests = text.lines().filter_map(|line| {
            let record: Value = serde_json::from_str(line).expect("a record");
            let (request, session) = match record["type"].as_str()? {
                "assistant" => (
                    record["requestId"].as_str()?,
                    record["agentId"]
                        .as_str()
                        .or_else(|| record["sessionId"].as_str())?,
                ),
                "token_usage_record" => (
                    record["payload"]["response_id"].as_str()?,
                    record["payload"]["thread_id"].as_str()?,
                ),
                _ => return None,
            };
            // The file name includes the owning session, except for a replaced subagent name.
            if record["agentId"].is_null() {
                let stem = file.path.file_stem()?.to_str()?;
                assert!(
                    stem.ends_with(session),
                    "{}: {session}",
                    file.path.display()
                );
            }
            Some((request.to_owned(), session.to_owned()))
        });
        if files.len() == 2 && (scenario.ends_with("fork") || scenario.ends_with("script")) {
            let (request, session) = requests.next_back().expect("one request per side");
            assert!(sessions.insert(request, session).is_none());
        } else {
            for (request, session) in requests {
                assert_eq!(
                    sessions.entry(request).or_insert_with(|| session.clone()),
                    &session
                );
            }
        }
    }
    sessions
}

fn check_scenario(harness: Harness, scenario: &Path) {
    let mut files = Vec::new();
    collect_files(scenario, &mut files);
    let sessions = sessions(scenario, &files);
    let replies = fs::read_to_string(scenario.join("replies.jsonl")).expect("the replies");
    let mut sent = BTreeMap::new();
    let mut all = Tokens::default();
    for line in replies.lines() {
        let reply: Value = serde_json::from_str(line).expect("a reply");
        let id = reply["request_id"].as_str().expect("a request id");
        let tokens = &reply["tokens"];
        let counts = [
            "input_uncached",
            "cache_read",
            "cache_write_5m",
            "cache_write_1h",
            "output",
            "output_reasoning",
        ]
        .map(|name| match tokens.get(name).expect("a token bucket") {
            Value::Null => 0,
            count => count.as_u64().expect("a token count"),
        });
        let [
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            output,
            _,
        ] = counts;
        all += Tokens {
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            output,
        };
        if reply["is_recorded"].as_bool().expect("whether recorded") {
            assert!(sent.insert(id.to_owned(), counts).is_none());
        }
    }
    assert!(!sent.is_empty(), "{}", scenario.display());
    let counted = CountedFiles::of(harness, files);
    if harness == Harness::Codex && scenario.ends_with("fork") {
        // The two usage records account for the parent and child. The child
        // retains the parent's usage in its first total.
        assert_eq!(counted.unlisted, [], "{}", scenario.display());
    }
    if harness == Harness::ClaudeCode
        && ["compaction", "fork", "script", "subagent"]
            .iter()
            .any(|case| scenario.ends_with(case))
    {
        // Session totals include helper requests and can span multiple files.
        let listed = counted.calls.iter().map(|call| call.tokens);
        let helpers = counted.unlisted.iter().map(|amount| amount.tokens);
        let mut found = listed.chain(helpers).sum::<Tokens>();
        // These releases give only combined cache writes for the unlisted calls.
        // Each recorded request still has both lifetimes checked below.
        if ["2.1.302", "2.1.310"]
            .iter()
            .any(|v| scenario.parent().is_some_and(|dir| dir.ends_with(v)))
        {
            for total in [&mut found, &mut all] {
                total.cache_write_5m += total.cache_write_1h;
                total.cache_write_1h = 0;
            }
        }
        assert_eq!(found, all, "{}", scenario.display());
    }
    for call in counted.calls {
        let tokens = call.tokens;
        let counts = [
            tokens.input_uncached,
            tokens.cache_read,
            tokens.cache_write_5m,
            tokens.cache_write_1h,
            tokens.output,
            call.reasoning,
        ];
        assert_eq!(sent.remove(&call.id), Some(counts), "{call:?}");
        assert_eq!(sessions.get(&call.id), Some(&call.session), "{call:?}");
    }
    assert!(
        sent.is_empty(),
        "{}: uncounted {sent:?}",
        scenario.display()
    );
}

#[test]
fn each_session_counts_each_recorded_reply_once() {
    for harness in Harness::ALL {
        let recordings = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../harnesses")
            .join(harness.as_str())
            .join("tests/recordings");
        let mut versions = entries(&recordings).filter(|path| path.is_dir()).peekable();
        assert!(versions.peek().is_some(), "{}", recordings.display());
        for version in versions {
            let mut scenarios = 0;
            for scenario in entries(&version).filter(|path| path.is_dir()) {
                check_scenario(harness, &scenario);
                scenarios += 1;
            }
            assert_eq!(scenarios, 11, "{}", version.display());
        }
    }
}
