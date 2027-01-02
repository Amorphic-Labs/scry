//! Cross-check damaged reply lines against the omissions produced by normalization.

use super::*;
use scry_pipeline::{Normalized, RowContext};
use scry_schema::UncountedReason;

pub(super) fn check(name: HarnessName, seed: u64, files: &[HistoryFile], verify: impl FnOnce()) {
    if let Err(failure) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(verify)) {
        save(name, seed, files);
        std::panic::resume_unwind(failure);
    }
}

// Keep only the failing history from the batch. No paths or bytes here come from a user's files.
fn save(harness: HarnessName, seed: u64, files: &[HistoryFile]) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/damage")
        .join(harness.as_str())
        .join(seed.to_string());
    for file in files {
        let path = root.join(&file.path);
        std::fs::create_dir_all(path.parent().expect("session folder"))
            .expect("create reproduction");
        std::fs::write(path, &file.bytes).expect("save reproduction");
    }
}

fn omissions(
    readers: &[Box<dyn Normalizer>],
    record: &RawRecord,
) -> Vec<(PathBuf, u64, UncountedReason)> {
    let mut missing = Vec::new();
    for reader in readers {
        let mapped = Normalized::new(reader.as_ref(), record);
        let mut collect = |row: &CoreRow| {
            if let CoreRow::UncountedRecord(row) = row {
                let file = row.file.as_ref().expect("a file");
                missing.push((
                    PathBuf::from(file.as_str()),
                    row.line.expect("a line"),
                    row.reason,
                ));
            }
        };
        if let Some(rows) = mapped.rows {
            for row in rows.as_slice() {
                collect(row);
            }
        }
        if let Some(counted) = mapped.counted
            && let Some(reason) = counted.outcome.uncounted_reason(record)
        {
            let context = RowContext::new(record, reader.version());
            collect(&context.uncounted(None, counted.kind, None, reason));
        }
    }
    missing
}

pub(super) fn check_malformed(readers: &[Box<dyn Normalizer>], record: &RawRecord, seed: u64) {
    let RawSignal::Log(log) = &record.signal else {
        unreachable!()
    };
    let path = PathBuf::from(&log.attributes[envelope::FILE]);
    let line = log.attributes[envelope::LINE].parse().expect("numbered");
    assert_eq!(
        omissions(readers, record),
        [(path, line, UncountedReason::Damaged)],
        "{DAMAGE_SEED}={seed}"
    );
}

#[tokio::test]
#[expect(
    clippy::print_stdout,
    reason = "show the seed and the number of replies checked"
)]
async fn every_cut_reply_is_listed_and_every_survivor_counts_once() {
    let first = first_seed(DAMAGE_SEED);
    println!("{DAMAGE_SEED}={first}");
    for (name, harness) in HarnessName::ALL.into_iter().zip(harnesses()) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../harnesses")
            .join(name.as_str())
            .join("tests/recordings");
        let readers = harness.normalizers();
        let mut seed = first;
        for scenario in test_util::recorded_scenarios(&root) {
            let files = test_util::recorded_files(harness.as_ref(), &scenario)
                .into_iter()
                .map(|file| HistoryFile {
                    path: file.path,
                    bytes: file.text.into_bytes(),
                })
                .collect::<Vec<_>>();
            check_one(name, &readers, files, seed, &scenario).await;
            seed = seed.wrapping_add(1);
        }
        for trouble in [
            Trouble::Resume,
            Trouble::ModelChange,
            Trouble::Subagent,
            Trouble::Fork,
        ] {
            let files = History::invent(name, &[trouble], seed).files;
            check_one(name, &readers, files, seed, Path::new("invented")).await;
            seed = seed.wrapping_add(1);
        }
        println!("{name:?}: {} damaged histories", seed.wrapping_sub(first));
    }
}

async fn check_one(
    name: HarnessName,
    readers: &[Box<dyn Normalizer>],
    mut files: Vec<HistoryFile>,
    seed: u64,
    scenario: &Path,
) {
    let counted = CountedFiles::of(name, files.clone());
    // The first request is shared in old interactive forks. Cutting all its copies
    // leaves only requests with a known owner.
    let lost = counted
        .calls
        .iter()
        .min_by_key(|call| call.at)
        .expect("a request");
    let mut cuts = scry_known_totals::cut_request(&mut files, lost, &mut Random::new(seed));
    assert!(!cuts.is_empty(), "{scenario:?}");
    let mut import = Import::new();
    for file in &files {
        import.write(name, &file.path, &file.bytes);
    }
    import.read().await;
    let root = import.home.path().join(folder(name));
    check(name, seed, &files, || {
        let mut missing = Vec::new();
        for record in &import.records {
            for (path, line, reason) in omissions(readers, &record.readable()) {
                assert_eq!(reason, UncountedReason::Damaged, "{scenario:?}");
                missing.push((
                    path.strip_prefix(&root).expect("inside home").to_owned(),
                    line,
                ));
            }
        }
        missing.sort();
        cuts.sort();
        assert_eq!(missing, cuts, "{scenario:?}, {DAMAGE_SEED}={seed}");

        let expected: BTreeMap<_, _> = counted
            .calls
            .iter()
            .filter(|call| call.id != lost.id)
            .map(|call| {
                (
                    call.id.as_str(),
                    (session_id(name, &call.session), call.tokens, call.reasoning),
                )
            })
            .collect();
        assert_eq!(expected.len() + 1, counted.calls.len());
        for calls in [lists::damaged(&import), import.calls()] {
            let mut remaining = expected.clone();
            for call in calls.iter().filter(|call| call.is_call) {
                assert_eq!(
                    remaining.remove(call.id.as_str()),
                    Some((call.session, call.tokens, call.reasoning)),
                    "{scenario:?}, {DAMAGE_SEED}={seed}: {call:?}"
                );
            }
            assert!(
                remaining.is_empty(),
                "{scenario:?}, {DAMAGE_SEED}={seed}: {remaining:?}"
            );
        }
    });
}
