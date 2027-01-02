//! Files written anew: which of their lines carry a reading, and what the agent says once all of
//! the new ones arrived.

use scry_pipeline::{ClosedReading, FileReading, LineFile, ReadingId};

use super::*;

const OLD: &str = "old line one\nold line two\nold line three\n";

/// An agent over a folder of transcripts, which a test stops, kills and starts again.
pub(super) struct Machine {
    pub(super) state: tempfile::TempDir,
    pub(super) home: tempfile::TempDir,
    pub(super) collector: Collector,
    address: SocketAddr,
    pub(super) agent: Option<Agent>,
}

impl Machine {
    /// A machine with no transcript and no agent.
    pub(super) async fn empty() -> Self {
        let (collector, address) = Collector::start(Mode::Accept).await;
        Self {
            state: tempfile::tempdir().expect("tempdir"),
            home: tempfile::tempdir().expect("tempdir"),
            collector,
            address,
            agent: None,
        }
    }

    /// A machine whose agent read a transcript of [`OLD`], and that file.
    async fn start() -> (Self, PathBuf) {
        let mut machine = Self::empty().await;
        let path = machine.path("a.jsonl");
        append(&path, OLD);
        machine.start_agent().await;
        machine.read_whole(&path).await;
        (machine, path)
    }

    pub(super) async fn start_agent(&mut self) {
        let agent = Agent::start_with_harness_and_connectors(
            self.address,
            self.state.path(),
            self.home.path(),
            HeldRetry::default(),
            TestHarness::with_archive(),
            Vec::new(),
        )
        .await;
        self.agent = Some(agent);
    }

    pub(super) async fn stop_agent(&mut self) {
        self.agent.take().expect("running").stop().await;
    }

    /// Ends the agent at once, before it saves what it knows.
    pub(super) async fn kill_agent(&mut self) {
        let agent = self.agent.take().expect("running");
        agent.task.abort();
        assert!(agent.task.await.expect_err("aborted").is_cancelled());
    }

    async fn restart_agent(&mut self) {
        self.stop_agent().await;
        self.start_agent().await;
    }

    pub(super) async fn next_listing(&self) {
        next_listing(self.agent.as_ref().expect("running")).await;
    }

    fn path(&self, name: &str) -> PathBuf {
        transcript(self.home.path(), name)
    }

    /// Waits until the file at `path` is acknowledged up to the end of its last line that isn't
    /// blank. Another file may have left a cursor under the same name.
    async fn read_whole(&self, path: &Path) {
        let text = std::fs::read(path).expect("reads");
        let len = (text.trim_ascii_end().len() + usize::from(text.ends_with(b"\n"))) as u64;
        for _ in 0..600 {
            let cursors = CursorFile::load(self.state.path()).await.expect("readable");
            let cursors = cursors.subscribe_files();
            let is_read = (cursors.borrow().iter())
                .any(|cursor| cursor.path == path && cursor.offset == len && cursor.left.is_none());
            if is_read {
                return;
            }
            // test-wait: poll the acknowledged file offset within the bound.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{} isn't acknowledged up to {len}", path.display());
    }

    /// The `scry.reading` and body of each line, in the order they arrived.
    fn lines(&self) -> Vec<(Option<String>, String)> {
        (self.collector.records().iter())
            .filter(|(_, record)| record.event_name.is_empty())
            .map(|(_, record)| {
                let reading = text(&record.attributes, envelope::READING);
                (reading, body(record).expect("a text"))
            })
            .collect()
    }

    /// What the agent said of readings it closed.
    fn closed(&self) -> Vec<ClosedReading> {
        (self.collector.records().iter())
            .filter(|(_, record)| record.event_name == envelope::READING_CLOSED)
            .map(|(resource, record)| {
                let stream = text(&resource.attributes, envelope::STREAM);
                assert_eq!(stream.as_deref(), Some(envelope::AGENT_STREAM));
                serde_json::from_str(&body(record).expect("a text")).expect("a closed reading")
            })
            .collect()
    }

    async fn closes(&self, count: usize) -> Vec<ClosedReading> {
        eventually("the readings closed", || self.closed().len() >= count).await;
        let closed = self.closed();
        assert_eq!(closed.len(), count, "{closed:?}");
        closed
    }

    fn cursor_text(&self) -> String {
        std::fs::read_to_string(self.state.path().join(CURSOR_FILE)).expect("reads")
    }
}

/// The lines of `content` under `reading`, as [`Machine::lines`] shows them.
fn lines_in(reading: Option<ReadingId>, content: &str) -> Vec<(Option<String>, String)> {
    let reading = reading.map(|reading| reading.to_string());
    (content.lines())
        .filter(|line| !line.is_empty())
        .map(|line| (reading.clone(), line.to_owned()))
        .collect()
}

fn file_id(path: &Path) -> LineFile {
    let stat = statx(
        CWD,
        path,
        AtFlags::empty(),
        StatxFlags::BTIME | StatxFlags::INO,
    )
    .expect("reads the file's metadata");
    let born = stat.stx_btime;
    let nanos = i128::from(born.tv_sec) * 1_000_000_000 + i128::from(born.tv_nsec);
    LineFile::FileId(format!("{}:{nanos}", stat.stx_ino).into())
}

/// How a test changes a file, whose content was [`OLD`].
#[derive(Clone, Copy, Debug)]
enum Rewrite {
    /// In place, to this content.
    InPlace(&'static str),
    /// By another file, renamed over it.
    Renamed(&'static str),
    /// By another file the agent already read under another name.
    Known(&'static str),
}

#[tokio::test]
async fn a_file_written_anew_names_its_new_lines_and_once_they_arrived_what_they_replace() {
    let same_length = "new line one\nnew line two\nnew line three\n";
    assert_eq!(same_length.len(), OLD.len());
    // Its line doesn't end where the old content did, which is all a stopped agent can tell.
    let longer = "a new first line that is longer than all of the old ones were\nsecond\n\n\n";
    let mut cases = JoinSet::new();
    for (change, restarts) in [
        (Rewrite::InPlace("new\n"), false),
        (Rewrite::InPlace("new\n"), true),
        (Rewrite::InPlace(same_length), false),
        (Rewrite::InPlace(longer), false),
        (Rewrite::InPlace(longer), true),
        (Rewrite::Renamed("new\n"), false),
        (Rewrite::Renamed("new\n"), true),
        (Rewrite::Renamed(longer), false),
        (Rewrite::Renamed(longer), true),
        (Rewrite::Renamed(OLD), true),
        (Rewrite::Known(longer), false),
        (Rewrite::Known(longer), true),
    ] {
        cases.spawn(check_rewrite(change, restarts));
    }
    while let Some(case) = cases.join_next().await {
        case.expect("each case passes");
    }
}

async fn check_rewrite(change: Rewrite, restarts: bool) {
    let case = format!("{change:?}, restarts={restarts}");
    let (mut machine, path) = Machine::start().await;
    let old_id = file_id(&path);
    let other = machine.path("b.jsonl");
    if let Rewrite::Known(content) = change {
        append(&other, content);
        machine.next_listing().await;
        machine.read_whole(&other).await;
    }
    let other_id = other.exists().then(|| file_id(&other));
    let before = machine.lines().len();
    if restarts {
        machine.stop_agent().await;
    }
    let content = match change {
        Rewrite::InPlace(content) => {
            std::fs::write(&path, content).expect("rewrites");
            content
        }
        Rewrite::Renamed(content) => {
            let copy = path.with_extension("tmp");
            std::fs::write(&copy, content).expect("writes");
            std::fs::rename(copy, &path).expect("replaces");
            content
        }
        Rewrite::Known(content) => {
            std::fs::rename(&other, &path).expect("replaces");
            content
        }
    };
    if restarts {
        machine.start_agent().await;
    }
    machine.next_listing().await;

    let closed = machine.closes(1).await.remove(0);
    let lines = machine.lines();
    assert_eq!(
        lines[before..],
        lines_in(Some(closed.reading), content),
        "{case}"
    );
    assert!(
        lines[..before].iter().all(|(reading, _)| reading.is_none()),
        "{case}"
    );
    assert_eq!(closed.stream.as_str(), "test.transcript");
    let end = content.trim_end_matches('\n').len() as u64 + 1;
    let count = (lines.len() - before) as u64;
    assert_eq!((closed.lines, closed.bytes), (count, end), "{case}");
    let mut replaced = Vec::new();
    if let Some(other_id) = other_id {
        // A cursor stands after the last line, the tailer after the blank ones.
        let end = if restarts { end } else { content.len() as u64 };
        replaced.push((other_id, None, end));
    }
    replaced.push((old_id, None, OLD.len() as u64));
    let listed = closed.replaces.iter().cloned();
    let listed: Vec<_> = listed
        .map(|replaced| (replaced.file, replaced.reading, replaced.end))
        .collect();
    assert_eq!(listed, replaced, "{case}");

    // Every old line was read before the reading began, and every new one after.
    let records = machine.collector.records();
    for (_, record) in records.iter().filter(|(_, r)| r.event_name.is_empty()) {
        assert_eq!(
            record.observed_time_unix_nano >= closed.began_unix_nanos,
            text(&record.attributes, envelope::READING).is_some(),
            "{case}"
        );
    }

    // It goes on under its reading, which a restart neither starts over nor closes again.
    append(&path, "later\n");
    eventually("the later line", || machine.lines().len() > lines.len()).await;
    machine.read_whole(&path).await;
    machine.restart_agent().await;
    append(&path, "last\n");
    eventually("the last line", || machine.lines().len() > lines.len() + 1).await;
    machine.next_listing().await;
    assert_eq!(
        machine.lines()[lines.len()..],
        lines_in(Some(closed.reading), "later\nlast\n"),
        "{case}"
    );
    assert_eq!(machine.closed().len(), 1, "{case}");
    machine.stop_agent().await;
}

#[tokio::test]
async fn a_file_that_only_grows_sends_and_saves_nothing_more_than_before() {
    let (mut machine, path) = Machine::start().await;
    for round in [
        "one\n",
        "two\n\n",
        "{\"half\":",
        "1}",
        "\n{\"b\":2}{\"c\":3}\n",
    ] {
        append(&path, round);
        machine.next_listing().await;
        machine.restart_agent().await;
        machine.next_listing().await;
    }
    eventually("the lines", || machine.lines().len() == 8).await;
    machine.stop_agent().await;
    let bodies = "one\ntwo\n{\"half\":1}\n{\"b\":2}\n{\"c\":3}\n";
    assert_eq!(machine.lines(), lines_in(None, &format!("{OLD}{bodies}")));
    assert_eq!(machine.closed(), []);
    let saved = machine.cursor_text();
    assert!(
        !saved.contains("reading") && !saved.contains("left"),
        "{saved}"
    );
}

#[tokio::test]
async fn a_deleted_file_is_replaced_by_nothing_that_takes_its_name_later() {
    // When the agent restarts: never, after it saw the name without a file, or both before and
    // after it did.
    for (stops_before, stops_after) in [(false, false), (false, true), (true, true)] {
        let (mut machine, path) = Machine::start().await;
        if stops_before {
            machine.stop_agent().await;
        }
        std::fs::remove_file(&path).expect("removes");
        if stops_before {
            machine.start_agent().await;
        }
        machine.next_listing().await;
        if stops_after {
            machine.stop_agent().await;
        }
        append(&path, "new\n");
        if stops_after {
            machine.start_agent().await;
        }
        machine.next_listing().await;
        eventually("the new line", || machine.lines().len() == 4).await;
        assert_eq!(machine.lines()[3..], lines_in(None, "new\n"));
        assert_eq!(machine.closed(), []);
        machine.stop_agent().await;
    }
}

/// As when an editor's copy of the old file is put back: its first lines may be marked as replaced, so
/// they are sent once more.
#[tokio::test]
async fn a_replaced_file_that_comes_back_is_read_again() {
    let (mut machine, path) = Machine::start().await;
    let away = path.with_extension("old");
    std::fs::write(&away, "new\n").expect("writes");
    for round in 1..=4 {
        let restarts = round > 2;
        if restarts {
            machine.stop_agent().await;
        }
        renameat_with(CWD, &path, CWD, &away, RenameFlags::EXCHANGE).expect("swaps the files");
        if restarts {
            machine.start_agent().await;
        }
        machine.next_listing().await;

        let closed = machine.closes(round).await.remove(round - 1);
        let content = std::fs::read_to_string(&path).expect("reads");
        let lines = lines_in(Some(closed.reading), &content);
        assert!(machine.lines().ends_with(&lines), "round {round}");
        assert_eq!(closed.replaces.len(), round, "every reading before it");
        machine.read_whole(&path).await;
    }
    machine.stop_agent().await;
}

#[tokio::test]
async fn a_file_moved_to_another_folder_is_not_replaced_by_the_next_one_of_its_name() {
    for restarts in [false, true] {
        let (mut machine, path) = Machine::start().await;
        if restarts {
            machine.stop_agent().await;
        }
        let archive = machine.home.path().join("archive");
        std::fs::create_dir_all(&archive).expect("creates");
        std::fs::rename(&path, archive.join("a.jsonl")).expect("moves");
        append(&path, "new\n");
        if restarts {
            machine.start_agent().await;
        }
        machine.next_listing().await;
        eventually("the new line", || machine.lines().len() == 4).await;
        assert_eq!(machine.lines()[3..], lines_in(None, "new\n"), "{restarts}");
        assert_eq!(machine.closed(), []);
        machine.stop_agent().await;
    }
}

#[tokio::test]
async fn a_file_renamed_and_then_deleted_is_not_replaced_by_the_next_one_of_its_first_name() {
    for renamed_while_stopped in [false, true] {
        let (mut machine, path) = Machine::start().await;
        let renamed = path.with_file_name("b.jsonl");
        if renamed_while_stopped {
            machine.stop_agent().await;
        }
        std::fs::rename(&path, &renamed).expect("renames");
        if renamed_while_stopped {
            machine.start_agent().await;
        }
        machine.next_listing().await;
        machine.stop_agent().await;
        std::fs::remove_file(renamed).expect("deletes");
        append(&path, "new\n");
        machine.start_agent().await;
        machine.next_listing().await;
        eventually("the new line", || machine.lines().len() == 4).await;
        assert_eq!(machine.lines()[3..], lines_in(None, "new\n"));
        assert_eq!(machine.closed(), []);
        machine.stop_agent().await;
    }
}

/// As when a session is emptied by an editor and deleted: no line of the empty file says that the old
/// one lost its name, and two files would claim the name from then on.
#[tokio::test]
async fn a_file_that_an_empty_one_replaced_loses_its_name_once_that_one_is_gone() {
    for moves in [false, true] {
        let (mut machine, path) = Machine::start().await;
        let copy = path.with_extension("tmp");
        std::fs::write(&copy, "").expect("writes");
        std::fs::rename(&copy, &path).expect("replaces");
        machine.next_listing().await;
        if moves {
            std::fs::rename(&path, path.with_file_name("b.jsonl")).expect("moves");
        } else {
            std::fs::remove_file(&path).expect("deletes");
        }
        machine.next_listing().await;
        append(&path, "second\n");
        machine.read_whole(&path).await;
        let second = file_id(&path);

        machine.stop_agent().await;
        std::fs::write(&copy, "third\n").expect("writes");
        std::fs::rename(&copy, &path).expect("replaces");
        machine.start_agent().await;
        let closed = machine.closes(1).await.remove(0);
        let listed: Vec<_> = closed.replaces.iter().map(|old| &old.file).collect();
        assert_eq!(listed, [&second], "{moves}");
        machine.stop_agent().await;
    }
}

#[tokio::test]
async fn a_folder_that_cannot_be_read_leaves_a_replaced_file_in_doubt() {
    let (mut machine, path) = Machine::start().await;
    // The old file may be behind this link, which leads out of the folder.
    let archive = machine.home.path().join("archive");
    std::fs::create_dir_all(&archive).expect("creates");
    let outside = machine.home.path().join("outside");
    std::fs::write(&outside, "elsewhere\n").expect("writes");
    std::os::unix::fs::symlink(&outside, archive.join("b.jsonl")).expect("links");
    let copy = path.with_extension("tmp");
    std::fs::write(&copy, "new\n").expect("writes");
    std::fs::rename(copy, &path).expect("replaces");
    machine.next_listing().await;
    eventually("the new line", || machine.lines().len() == 4).await;
    assert_eq!(machine.lines()[3..], lines_in(None, "new\n"));
    assert_eq!(machine.closed(), []);
    machine.stop_agent().await;
}

#[tokio::test]
async fn an_empty_or_unfinished_file_closes_no_reading_until_its_last_line_is_whole() {
    let (mut machine, path) = Machine::start().await;
    std::fs::write(&path, "").expect("empties");
    machine.next_listing().await;
    machine.restart_agent().await;
    machine.next_listing().await;
    assert_eq!(machine.closed(), []);

    append(&path, "first\n{\"unfinished\":");
    eventually("the first line", || machine.lines().len() == 4).await;
    machine.next_listing().await;
    assert_eq!(machine.closed(), []);
    append(&path, "1}");
    let closed = machine.closes(1).await;
    assert_eq!((closed[0].lines, closed[0].bytes), (2, 22));
    machine.stop_agent().await;
}

#[tokio::test]
async fn each_later_rewrite_lists_every_earlier_reading() {
    let (mut machine, path) = Machine::start().await;
    let id = file_id(&path);
    std::fs::write(&path, "second content\n").expect("rewrites");
    let second = machine.closes(1).await.remove(0);
    std::fs::write(&path, "third\n").expect("rewrites");
    let third = machine.closes(2).await.remove(1);
    let listed = third.replaces.iter().cloned();
    let listed: Vec<_> = listed.map(|old| (old.file, old.reading, old.end)).collect();
    assert_eq!(
        listed,
        [
            (id.clone(), None, OLD.len() as u64),
            (id, Some(second.reading), 15)
        ]
    );
    machine.stop_agent().await;
}

#[tokio::test]
async fn a_reading_not_closed_when_the_agent_ends_begins_again_under_another_id() {
    // The collector refuses the record that closes it, or the agent is killed while the collector
    // is too busy for that record.
    for kills in [false, true] {
        let (mut machine, path) = Machine::start().await;
        machine.collector.set(if kills {
            Mode::BusyHolding("replaces")
        } else {
            Mode::RejectHolding("replaces")
        });
        std::fs::write(&path, "new one\nnew two\n").expect("rewrites");
        eventually("a refusal", || machine.collector.refused() > 0).await;
        machine.read_whole(&path).await;
        if kills {
            machine.kill_agent().await;
        } else {
            machine.stop_agent().await;
        }
        let first = machine.lines()[3].0.clone().expect("a reading");
        assert_eq!(machine.closed(), []);
        machine.collector.set(Mode::Accept);
        machine.start_agent().await;
        let closed = machine.closes(1).await.remove(0);
        assert_eq!(
            machine.lines()[5..],
            lines_in(Some(closed.reading), "new one\nnew two\n")
        );
        assert_eq!(closed.lines, 2);
        let listed: Vec<_> = (closed.replaces.iter())
            .map(|old| (old.reading.map(|reading| reading.to_string()), old.end))
            .collect();
        assert_eq!(listed, [(None, OLD.len() as u64), (Some(first), u64::MAX)]);
        machine.stop_agent().await;
    }
}

#[tokio::test]
async fn the_cursor_names_a_new_reading_before_its_first_line_goes_out() {
    let (mut machine, path) = Machine::start().await;
    machine.collector.set(Mode::Hang);
    std::fs::write(&path, "new\n").expect("rewrites");
    eventually("the saved reading", || {
        machine.cursor_text().contains("began_unix_nanos")
    })
    .await;
    assert_eq!(machine.lines().len(), 3);
    assert_eq!(cursor(machine.state.path(), &path).await, Some(0));
    machine.kill_agent().await;
    machine.collector.set(Mode::Accept);
}

#[tokio::test]
async fn a_full_disk_holds_up_neither_the_new_lines_nor_what_closes_them() {
    let (mut machine, path) = Machine::start().await;
    {
        let _read_only = ReadOnly::new(machine.state.path());
        std::fs::write(&path, "new\n").expect("rewrites");
        machine.closes(1).await;
    }
    // Once it can save again, the reading is saved as closed.
    append(&path, "later\n");
    machine.read_whole(&path).await;
    machine.restart_agent().await;
    machine.next_listing().await;
    let closed = machine.closes(1).await.remove(0);
    assert_eq!(
        machine.lines()[3..],
        lines_in(Some(closed.reading), "new\nlater\n")
    );
    machine.stop_agent().await;
}

/// While a file moves, the tailers of both folders may each find it written anew and send its lines
/// in turns. A count of only some of a reading's lines could hide the other's before all arrived.
#[tokio::test]
async fn two_readings_of_a_moving_file_sent_in_turns_are_never_closed_with_a_part_of_their_lines() {
    let (mut machine, path) = Machine::start().await;
    machine.stop_agent().await;
    std::fs::write(&path, "1\n2\n").expect("rewrites");
    let state = machine.state.path();
    let cursors = CursorFile::load(state).await.expect("readable");
    let saved = cursors.subscribe_files().borrow().iter().next().cloned();
    let fingerprint = saved.expect("the file's cursor").fingerprint;
    let harnesses: Vec<Arc<dyn Harness>> = vec![Arc::new(TestHarness::new())];
    let (tailed, lines) = mpsc::channel(1);
    let (captured_sink, captured) = mpsc::channel(1);
    let delivery = Delivery::new(
        lines,
        watch::Sender::new(1).subscribe(),
        Arc::new(Envelope::new(
            TENANT.parse().expect("valid"),
            state::ensure_host_id(state).await.expect("host id"),
            &harnesses,
            AgentAttributes::default(),
        )),
        Sanitizer::new(Arc::new(Policy::local())),
        forwarder(machine.address),
        cursors,
        watch::Sender::default(),
        HeldRetry::default(),
        Duration::ZERO,
        Arc::default(),
    );
    let delivering = tokio::spawn(delivery.run(captured, CancellationToken::new()));

    let [here, there] = [1, 2].map(|id| FileReading {
        id: ReadingId::from_uuid(uuid::Uuid::from_u128(id)),
        began_unix_nanos: 1,
        replaces: [].into(),
        is_closed: false,
    });
    for (sent, (reading, number)) in (4..).zip([(&here, 1), (&there, 1), (&here, 2)]) {
        let line = Line {
            stream: "test.transcript".parse().expect("valid"),
            path: path.clone(),
            fingerprint,
            number,
            start: 2 * (number - 1),
            end: 2 * number,
            body: number.to_string().into_bytes(),
            context: FileContext::default(),
            reading: Some(reading.clone()),
            read_at_unix_nanos: 1,
        };
        tailed.send(line).await.expect("delivering");
        eventually("the line", || machine.lines().len() == sent).await;
    }
    drop((tailed, captured_sink));
    delivering.await.expect("no panic").expect("never fails");
    assert_eq!(machine.closed(), []);
}
