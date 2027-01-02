use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{PermissionsExt as _, symlink};

use super::*;

#[tokio::test]
async fn a_huge_transcript_line_is_named_between_counted_replies() {
    check_huge_line(HarnessName::ClaudeCode).await;
}

#[tokio::test]
async fn a_huge_rollout_line_is_named_between_counted_replies() {
    check_huge_line(HarnessName::Codex).await;
}

async fn check_huge_line(harness: HarnessName) {
    use crate::forward::{REQUEST_CAP, split_logs};
    use crate::sanitize::Sanitizer;

    const SIZE: usize = 150_000_000;
    let mut import = Import::new();
    let ordinary = History::invent(harness, &[], 1);
    import.write_history(harness, &ordinary);
    let history = History::invent(harness, &[Trouble::Resume], 2);
    let file = &history.files[0];
    let before = up_to_line(file, history.calls[0].line);
    import.write(harness, &file.path, before);
    let path = import.home.path().join(folder(harness)).join(&file.path);
    {
        let mut writer = fs::File::options().append(true).open(&path).expect("opens");
        // Generate a valid oversized object without a second line-sized allocation.
        let prefix = b"{\"text\":\"";
        let suffix = b"\"}";
        writer.write_all(prefix).expect("starts");
        let mut body = io::repeat(b'x').take((SIZE - prefix.len() - suffix.len()) as u64);
        io::copy(&mut body, &mut writer).expect("writes");
        writer.write_all(suffix).expect("ends");
        writer.write_all(b"\n").expect("newline");
        writer
            .write_all(&file.bytes[before.len()..])
            .expect("finishes");
    }

    let sanitizer = Sanitizer::new(Arc::new(scry_sanitizer::Policy::local()));

    for tailer in &mut import.tailers {
        let lines = poll_lines(tailer, &mut import.lines, |_| {}).await;
        let request = sanitizer.logs(import.envelope.wrap(&lines)).await.request;
        for part in split_logs(request, REQUEST_CAP) {
            import.records.extend(records(&part));
        }
    }
    let placeholders: Vec<_> = import
        .records
        .iter()
        .filter_map(|record| {
            let RawSignal::Log(log) = &record.signal else {
                return None;
            };
            log.attributes
                .contains_key(envelope::OVERSIZED)
                .then_some(log)
        })
        .collect();
    let [placeholder] = placeholders.as_slice() else {
        panic!("expected one oversized record")
    };
    assert_eq!(placeholder.body, "");
    let attrs = &placeholder.attributes;
    assert_eq!(attrs[envelope::FILE], path.to_string_lossy());
    assert_eq!(attrs[envelope::OFFSET], before.len().to_string());
    assert_eq!(attrs[envelope::LENGTH], (SIZE + 1).to_string());
    assert!(attrs[envelope::OVERSIZED].parse::<usize>().expect("size") > SIZE);
    let mut totals = expected(harness, &ordinary);
    totals.extend(expected(harness, &history));
    assert_eq!(import.totals(), totals);
    let later = History::invent(harness, &[], 3);
    import.write_history(harness, &later);
    import.read().await;
    totals.extend(expected(harness, &later));
    assert_eq!(import.totals(), totals);
    #[cfg(target_os = "linux")]
    check_peak_memory(harness);
}

#[cfg(target_os = "linux")]
#[expect(
    clippy::print_stdout,
    reason = "report the peak measured by nextest's test process"
)]
fn check_peak_memory(harness: HarnessName) {
    // Nextest runs each test in a separate process. Linux gives its resident high-water mark in KiB.
    let status = fs::read_to_string("/proc/self/status").expect("process status");
    let peak_kib: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .expect("peak RSS")
        .split_whitespace()
        .next()
        .expect("size")
        .parse()
        .expect("KiB");
    println!("{harness:?} peak RSS {peak_kib} KiB");
    assert!(peak_kib * 1024 < 500_000_000);
}

#[tokio::test]
async fn a_pipe_and_links_do_not_block_the_next_reply_or_import_an_outside_file() {
    use rustix::fs::{Mode, mkfifoat};

    for harness in HarnessName::ALL {
        let mut import = Import::new();
        let ordinary = History::invent(harness, &[Trouble::Resume], 1);
        let file = &ordinary.files[0];
        let before = up_to_line(file, ordinary.calls[0].line);
        import.write(harness, &file.path, before);
        let root = import.home.path().join(folder(harness));
        let dir = root.join(file.path.parent().expect("session folder"));
        let beside = |seed| {
            let history = History::invent(harness, &[], seed);
            dir.join(history.files[0].path.file_name().expect("session name"))
        };
        mkfifoat(CWD, beside(2), Mode::RUSR).expect("creates pipe");
        let cycle = beside(3);
        symlink(&cycle, &cycle).expect("links");
        let outside = import.home.path().join("outside");
        fs::write(&outside, &History::invent(harness, &[], 4).files[0].bytes).expect("writes");
        let link = beside(4);
        symlink(outside, &link).expect("links");
        tokio::time::timeout(POLL, import.read())
            .await
            .expect("no writer needed");
        assert_eq!(import.calls().len(), 1);
        assert_eq!(reason(&import, &cycle), Some(UnreadPathReason::Unreadable));
        assert_eq!(reason(&import, &link), Some(UnreadPathReason::LinkOutside));
        import.write(harness, &file.path, &file.bytes[before.len()..]);
        import.read().await;
        assert_eq!(import.totals(), expected(harness, &ordinary));
    }
}

fn reason(import: &Import, path: &Path) -> Option<UnreadPathReason> {
    import
        .tailers
        .iter()
        .find_map(|tailer| tailer.unread.list().get(path).map(|entry| entry.reason))
}

#[tokio::test]
async fn an_unreadable_file_and_folder_are_named_until_their_replies_count() {
    for harness in HarnessName::ALL {
        let mut import = Import::new();
        let ordinary = History::invent(harness, &[], 1);
        let locked = History::invent(harness, &[], 2);
        let hidden = History::invent(harness, &[], 3);
        let root = import.home.path().join(folder(harness));
        let file = root.join(&locked.files[0].path);
        let dir = file
            .parent()
            .expect("session folder")
            .with_file_name("other");
        fs::create_dir_all(&dir).expect("folder");
        let entry = &hidden.files[0];
        fs::write(
            dir.join(entry.path.file_name().expect("session name")),
            &entry.bytes,
        )
        .expect("writes");
        import.write_history(harness, &locked);
        import.write_history(harness, &ordinary);
        for path in [&file, &dir] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).expect("locks");
        }
        import.read().await;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("opens folder");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).expect("opens file");
        let mut totals = expected(harness, &ordinary);
        assert_eq!(import.totals(), totals);
        for path in [&file, &dir] {
            assert_eq!(
                reason(&import, path),
                Some(UnreadPathReason::Unreadable),
                "{path:?}"
            );
        }
        import.read().await;
        assert_eq!(reason(&import, &dir), None);
        assert_eq!(reason(&import, &file), None);
        totals.extend(expected(harness, &locked));
        totals.extend(expected(harness, &hidden));
        assert_eq!(import.totals(), totals);
    }
}

#[tokio::test]
async fn a_rewritten_short_line_beyond_the_handle_cap_is_read_again() {
    let home = tempfile::tempdir().expect("tempdir");
    let dir = home.path().join("transcripts");
    fs::create_dir(&dir).expect("folder");
    let (older, newer) = older_and_newer(&dir, "a\nold\nz\n");
    let (_, held) = watch::channel(Held::default());
    let (mut tailer, mut lines) = tailer_with(home.path(), &SavedCursors::default(), &held, 1);
    poll(&mut tailer, &mut lines).await;
    assert_eq!(with_handles(&tailer), [newer]);

    fs::write(&older, "a\nnew\nz\n").expect("rewrites");
    set_modified(&older, 999_999_999);
    assert_eq!(
        poll(&mut tailer, &mut lines).await,
        lines_of(&[("a", 0), ("new", 2), ("z", 6)])
    );
    set_modified(&older, 999_999_998);
    assert_eq!(poll(&mut tailer, &mut lines).await, lines_of(&[]));
}

#[tokio::test]
async fn a_growing_file_is_read_on_from_its_end_whatever_its_lines_length() {
    let home = tempfile::tempdir().expect("tempdir");
    let dir = home.path().join("transcripts");
    fs::create_dir(&dir).expect("folder");
    let (mut tailer, mut lines) = tailer(home.path());
    let mut offset = 0;
    for length in [1, 100, 30, 300, 127, 2, 5_000, 128, 1] {
        let line = "x".repeat(length);
        append(&dir.join("s-1.jsonl"), &format!("{line}\n"));
        assert_eq!(
            poll(&mut tailer, &mut lines).await,
            lines_of(&[(&line, offset)]),
            "{length} bytes at {offset}"
        );
        offset += length as u64 + 1;
    }
}

#[tokio::test]
async fn a_line_finished_during_a_read_arrives_once_on_the_next_poll() {
    let home = tempfile::tempdir().expect("tempdir");
    let dir = home.path().join("transcripts");
    fs::create_dir(&dir).expect("folder");
    let path = dir.join("live.jsonl");
    append(&path, "one\n{\"x\":");
    let harness = TestHarness::with_on_line(move |body| {
        if body == b"one" {
            append(&path, "1}");
        }
    });
    let (_, held) = watch::channel(Held::default());
    let (mut tailer, mut lines) =
        tailer_for_harness(harness, home.path(), &SavedCursors::default(), &held, 1);
    assert_eq!(poll(&mut tailer, &mut lines).await, lines_of(&[("one", 0)]));
    assert_eq!(
        poll(&mut tailer, &mut lines).await,
        lines_of(&[(r#"{"x":1}"#, 4)])
    );
    append(&dir.join("live.jsonl"), "\n");
    assert_eq!(poll(&mut tailer, &mut lines).await, lines_of(&[]));
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Shorten,
    SameLength,
    Rewrite,
    Replace,
}

#[tokio::test]
async fn changed_files_count_each_new_reply_once() {
    for harness in HarnessName::ALL {
        for change in [
            Change::Shorten,
            Change::SameLength,
            Change::Replace,
            Change::Rewrite,
        ] {
            for during in [false, true] {
                check_change(harness, change, during).await;
            }
        }
    }
}

async fn check_change(harness: HarnessName, change: Change, during: bool) {
    let mut import = Import::new();
    let ordinary = History::invent(harness, &[], 1);
    import.write_history(harness, &ordinary);
    let old = History::invent(harness, &[], 2);
    let new = History::invent(harness, &[], 3);
    let file = &new.files[0];
    let path = import.home.path().join(folder(harness)).join(&file.path);
    let mut original = old.files[0].bytes.clone();
    let mut replacement = file.bytes.clone();
    // Keep the reader busy after the last old reply, and choose which side of its
    // old offset the replacement ends on.
    original.extend(b"{}\n".repeat(10));
    match change {
        Change::Shorten => original.resize(original.len() + replacement.len(), b'\n'),
        Change::SameLength => {
            let len = original.len().max(replacement.len());
            original.resize(len, b'\n');
            replacement.resize(len, b'\n');
        }
        Change::Rewrite | Change::Replace => {
            replacement.resize(replacement.len() + original.len(), b'\n');
        }
    }
    import.write(harness, &file.path, &original);
    set_modified(&path, 1_000_000_000);
    let change_file = || {
        if matches!(change, Change::Replace) {
            let temp = path.with_extension("new");
            fs::write(&temp, &replacement).expect("writes replacement");
            fs::rename(temp, &path).expect("replaces");
        } else {
            fs::write(&path, &replacement).expect("rewrites");
        }
    };
    if during {
        // A one-place channel forces a yield before the last old lines have been sent.
        let (sink, mut lines) = mpsc::channel(1);
        let mut changed = false;
        for tailer in &mut import.tailers {
            tailer.sink = sink.clone();
            let read = poll_lines(tailer, &mut lines, |line| {
                if line.path == path && line.end == old.files[0].bytes.len() as u64 {
                    change_file();
                    changed = true;
                }
            })
            .await;
            import.records.extend(records(&import.envelope.wrap(&read)));
        }
        assert!(changed);
        import.lines = lines;
    } else {
        import.read().await;
        change_file();
    }
    import.read().await;
    let later = History::invent(harness, &[], 4);
    import.write_history(harness, &later);
    import.read().await;
    let mut totals = expected(harness, &ordinary);
    totals.extend(expected(harness, &old));
    totals.extend(expected(harness, &new));
    totals.extend(expected(harness, &later));
    assert_eq!(
        import.totals(),
        totals,
        "{harness:?}, {change:?}, during={during}"
    );
}
