//! What a listing and a look at the open files can tell of a file written anew, where a test of the
//! whole agent can't choose the moment or the file system.

use scry_pipeline::{Left, LineFile};

use super::super::reading::begin;
use super::*;

/// A tailer whose lines and left files a test receives.
fn hearing(
    home: &Path,
    cursors: &SavedCursors,
) -> (Tailer, mpsc::Receiver<Line>, mpsc::Receiver<LeftFiles>) {
    let (_held_sender, held) = watch::channel(Held::default());
    let (tailer, lines) = tailer_with(home, cursors, &held, 64);
    let (sink, left) = mpsc::channel(8);
    (tailer.reporting_left(sink), lines, left)
}

#[tokio::test(start_paused = true)]
async fn a_name_seen_empty_between_two_listings_ends_the_deleted_files_claim_to_it() {
    let home = tempfile::tempdir().expect("tempdir");
    let folder = home.path().join("transcripts");
    std::fs::create_dir_all(&folder).expect("creates");
    let path = folder.join("live.jsonl");
    append(&path, "first\n");
    let deleted = fingerprint_at(&path);
    let (tailer, mut lines, mut left) = hearing(home.path(), &SavedCursors::default());
    let cancel = CancellationToken::new();
    let task = tokio::spawn(tailer.run(cancel.clone()));
    assert_eq!(receive_initial_line(&mut lines).await.body, b"first");
    tokio::time::sleep(ACTIVE_POLL / 2).await;

    // A session that is still open writes its next line to a new file.
    std::fs::remove_file(&path).expect("removes");
    tokio::time::sleep(ACTIVE_POLL * 2).await;
    append(&path, "second\n");
    let next = tokio::time::timeout(POLL * 2, lines.recv())
        .await
        .expect("the next listing")
        .expect("the new file");
    assert_eq!((next.body, next.reading), (b"second".to_vec(), None));
    assert_eq!(left.recv().await, Some(vec![(path, deleted)]));
    cancel.cancel();
    task.await.expect("tail task").expect("tailing");
}

#[tokio::test]
async fn of_two_files_that_had_one_name_neither_is_replaced() {
    let home = tempfile::tempdir().expect("tempdir");
    let folder = home.path().join("transcripts");
    std::fs::create_dir_all(&folder).expect("creates");
    let path = folder.join("a.jsonl");
    append(&path, "new\n");
    let listed = born_fingerprint_at(&path);
    // An earlier version saved both cursors and not which file came last.
    let cursor = |inode| FileCursor {
        path: path.clone(),
        fingerprint: FileFingerprint { inode, ..listed },
        offset: 9,
        context: FileContext::default(),
        reading: None,
        left: None,
    };
    let cursors = SavedCursors::from_iter([cursor(1), cursor(2)]);
    let (mut tailer, mut lines, mut left) = hearing(home.path(), &cursors);
    let read = poll_lines(&mut tailer, &mut lines, |_| {}).await;
    assert!(read.iter().all(|line| line.reading.is_none()), "{read:?}");
    assert_eq!(left.recv().await.map(|left| left.len()), Some(2));

    // One alone is the file that was there.
    let (mut tailer, mut lines, _left) =
        hearing(home.path(), &SavedCursors::from_iter([cursor(1)]));
    let read = poll_lines(&mut tailer, &mut lines, |_| {}).await;
    let reading = read[0].reading.clone().expect("a reading");
    assert_eq!(reading.replaces.len(), 1);
}

// The delivery saves which file another replaced with that one's first line, which can be later.
#[tokio::test]
async fn a_file_put_back_before_a_cursor_says_that_it_was_replaced_is_read_again() {
    let home = tempfile::tempdir().expect("tempdir");
    let folder = home.path().join("transcripts");
    std::fs::create_dir_all(&folder).expect("creates");
    let (path, aside) = (folder.join("a.jsonl"), folder.join("a.old"));
    append(&path, "first\n");
    let cursors = SavedCursors::from_iter([FileCursor {
        path: path.clone(),
        fingerprint: born_fingerprint_at(&path),
        offset: 6,
        context: FileContext::default(),
        reading: None,
        left: None,
    }]);
    let (mut tailer, mut lines, _left) = hearing(home.path(), &cursors);
    assert!(poll_lines(&mut tailer, &mut lines, |_| {}).await.is_empty());

    std::fs::hard_link(&path, &aside).expect("links");
    append(&folder.join("b.tmp"), "second\n");
    std::fs::rename(folder.join("b.tmp"), &path).expect("replaces");
    let second = poll_lines(&mut tailer, &mut lines, |_| {}).await;
    std::fs::rename(aside, &path).expect("puts back");
    let first = poll_lines(&mut tailer, &mut lines, |_| {}).await;

    let [second, first] = [second, first].map(|mut lines| lines.remove(0));
    assert_eq!(first.body, b"first");
    let replaces = first.reading.expect("a reading").replaces;
    let readings: Vec<_> = replaces.iter().map(|old| old.reading).collect();
    assert_eq!(readings, [None, second.reading.map(|reading| reading.id)]);
}

/// Where a file system keeps no birth times, lines are named by path, so a name used again needs an
/// id even when nothing was replaced.
#[test]
fn without_birth_times_a_name_used_again_begins_a_reading_that_replaces_nothing() {
    let home = tempfile::tempdir().expect("tempdir");
    let path = home.path().join("transcripts/a.jsonl");
    let file = |inode, birth_unix_nanos| FileFingerprint {
        device: 1,
        inode,
        birth_unix_nanos,
    };
    // (the listed file, how the cursor's file, of inode 2, left the name, the file's length, how
    // many readings the one it begins replaces)
    let gone = Some(Left::Gone);
    let cases = [
        (file(2, None), None, 8, None),
        (file(2, None), None, 3, Some(1)),
        (file(2, None), gone, 3, Some(0)),
        (file(3, None), None, 8, Some(0)),
        (file(2, Some(7)), None, 8, None),
        (file(2, Some(7)), gone, 3, Some(1)),
        (file(3, Some(7)), gone, 8, None),
        (file(2, Some(7)), Some(Left::Replaced), 8, Some(1)),
    ];
    for (listed, left, len, replaces) in cases {
        let cursors = SavedCursors::from_iter([FileCursor {
            path: path.clone(),
            fingerprint: FileFingerprint { inode: 2, ..listed },
            offset: 4,
            context: FileContext::default(),
            reading: None,
            left,
        }]);
        let (tailer, _lines, _left) = hearing(home.path(), &cursors);
        let (_, _, reading) = tailer.start_of(&path, listed, len);
        assert_eq!(
            reading.map(|reading| reading.replaces.len()),
            replaces,
            "{listed:?}, left={left:?}, {len} bytes"
        );
    }
}

#[test]
fn a_reading_lists_at_most_the_latest_hundred() {
    let replaced = |end| ReplacedReading {
        file: LineFile::Path(PathBuf::from("/a.jsonl")),
        reading: None,
        end,
    };
    let reading = begin((0..130).map(replaced).collect());
    assert_eq!(reading.replaces.len(), 100);
    assert_eq!(reading.replaces.last(), Some(&replaced(129)));
}
