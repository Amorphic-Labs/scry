//! Compare the timeline after delivery with the same session in event order.

use chrono::{TimeDelta, Utc};
use scry_pipeline::{LinkInput, RawLines};
use scry_schema::{CoreTable, EdgeKind, Link, SessionState, StepStatus, TableRows};
use serde_json::{Value, json};

use super::*;
use crate::deliver::Kept;
use crate::spool::Spool;
use crate::state::CursorFile;

type Time = DateTime<Utc>;

struct Event {
    at: Time,
    source: Source,
    bytes: Vec<u8>,
}

enum Source {
    File(PathBuf),
    Hook,
}

impl Event {
    fn hook(at: Time, payload: &Value) -> Self {
        Self {
            at,
            source: Source::Hook,
            bytes: payload.to_string().into_bytes(),
        }
    }

    fn permission(at: Time, mut request: Value) -> Self {
        request["hook_event_name"] = json!("PermissionRequest");
        request
            .as_object_mut()
            .expect("payload")
            .remove("tool_use_id");
        Self::hook(at, &request)
    }

    fn line(at: Time, path: &Path, line: &Value) -> Self {
        let mut bytes = line.to_string().into_bytes();
        bytes.push(b'\n');
        Self {
            at,
            source: Source::File(path.to_owned()),
            bytes,
        }
    }
}

fn claude() -> Vec<Event> {
    let fixture = scry_harness_claude_code::fixture::Fixture::new();
    let mut events = Vec::new();
    let mut at = Time::UNIX_EPOCH;
    let mut tool = at;
    for file in [&fixture.main, &fixture.subagent] {
        for text in &file.lines {
            let mut line: Value = serde_json::from_str(text).expect("transcript");
            if let Some(time) = line["timestamp"].as_str() {
                at = time.parse().expect("transcript time");
            }
            match line
                .pointer("/message/content/0/type")
                .and_then(Value::as_str)
            {
                Some("tool_use") => tool = at,
                Some("tool_result") => {
                    line["message"]["content"][0]["is_error"] = json!(true);
                    line["message"]["content"][0]["content"] = json!("Exit code 1");
                    line["toolUseResult"]["status"] = json!("failed");
                }
                _ => {}
            }
            events.push(Event::line(at, &file.path, &line));
            if line["subtype"] == "stop_hook_summary" {
                break;
            }
        }
    }
    let child_end = at;
    let end = events.iter().map(|e| e.at).max().expect("a turn");
    for hook in fixture.hooks {
        let mut payload: Value = serde_json::from_str(&hook.body).expect("hook");
        let at = match hook.event {
            "SessionStart" => events[0].at - TimeDelta::seconds(2),
            "UserPromptSubmit" => events[0].at - TimeDelta::seconds(1),
            "PreToolUse" => {
                events.push(Event::permission(
                    tool + TimeDelta::milliseconds(200),
                    payload.clone(),
                ));
                tool + TimeDelta::milliseconds(100)
            }
            "SubagentStart" => tool + TimeDelta::milliseconds(300),
            "SubagentStop" => child_end + TimeDelta::milliseconds(100),
            "PostToolUse" => {
                payload["hook_event_name"] = json!("PostToolUseFailure");
                payload
                    .as_object_mut()
                    .expect("payload")
                    .remove("tool_response");
                payload["error"] = json!("Exit code 1");
                child_end + TimeDelta::milliseconds(200)
            }
            "Stop" => end,
            "Notification" => end + TimeDelta::seconds(1),
            "SessionEnd" => end + TimeDelta::seconds(2),
            event => panic!("unexpected hook {event}"),
        };
        events.push(Event::hook(at, &payload));
    }
    events
}

fn codex() -> Vec<Event> {
    let fixture = scry_harness_codex::Fixture::new("/config/codex".into());
    let mut events = Vec::new();
    let mut end = None;
    for (path, text) in &fixture.rollouts {
        let thread = path.file_stem().expect("rollout").to_string_lossy();
        let child = thread.ends_with("thread-2");
        if !child && !thread.ends_with("thread-1") {
            continue;
        }
        for text in text.lines() {
            let mut line: Value = serde_json::from_str(text).expect("rollout");
            let at = line["timestamp"]
                .as_str()
                .expect("time")
                .parse()
                .expect("rollout time");
            if !child && line["payload"]["type"] == "task_complete" {
                end = Some(at);
            }
            if child && line["type"] == "session_meta" {
                line["payload"]["source"] =
                    json!({"subagent":{"thread_spawn":{"parent_thread_id":"thread-1","depth":1}}});
                line["payload"]["parent_thread_id"] = json!("thread-1");
                line["payload"]["session_id"] = json!("thread-1");
            }
            if line["payload"]["item"]["id"] == "exec-resp-1-1-1" {
                line["payload"]["item"]["status"] = json!("failed");
                line["payload"]["item"]["exit_code"] = json!(1);
            }
            events.push(Event::line(at, path, &line));
        }
    }
    let first = fixture.calls[0].time;
    let end = end.expect("the parent's last turn");
    // Use the six PostModelRequest payloads from the main thread of the join check.
    for (payload, call) in fixture.hooks.iter().zip(&fixture.calls) {
        if call.thread_id.as_str() == "thread-1" {
            events.push(Event::hook(
                call.time,
                &serde_json::from_str(payload).expect("hook"),
            ));
        }
    }
    let prompt = json!({
        "session_id":"thread-1", "turn_id":"turn-1-1", "hook_event_name":"UserPromptSubmit",
        "prompt":"Run the command."
    });
    events.push(Event::hook(first - TimeDelta::seconds(1), &prompt));
    let payload = json!({
        "session_id":"thread-1", "turn_id":"turn-1-1", "hook_event_name":"PreToolUse",
        "tool_use_id":"exec-resp-1-1-1", "tool_name":"Bash", "tool_input":{"command":"echo 0"}
    });
    events.push(Event::hook(first, &payload));
    events.push(Event::permission(
        first + TimeDelta::milliseconds(10),
        payload,
    ));
    events.push(Event::hook(end, &json!({
        "session_id":"thread-1", "turn_id":"turn-1-2", "hook_event_name":"Stop", "stop_hook_active":false
    })));
    events
}

// Sum the requests chosen in the transcript fixture and the two join-check threads.
// The join check's gpt-test has no list price. Claude's fixture uses Opus throughout.
fn fixture_totals(name: HarnessName) -> BTreeMap<SessionId, Totals> {
    use scry_harness_claude_code::fixture::{AGENT_ID, SESSION_ID};
    let counts = match name {
        HarnessName::ClaudeCode => [
            (SESSION_ID, 2, [5, 9_000, 0, 9_450, 360]),
            (AGENT_ID, 1, [5, 4_000, 300, 0, 80]),
        ],
        HarnessName::Codex => [
            ("thread-1", 6, [12_985, 112_512, 0, 0, 267]),
            ("thread-2", 6, [15_400, 97_024, 0, 0, 317]),
        ],
    };
    counts
        .into_iter()
        .map(
            |(
                session,
                calls,
                [
                    input_uncached,
                    cache_read,
                    cache_write_5m,
                    cache_write_1h,
                    output,
                ],
            )| {
                let tokens = Tokens {
                    input_uncached,
                    cache_read,
                    cache_write_5m,
                    cache_write_1h,
                    output,
                };
                let cost_nano_usd = match name {
                    HarnessName::ClaudeCode => Model::Opus.cost_nano_usd(&tokens, 0),
                    HarnessName::Codex => 0,
                };
                (
                    session_id(name, session),
                    Totals {
                        calls,
                        tokens,
                        reasoning: 0,
                        cost_nano_usd,
                    },
                )
            },
        )
        .collect()
}

const SEED: &str = "SCRY_ORDER_SEED";

#[tokio::test]
#[expect(clippy::print_stdout, reason = "the seed to repeat the failing order")]
async fn file_and_hook_order_preserves_the_timeline_and_live_state() {
    let first = first_seed(SEED);
    println!("orders from {SEED}={first}");
    for ((name, harness), mut events) in HarnessName::ALL
        .into_iter()
        .zip(harnesses())
        .zip([claude(), codex()])
    {
        let harness = harness.as_ref();
        events.sort_by_key(|event| event.at);
        let ordered: Vec<_> = (0..events.len()).collect();
        let reference = play(name, harness, &events, &ordered, ordered.len()).await;
        let expected = fixture_totals(name);
        assert_eq!(reference.totals, expected);
        let sessions = &reference.sessions;
        assert_eq!(sessions.len(), 2);
        assert!(reference.totals.keys().eq(sessions.keys()));
        assert!(sessions.iter().any(|(id, session)| session.root != *id));
        for session in sessions.values() {
            assert!(
                matches!(session.state, SessionState::Finished { .. }),
                "{session:?}"
            );
        }
        let tables: HashSet<_> = reference.rows.iter().map(CoreRow::table).collect();
        assert!(tables.contains(&CoreTable::Turn));
        assert!(tables.contains(&CoreTable::TurnEnd));
        for seed in (0..20).map(|index| first.wrapping_add(index)) {
            println!("{name:?} {SEED}={seed}");
            let (order, restart) = shuffled(&events, seed);
            let actual = play(name, harness, &events, &order, restart).await;
            assert_eq!(actual.totals, expected);
            assert_eq!(actual.sessions, reference.sessions);
            assert_eq!(actual.links, reference.links);
            assert_eq!(actual.rows.len(), reference.rows.len());
            for (got, want) in actual.rows.iter().zip(&reference.rows) {
                assert_eq!(got, want);
            }
        }
    }
}

// Rotate the early and late hooks so every hook crosses both files in 20 runs.
// The early hook repeats after restart. A different hook arrives there for the first time.
fn shuffled(events: &[Event], seed: u64) -> (Vec<usize>, usize) {
    let mut random = Random::new(seed);
    let mut files = BTreeMap::<_, Vec<_>>::new();
    let mut hooks = Vec::new();
    for (index, event) in events.iter().enumerate().rev() {
        match &event.source {
            Source::File(path) => files.entry(path).or_default().push(index),
            Source::Hook => hooks.push(index),
        }
    }
    assert_eq!(hooks.len(), 10);
    hooks.rotate_left(usize::try_from(seed % 10).expect("a hook index"));
    let early = hooks.pop().expect("first hook");
    let late = hooks.pop().expect("last hook");
    let mut slots: Vec<_> = files.values().flatten().copied().chain(hooks).collect();
    let mut order = vec![early];
    while !slots.is_empty() {
        let index = slots.swap_remove(random.index(slots.len()));
        order.push(match &events[index].source {
            Source::Hook => index,
            Source::File(path) => files.get_mut(path).expect("file").pop().expect("file line"),
        });
    }
    let first = order
        .iter()
        .position(|&i| matches!(events[i].source, Source::File(_)))
        .expect("a file");
    let restart = first + 1 + random.index(order.len() - first);
    order.insert(restart + random.index(order.len() + 1 - restart), early);
    order.push(late);
    (order, restart)
}

struct Snapshot {
    totals: BTreeMap<SessionId, Totals>,
    rows: Vec<CoreRow>,
    links: Vec<Link>,
    sessions: BTreeMap<SessionId, crate::LiveSession>,
}

async fn play(
    name: HarnessName,
    harness: &dyn Harness,
    events: &[Event],
    order: &[usize],
    restart: usize,
) -> Snapshot {
    let mut import = Import::new();
    let now = observed_time();
    let dir = import.home.path().join("state");
    std::fs::create_dir(&dir).expect("state folder");
    for indices in [&order[..restart], &order[restart..]] {
        if indices.is_empty() {
            continue;
        }
        let cursors = CursorFile::load(&dir).await.expect("loads cursors");
        if !import.records.is_empty() {
            import.restart(&cursors).await;
        }
        let states = Arc::clone(&import.tailers[0].states);
        let spool = Spool::new(dir.join("spool"), None, Arc::default());
        spool.create().await;
        let (sink, mut queue) = mpsc::channel(1);
        let reader = spool.reader_without_resend(crate::hook::declared_streams(&harnesses()), sink);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(reader.run(cancel.clone()));
        for &index in indices {
            let Event { at, source, bytes } = &events[index];
            match source {
                Source::File(path) => {
                    let modified = now - Duration::from_millis((events.len() - index) as u64);
                    import
                        .deliver_line(name, path, bytes, modified, &cursors)
                        .await;
                }
                Source::Hook => {
                    let id = hook_id(index);
                    states.hook(harness, bytes, &id, *at);
                    let nanos = at
                        .timestamp_nanos_opt()
                        .expect("hook time")
                        .try_into()
                        .expect("positive");
                    spool
                        .write_hook(harness.def().kind.clone(), id, nanos, bytes.clone().into())
                        .await
                        .expect("spooled");
                    let queued = tokio::time::timeout(POLL, queue.recv())
                        .await
                        .expect("spool reader")
                        .expect("queued");
                    assert_eq!(queued.observed_unix_nanos, nanos);
                    let request = import.envelope.wrap_captured(std::slice::from_ref(&queued));
                    import.records.extend(records(&request));
                    let Kept::Spool(path) = queued.kept else {
                        panic!("spooled")
                    };
                    assert!(crate::spool::remove(&path).await);
                }
            }
        }
        check_hooks(&states, harness, name, events, indices);
        cancel.cancel();
        task.await.expect("spool task").expect("reader");
        cursors.save().await.expect("persists acknowledged files");
    }
    assert_eq!(import.records.len(), order.len());
    // Give each source event a distinct stable raw reference. Physical insert
    // positions vary with delivery order and are not part of the timeline.
    for (record, &index) in import.records.iter_mut().zip(order) {
        record.offset = index as u64;
        let RawSignal::Log(log) = &record.signal else {
            panic!("log record")
        };
        let event = &events[index];
        let body = event.bytes.strip_suffix(b"\n").unwrap_or(&event.bytes);
        assert_eq!(log.body.as_bytes(), body);
        if matches!(event.source, Source::Hook) {
            assert_eq!(log.attributes[envelope::HOOK_ID], hook_id(index).as_str());
            assert_eq!(log.timestamp, event.at);
        }
    }
    let normalizers = harness.normalizers();
    let rows = import
        .records
        .iter()
        .flat_map(|record| test_util::rows(&normalizers, &record.readable()));
    let mut rows: Vec<_> = TableRows::group(rows)
        .into_iter()
        .flat_map(|table| table.into_rows().into_vec())
        .collect();
    let links = check_permission(harness, &rows);
    rows.sort_by_key(|row| (row.table(), row.header().event_id));
    Snapshot {
        totals: import.totals(),
        rows,
        links,
        sessions: import.tailers[0].states.snapshot(now.into()),
    }
}

// A finished turn can hide a missing or stale hook. Check the live evidence
// from each run against those same invocations in time order, once each.
fn check_hooks(
    states: &SessionStates,
    harness: &dyn Harness,
    name: HarnessName,
    events: &[Event],
    indices: &[usize],
) {
    let mut expected = BTreeMap::<_, scry_pipeline::HookFold>::new();
    for (index, event) in events.iter().enumerate() {
        if matches!(event.source, Source::Hook)
            && indices.contains(&index)
            && let Some((session, fact)) =
                harness.hook_fact(&event.bytes, &hook_id(index), event.at)
        {
            expected
                .entry(session_id(name, session.as_str()))
                .or_default()
                .join(fact);
        }
    }
    assert_eq!(states.hooks(), expected);
}

fn hook_id(index: usize) -> scry_schema::HookId {
    format!("hook-{index}").parse().expect("hook id")
}

impl Import {
    async fn restart(&mut self, cursors: &CursorFile) {
        let turns = self.tailers[0].states.turns();
        let count = self.records.len();
        self.forget_cursors();
        for tailer in &mut self.tailers {
            tailer.cursors = cursors.subscribe_files();
        }
        self.read().await;
        assert_eq!(self.records.len(), count, "acknowledged lines were resent");
        for tailer in &mut self.tailers {
            tailer.initial = None;
        }
        let states = &self.tailers[0].states;
        states.restoring.close();
        states.restoring.wait().await;
        assert_eq!(states.turns(), turns);
    }

    async fn deliver_line(
        &mut self,
        name: HarnessName,
        relative: &Path,
        bytes: &[u8],
        modified: SystemTime,
        cursors: &CursorFile,
    ) {
        self.write(name, relative, bytes);
        let path = self.home.path().join(folder(name)).join(relative);
        // Give each write a distinct time so we can wait for the live reader.
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("opens")
            .set_modified(modified)
            .expect("sets time");

        for tailer in &mut self.tailers {
            if tailer.harness.def().kind.as_str() != name.as_str()
                || !tailer.surface.matches(relative)
            {
                continue;
            }
            let session = tailer.harness.file_session(&path).expect("session");
            let lines = poll_lines(tailer, &mut self.lines, |_| {}).await;
            self.records.extend(records(&self.envelope.wrap(&lines)));
            assert_eq!(lines.len(), 1);
            cursors.advance(lines.into_iter().map(Line::into_cursor));
            tokio::time::timeout(
                POLL,
                tailer
                    .states
                    .wait_for_file(session_id(name, session.as_str()), modified),
            )
            .await
            .expect("live file read");
        }
    }
}

fn check_permission(harness: &dyn Harness, rows: &[CoreRow]) -> Vec<Link> {
    let failed = rows
        .iter()
        .find_map(|row| match row {
            CoreRow::ToolCallEnd(end) if end.status == StepStatus::Error => {
                Some(end.header.event_id)
            }
            _ => None,
        })
        .expect("a failed tool");
    assert!(
        rows.iter()
            .any(|row| matches!(row, CoreRow::ToolCall(call) if call.header.event_id == failed))
    );
    let wait = rows
        .iter()
        .find(|row| row.table() == CoreTable::Wait)
        .expect("permission wait");
    let linker = harness
        .linkers()
        .into_iter()
        .find(|linker| linker.reads().contains(&CoreTable::Wait))
        .expect("permission linker");
    let unit = wait.unit(linker.unit()).expect("permission unit");
    let inputs: Vec<_> = rows
        .iter()
        .filter(|row| {
            linker.reads().contains(&row.table()) && row.unit(linker.unit()) == Some(unit)
        })
        .cloned()
        .collect();
    let mut links = linker.link(&LinkInput {
        unit,
        rows: &inputs,
        related: &[],
        raw: RawLines::Read(&[]),
    });
    assert!(
        links.contains(&Link::Edge {
            kind: EdgeKind::ParentToolCall,
            child: wait.header().event_id,
            parent: failed
        }),
        "{links:?}, {inputs:?}"
    );
    links.sort_unstable();
    links
}
