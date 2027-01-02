use std::fs;
use std::sync::LazyLock;

use scry_sanitizer::Policy;
use scry_schema::{EventId, HarnessKind, Owner, SessionId, SessionState};
use tokio::task::JoinSet;

use super::*;

static POLICY: LazyLock<Arc<Policy>> = LazyLock::new(|| Arc::new(Policy::local()));
const PROMPT: &str = r#"{"type":"user","sessionId":"one","timestamp":"2026-01-01T00:00:00Z","uuid":"line","promptId":"p","turnOrigin":"human"}
"#;

fn folder(home: &Path) -> PathBuf {
    let folder = home.join(".claude/projects/-work-demo");
    fs::create_dir_all(&folder).unwrap();
    folder
}

fn start(states: &Arc<SessionStates>, home: &Path) -> JoinSet<Result<(), AgentError>> {
    let mut tasks = JoinSet::new();
    states.start(
        &mut tasks,
        &[Arc::new(ClaudeCode::default())],
        &roots(home),
        Arc::clone(&POLICY),
        &CancellationToken::new(),
    );
    tasks
}

fn cursor(path: PathBuf) -> FileCursor {
    FileCursor {
        fingerprint: fingerprint_at(&path),
        offset: fs::metadata(&path).unwrap().len(),
        path,
        context: FileContext::default(),
        reading: None,
        left: None,
    }
}

#[tokio::test]
async fn a_replacement_longer_than_the_cursor_does_not_inherit_the_old_turn() {
    let home = tempfile::tempdir().unwrap();
    let path = folder(home.path()).join("one.jsonl");
    fs::write(&path, PROMPT).unwrap();
    let (mut tailers, _lines) = claude_tailers(home.path());
    let tailer = &mut tailers[0];
    let mut table = tailer.states.subscribe();
    let _tasks = start(&tailer.states, home.path());
    tailer.poll().await.unwrap();
    let working = |t: &Arc<crate::StateTable>| {
        t.sessions
            .values()
            .any(|s| matches!(s.state, SessionState::Working { .. }))
    };
    tokio::time::timeout(Duration::from_secs(2), table.wait_for(working))
        .await
        .unwrap()
        .unwrap();
    fs::write(&path, "{}\n".repeat(PROMPT.len())).unwrap();
    tailer.poll().await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        table.wait_for(|t| {
            t.sessions
                .values()
                .any(|s| s.state == SessionState::Unknown)
        }),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn ten_sessions_reach_the_table_in_a_second_even_when_delivery_stalls() {
    let home = tempfile::tempdir().unwrap();
    let folder = folder(home.path());
    let (mut tailers, _lines) = claude_tailers(home.path());
    let tailer = &mut tailers[0];
    let (sink, blocked) = mpsc::channel(9);
    tailer.sink = sink;
    let mut table = tailer.states.subscribe();
    let _tasks = start(&tailer.states, home.path());
    for index in 0..10 {
        fs::write(folder.join(format!("{index}.jsonl")), PROMPT).unwrap();
    }
    let ready = table.wait_for(|table| {
        table.sessions.len() == 10
            && table
                .sessions
                .values()
                .all(|s| matches!(s.state, SessionState::Working { .. }))
    });
    tokio::select! {
        result = tailer.poll() => panic!("delivery should still be blocked: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(1), ready) => {
            assert_eq!(result.unwrap().unwrap().sessions.len(), 10);
        }
    }
    assert_eq!(blocked.len(), 9);
}

#[tokio::test]
async fn restored_lines_stay_out_of_delivery_and_a_rewrite_then_deletion_forgets_them() {
    let home = tempfile::tempdir().unwrap();
    let path = folder(home.path()).join("one.jsonl");
    fs::write(&path, PROMPT).unwrap();
    let (mut tailers, mut lines) = claude_tailers(home.path());
    let tailer = &mut tailers[0];
    tailer.cursors =
        watch::Sender::new(std::iter::once(cursor(path.clone())).collect()).subscribe();
    let mut table = tailer.states.subscribe();
    let _tasks = start(&tailer.states, home.path());
    let key = SessionId::derive(
        Owner::Harness(&HarnessKind::ClaudeCode),
        &[&"one".parse().unwrap()],
    );
    let at = chrono::DateTime::<chrono::Utc>::from(observed_time()) - chrono::TimeDelta::seconds(3);
    tailer
        .states
        .seed([(key, EventId::from_bytes([1; 16]), at)]);
    tailer.poll().await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        table.wait_for(|t| {
            t.sessions
                .get(&key)
                .is_some_and(|s| matches!(s.state, SessionState::NeedsApproval { .. }))
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(lines.try_recv().is_err());

    fs::write(&path, "{}\n").unwrap();
    tailer.poll().await.unwrap();
    assert_eq!(lines.try_recv().unwrap().start, 0);
    // Close the hook separately: the replacement file must have no remaining open turn.
    tailer.states.hook(
        tailer.harness.as_ref(),
        br#"{"hook_event_name":"Stop","session_id":"one"}"#,
        &"stop".parse().unwrap(),
        at + chrono::TimeDelta::seconds(2),
    );
    tokio::time::timeout(
        Duration::from_secs(2),
        table.wait_for(|t| t.sessions[&key].state == SessionState::Unknown),
    )
    .await
    .unwrap()
    .unwrap();
    fs::remove_file(path).unwrap();
    tailer.poll().await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        table.wait_for(|t| t.sessions.is_empty()),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn a_hook_before_the_file_wakes_the_listing_and_the_wait_ages_without_delivery() {
    let home = tempfile::tempdir().unwrap();
    let folder = folder(home.path());
    let (mut tailers, mut lines) = claude_tailers(home.path());
    let tailer = tailers.remove(0);
    let states = Arc::clone(&tailer.states);
    let mut table = states.subscribe();
    let mut tasks = start(&states, home.path());
    fs::write(folder.join("first.jsonl"), PROMPT).unwrap();
    tasks.spawn(tailer.run(CancellationToken::new()));
    tokio::time::timeout(Duration::from_secs(2), lines.recv())
        .await
        .unwrap()
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let harnesses: Arc<[Arc<dyn Harness>]> =
        vec![Arc::new(ClaudeCode::default()) as Arc<dyn Harness>].into();
    let spool = crate::spool::Spool::new(home.path().join("spool"), None, Arc::default());
    spool.create().await;
    tasks.spawn(crate::hook::serve(
        listener,
        crate::hook::declared_streams(&harnesses),
        harnesses,
        states,
        spool,
        CancellationToken::new(),
    ));
    let at = unix_nanos_now().to_string();
    let status = crate::hook::tests::post(addr, "/v1/hooks/claude-code",
        &[(crate::hook::HOOK_ID_HEADER, "wait"), (crate::hook::RECEIVED_AT_HEADER, &at)],
        br#"{"hook_event_name":"PermissionRequest","session_id":"one","tool_name":"Bash","tool_input":{}}"#).await;
    assert_eq!(status, 202);
    fs::write(folder.join("one.jsonl"), PROMPT).unwrap();
    tokio::time::timeout(
        Duration::from_secs(1),
        table.wait_for(|t| {
            t.sessions
                .values()
                .any(|s| matches!(s.state, SessionState::NeedsApproval { .. }))
        }),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn five_thousand_old_cursors_keep_no_live_folds_and_only_the_allowed_handles() {
    let home = tempfile::tempdir().unwrap();
    let folder = folder(home.path());
    let (mut tailers, mut lines) = claude_tailers(home.path());
    let tailer = &mut tailers[0];
    let old = observed_time() - Duration::from_hours(25);
    let mut saved = SavedCursors::default();
    for index in 0..5000 {
        let path = folder.join(format!("{index}.jsonl"));
        fs::write(&path, PROMPT).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        saved.insert(cursor(path));
    }
    tailer.cursors = watch::Sender::new(saved).subscribe();
    tailer.poll().await.unwrap();
    assert_eq!(tailer.files.len(), 5000);
    assert_eq!(
        tailer.files.values().filter(|t| t.file.is_some()).count(),
        tailer.open_cap
    );
    assert!(tailer.files.values().all(|t| t.session.is_none()));
    assert!(lines.try_recv().is_err());
}
