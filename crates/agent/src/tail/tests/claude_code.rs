//! Tailing Claude Code's transcript surfaces as its harness declares them, over its fixture.

use scry_harness_claude_code::ClaudeCode;
use scry_harness_claude_code::fixture::{Fixture, VERSION};

use super::*;

mod states;

/// One tailer per Claude Code transcript surface over `<home>/.claude`, and their lines.
fn claude_tailers(home: &Path) -> (Vec<Tailer>, mpsc::Receiver<Line>) {
    let harnesses: Vec<Arc<dyn Harness>> = vec![Arc::new(ClaudeCode::default())];
    let (_held_sender, held) = watch::channel(Held::default());
    let (_cursor_sender, cursors) = watch::channel(SavedCursors::default());
    let (sink, lines) = mpsc::channel(256);
    let roots = roots(home);
    let tailers = Tailer::for_harnesses(
        &harnesses,
        &roots,
        &cursors,
        &sink,
        &held,
        &Options {
            open_files: 64,
            expiry: None,
            states: Arc::default(),
        },
    );
    (tailers, lines)
}

/// One line a tailer read.
#[derive(Debug, PartialEq, Eq)]
struct ReadLine {
    /// Relative to the config folder.
    path: PathBuf,
    body: String,
    /// The file's harness version when the line was read.
    version: Option<String>,
}

/// One poll of every tailer: the lines read, in tailer order.
async fn poll_all(
    home: &Path,
    tailers: &mut [Tailer],
    lines: &mut mpsc::Receiver<Line>,
) -> Vec<ReadLine> {
    let config = home.join(".claude");
    let mut read = Vec::new();
    for tailer in tailers {
        for line in poll_lines(tailer, lines, |_| {}).await {
            read.push(ReadLine {
                path: line
                    .path
                    .strip_prefix(&config)
                    .expect("under the config folder")
                    .to_owned(),
                body: String::from_utf8(line.body).expect("utf-8"),
                version: line
                    .context
                    .harness_version()
                    .map(|version| version.as_str().to_owned()),
            });
        }
    }
    read
}

#[tokio::test]
async fn a_session_and_a_subagent_file_created_later_are_read() {
    let home = tempfile::tempdir().expect("tempdir");
    let config = home.path().join(".claude");
    let fixture = Fixture::new();
    let (main, subagent) = (&fixture.main, &fixture.subagent);
    let (mut tailers, mut lines) = claude_tailers(home.path());
    assert_eq!(tailers.len(), 3);

    // The main session first; its subagent folder doesn't exist yet.
    let main_path = config.join(&main.path);
    std::fs::create_dir_all(main_path.parent().expect("a folder")).expect("creates");
    append(&main_path, &(main.lines.join("\n") + "\n"));
    let read = poll_all(home.path(), &mut tailers, &mut lines).await;
    let bodies: Vec<&str> = read.iter().map(|line| line.body.as_str()).collect();
    assert_eq!(
        bodies,
        main.lines.iter().map(String::as_str).collect::<Vec<_>>()
    );

    // The fork's and the subagent's files appear once the tailers run; the meta.json is no
    // transcript.
    fixture.write(&config).expect("writes");
    let read = poll_all(home.path(), &mut tailers, &mut lines).await;
    assert_eq!(
        read.iter()
            .map(|line| (line.path.clone(), line.body.clone()))
            .collect::<Vec<_>>(),
        [&fixture.fork, subagent]
            .into_iter()
            .flat_map(|file| file
                .lines
                .iter()
                .map(|line| (file.path.clone(), line.clone())))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_workflow_runs_subagent_files_are_read_and_its_journal_is_not() {
    let home = tempfile::tempdir().expect("tempdir");
    let run = "projects/-work-demo/s-1/subagents/workflows/wf_1";
    let folder = home.path().join(".claude").join(run);
    std::fs::create_dir_all(&folder).expect("creates");
    append(&folder.join("agent-a.jsonl"), "{\"type\":\"user\"}\n");
    append(&folder.join("journal.jsonl"), "{\"type\":\"launched\"}\n");
    let (mut tailers, mut lines) = claude_tailers(home.path());

    let read = poll_all(home.path(), &mut tailers, &mut lines).await;

    let paths: Vec<_> = read.iter().map(|line| line.path.clone()).collect();
    assert_eq!(paths, [Path::new(run).join("agent-a.jsonl")]);
}

#[tokio::test]
async fn every_line_from_the_first_versioned_one_on_carries_the_files_version() {
    let home = tempfile::tempdir().expect("tempdir");
    let fixture = Fixture::new();
    fixture.write(&home.path().join(".claude")).expect("writes");
    let (mut tailers, mut lines) = claude_tailers(home.path());

    let read = poll_all(home.path(), &mut tailers, &mut lines).await;

    assert_eq!(
        read.len(),
        fixture
            .transcripts()
            .iter()
            .map(|file| file.lines.len())
            .sum::<usize>()
    );
    for file in fixture.transcripts() {
        let versions: Vec<Option<&str>> = read
            .iter()
            .filter(|line| line.path == file.path)
            .map(|line| line.version.as_deref())
            .collect();
        // A session opens with bookkeeping lines that name no version; the agent stamps a
        // file's version from the first line that names it onward.
        let expected: Vec<Option<&str>> = file
            .lines
            .iter()
            .scan(false, |is_versioned, line| {
                let line: serde_json::Value = serde_json::from_str(line).expect("JSON");
                *is_versioned |= line["version"].is_string();
                Some(is_versioned.then_some(VERSION))
            })
            .collect();
        assert_eq!(versions, expected, "{}", file.path.display());
    }
}

#[tokio::test]
async fn a_partial_line_waits_and_a_rotated_transcript_is_drained_first() {
    let home = tempfile::tempdir().expect("tempdir");
    let folder = home.path().join(".claude/projects/-work-demo");
    std::fs::create_dir_all(&folder).expect("creates");
    let file = folder.join("s-1.jsonl");
    let (mut tailers, mut lines) = claude_tailers(home.path());
    let line = |n: u32| format!(r#"{{"type":"user","version":"{VERSION}","n":{n}}}"#);
    let bodies =
        |read: Vec<ReadLine>| -> Vec<String> { read.into_iter().map(|line| line.body).collect() };

    let first = line(1);
    let (head, tail) = first.split_at(10);
    append(&file, head);
    assert_eq!(poll_all(home.path(), &mut tailers, &mut lines).await, []);
    append(&file, &format!("{tail}\n"));
    assert_eq!(
        bodies(poll_all(home.path(), &mut tailers, &mut lines).await),
        [line(1)]
    );

    // A line written just before a rename is read before the new file at the old path.
    append(&file, &format!("{}\n", line(2)));
    std::fs::rename(&file, folder.join("s-1.jsonl.1")).expect("renames");
    append(&file, &format!("{}\n", line(3)));
    assert_eq!(
        bodies(poll_all(home.path(), &mut tailers, &mut lines).await),
        [line(2), line(3)]
    );
}
