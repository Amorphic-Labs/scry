//! Give the offline counters the files the tailers read and the calls chosen before writing them.

use std::collections::BTreeSet;
use std::fs;

use serde_json::{Value, json};

use super::*;

#[tokio::test]
async fn compare_counters() {
    for harness in HarnessName::ALL {
        for trouble in Trouble::of(harness) {
            let history = History::invent(harness, &[*trouble], 0);
            compare(harness, &format!("{trouble:?}"), history).await;
        }
        if harness == HarnessName::Codex {
            compare(
                harness,
                "OlderForkClockStep",
                History::invent(
                    harness,
                    &[Trouble::OlderRelease, Trouble::Fork, Trouble::ClockStep],
                    0,
                ),
            )
            .await;
        }
        compare(harness, "Mixed", History::mixed(harness, 1)).await;
        let plain = || History::invent(harness, &[], 0);
        let mut overlap = plain();
        let mut copy = overlap.files[0].clone();
        copy.path = other_folder(harness, &copy.path);
        overlap.files.push(copy);
        compare(harness, "Overlap", overlap).await;

        let mut twins = plain();
        let original = &twins.files[0];
        twins.files.push(HistoryFile {
            path: original.path.with_added_extension("zst"),
            bytes: zstd::encode_all(original.bytes.as_slice(), 0).expect("compresses"),
        });
        compare(harness, "Compressed", twins).await;
        compare(harness, "Split", split(harness)).await;
    }
}

fn other_folder(harness: HarnessName, path: &Path) -> PathBuf {
    let folder = match harness {
        HarnessName::ClaudeCode => "projects/-work-copy",
        HarnessName::Codex => "archived_sessions",
    };
    Path::new(folder).join(path.file_name().expect("a session file"))
}

/// Split at the first line of the next day. Keep the thread id and repeat the rollout header.
fn split(harness: HarnessName) -> History {
    let mut history = History::invent(harness, &[Trouble::Resume], 0);
    let file = &mut history.files[0];
    let path = other_folder(harness, &file.path);
    let lines = file.bytes.split_inclusive(|byte| *byte == b'\n');
    let before = lines
        .take_while(|line| !String::from_utf8_lossy(line).contains("2026-08-21"))
        .count();
    let header = usize::from(harness == HarnessName::Codex);
    let offset = up_to_line(file, before).len();
    let mut bytes = up_to_line(file, header).to_vec();
    bytes.extend(file.bytes.drain(offset..));
    history.files.push(HistoryFile { path, bytes });
    for call in history.calls.iter_mut().filter(|call| call.line > before) {
        call.file = 1;
        call.line -= before - header;
    }
    assert!(history.calls.iter().any(|call| call.file == 1));
    history
}

fn counts(tokens: Tokens, reasoning: u64, cost: u64) -> Value {
    json!({
        "input": tokens.input_uncached, "read": tokens.cache_read,
        "write5m": tokens.cache_write_5m, "write1h": tokens.cache_write_1h,
        "output": tokens.output, "reasoning": reasoning, "nanoUSD": cost,
    })
}

fn add_control(harness: HarnessName, history: &mut History) {
    // A separate ordinary session distinguishes losing every reply of a trouble from an empty scan.
    // A count overflows some readers' daily bucket. Keep the control in a second bucket too.
    let control = if history.troubles.contains(&Trouble::AbsurdCounts) {
        History::invent(harness, &[Trouble::ModelChange], 42)
    } else {
        History::invent(harness, &[], 42)
    };
    let index = history.files.len();
    history.calls.extend(
        control
            .calls
            .into_iter()
            .map(|call| scry_known_totals::Call {
                file: index,
                ..call
            }),
    );
    history.files.extend(control.files);
}

async fn compare(harness: HarnessName, name: &str, mut history: History) {
    let index = history.files.len();
    add_control(harness, &mut history);
    let mut import = Import::new();
    // A copy read first exposes ownership mistakes hidden when the original wins deduplication.
    for file in history.files.iter().rev() {
        import.write(harness, &file.path, &file.bytes);
        import.read().await;
    }
    let files: Vec<_> = history.files.iter().map(|file| &file.path).collect();
    let sessions: Vec<_> = history.totals().into_keys().collect();
    let calls: Vec<_> = history
        .calls
        .iter()
        .map(|call| {
            let cost = call
                .requests
                .iter()
                .map(|r| r.model.cost_nano_usd(&r.tokens, call.at_ms))
                .sum();
            json!({"session":call.session, "id":call.id, "file":files[call.file], "line":call.line,
            "at":call.at_ms, "counts":counts(call.tokens(), call.reasoning, cost)})
        })
        .collect();
    let root = import.home.path().join(folder(harness));
    let read: BTreeSet<_> = import
        .records
        .iter()
        .filter_map(|record| {
            let RawSignal::Log(log) = &record.signal else {
                return None;
            };
            Some(
                Path::new(&log.attributes[envelope::FILE])
                    .strip_prefix(&root)
                    .expect("in the home"),
            )
        })
        .collect();
    let readers = normalizers();
    let found: BTreeSet<_> = import
        .records
        .iter()
        .flat_map(|record| test_util::rows(&readers, record))
        .filter_map(|row| {
            if let CoreRow::Session(session) = row {
                Some(session.native_id.to_string())
            } else {
                None
            }
        })
        .collect();
    let actual: Vec<_> = import
        .calls()
        .into_iter()
        .map(|call| {
            let session = sessions
                .iter()
                .find(|s| session_id(harness, s) == call.session)
                .expect("a generated session");
            let id = call.id.as_str().rsplit('/').next();
            let counts = counts(call.tokens, call.reasoning, call.cost_nano_usd);
            json!({"session": session, "id": id, "counts": counts})
        })
        .collect();
    assert!(!actual.is_empty(), "{harness:?} {name} read nothing");
    let known = MISCOUNTED
        .iter()
        .find(|known| known.harness == harness && known.troubles == history.troubles);
    let matches = calls.len() == actual.len()
        && calls.iter().all(|expected| {
            actual.iter().any(|row| {
                ["session", "id", "counts"]
                    .iter()
                    .all(|key| row[key] == expected[key])
            })
        });
    assert_eq!(matches, known.is_none(), "{harness:?} {name}: {actual:?}");
    assert_eq!(read, files.iter().map(|path| path.as_path()).collect());
    if let Some(out) = std::env::var_os("SCRY_COUNTERS") {
        let group = Path::new(&out).join(format!("{}-{name}", harness.as_str()));
        fs::create_dir(&group).expect("new group");
        let independent = independent(harness, &root, &files);
        fs::rename(&root, group.join(folder(harness))).expect("keep the files");
        let known = known.map(|known| known.differences);
        let manifest = json!({"files":files,"sessions":sessions,"calls":calls,"known":known,"control":files[index]});
        let scry = json!({"files":read,"sessions":found,"calls":actual});
        for (file, report) in [
            ("manifest", manifest),
            ("scry", scry),
            ("independent", independent),
        ] {
            fs::write(
                group.join(format!("{file}.json")),
                serde_json::to_vec_pretty(&report).expect("a report"),
            )
            .expect("writes");
        }
    }
}

fn independent(harness: HarnessName, root: &Path, files: &[&PathBuf]) -> Value {
    let inputs = files.iter().map(|path| {
        let bytes = fs::read(root.join(path)).expect("read the invented file");
        let bytes = if path.extension().is_some_and(|ext| ext == "zst") {
            zstd::decode_all(&*bytes).expect("an invented compressed file")
        } else {
            bytes
        };
        HistoryFile {
            path: (*path).clone(),
            bytes,
        }
    });
    let counted = CountedFiles::of(harness, inputs);
    let calls: Vec<_> = counted.calls.iter().map(|call| {
        json!({"session": call.session, "id": call.id, "counts": counts(call.tokens, call.reasoning, 0)})
    }).collect();
    json!({"files":files, "version": env!("CARGO_PKG_VERSION"), "sessions": counted.sessions, "calls": calls})
}
