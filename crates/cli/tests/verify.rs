//! Compare invented files with the report's count and with answers a stand-in server gives.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use scry_known_totals::{Harness, History, Trouble};
use scry_schema::{HarnessKind, LlmCallId, Owner, SessionId};
use serde_json::{Value, json};
use tempfile::tempdir;

const FILE: &str = ".claude/projects/demo/s.jsonl";
const OWNER: Owner<'_> = Owner::Harness(&HarnessKind::ClaudeCode);

/// Writes a file as if an agent had left it an hour ago, long after a server counted it.
fn write(home: &Path, file: &str, bytes: impl AsRef<[u8]>) {
    let path = home.join(file);
    fs::create_dir_all(path.parent().expect("write history")).expect("write history");
    fs::write(&path, bytes).expect("write history");
    age(&path, Duration::from_hours(1));
}

#[expect(
    clippy::disallowed_methods,
    reason = "the command judges a file's age by the clock"
)]
fn age(path: &Path, by: Duration) {
    let file = fs::File::options().append(true).open(path);
    let written = SystemTime::now() - by;
    file.and_then(|file| file.set_modified(written))
        .expect("sets the time");
}

fn verify(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_scry"));
    command.env_clear().env("HOME", home).arg("verify");
    command
}

fn run(command: &mut Command, code: i32) -> String {
    read(command.output(), code)
}

fn read(output: io::Result<Output>, code: i32) -> String {
    let output = output.expect("verify output");
    let stdout = String::from_utf8(output.stdout).expect("verify output");
    let stderr = String::from_utf8(output.stderr).expect("verify output");
    assert_eq!(output.status.code(), Some(code), "{stdout} {stderr}");
    assert!(!stdout.contains("conversation text") && !stderr.contains("conversation text"));
    if code == 1 {
        return stderr;
    }
    stdout
}

fn example(home: &Path) {
    let mut lines = String::new();
    for id in ["a", "b", "c"] {
        let reply = json!({"type":"assistant","sessionId":"s","requestId":id,"uuid":id,
            "timestamp":"2026-01-02T00:00:00+05:45",
            "message":{"id":id,"model":"claude-opus-5-5","stop_reason":"end_turn",
                "content":[{"type":"text","text":"conversation text"}],
                "usage":{"input_tokens":10,"output_tokens":2}}});
        writeln!(lines, "{reply}").expect("write reply");
    }
    let reading = json!({"type":"cost-state","sessionId":"s","startTime":1,
        "modelUsage":{"claude-opus-5-5":{"inputTokens":30,"outputTokens":6}}});
    write(home, FILE, format!("{lines}{reading}\n{reading}\n"));
}

#[test]
fn all_dates_include_forks_and_match_the_invented_totals() {
    let dir = tempdir().expect("valid comparison");
    let home = dir.path();
    let mut calls = 0;
    let mut tokens = 0;
    for harness in Harness::ALL {
        let folder = home.join(if harness == Harness::Codex {
            ".codex"
        } else {
            ".claude"
        });
        for (seed, trouble) in Trouble::of(harness).iter().enumerate() {
            let history = History::invent(harness, &[*trouble], seed as u64);
            for call in &history.calls {
                calls += 1;
                tokens += call.tokens().prompt() + call.tokens().output;
            }
            for file in history.files {
                write(
                    &folder,
                    file.path.to_str().expect("valid comparison"),
                    file.bytes,
                );
            }
        }
    }
    for zone in ["UTC", "America/Los_Angeles", "Asia/Kathmandu"] {
        let output = run(verify(home).env("TZ", zone).arg("--json"), 0);
        let check: Value = serde_json::from_str(&output).expect("valid comparison");
        assert_eq!(check["source"], "scry report");
        assert_eq!(check["scry"]["calls"], calls);
        assert_eq!(check["scry"]["tokens"], tokens);
        assert_eq!(check["separate"], check["scry"]);
        assert_eq!(check["differences"], json!([]));
    }
}

#[test]
fn claude_covers_only_the_session_with_the_reading() {
    let dir = tempdir().expect("valid comparison");
    let home = dir.path();
    example(home);
    for width in [60, 80, 120] {
        let text = run(verify(home).env("COLUMNS", width.to_string()), 0);
        assert!(
            text.lines().all(|line| line.chars().count() <= width),
            "{text}"
        );
        let same = "scry agrees with a separate count of the same files.";
        assert_eq!(text.lines().last(), Some(same));
        let row = text
            .lines()
            .find(|l| l.starts_with("  in 1 session "))
            .expect("valid comparison");
        assert_eq!(
            row.split_whitespace().collect::<Vec<_>>(),
            ["in", "1", "session", "36", "36", "36"]
        );
    }
    let check: Value =
        serde_json::from_str(&run(verify(home).arg("--json"), 0)).expect("valid comparison");
    assert_eq!(
        check["claude"],
        json!([{"file":home.join(FILE),"line":5,"start_ms":1,"scry":36,"separate":36,"claude":36}])
    );
}

/// Runs the command against a server that gives `answer` once, calling `during_read` before.
fn serve(
    home: &Path,
    (status, body): (u16, &Value),
    during_read: impl FnOnce(),
    code: i32,
    args: &[&str],
) -> String {
    serve_pages(home, &[("", status, body)], during_read, code, args)
}

/// Like [`serve`], with one answer for each query the command must send, in order.
fn serve_pages(
    home: &Path,
    answers: &[(&str, u16, &Value)],
    during_read: impl FnOnce(),
    code: i32,
    args: &[&str],
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("server fixture");
    let port = listener.local_addr().expect("server fixture").port();
    write(
        home,
        ".config/scry/config.toml",
        format!("[server]\nadmin_port = {port}\ndelete_sessions_after_days = 30\n"),
    );
    let keys = [
        "CLICKHOUSE_PASSWORD",
        "POSTGRES_PASSWORD",
        "CLICKHOUSE_READER_PASSWORD",
        "CLICKHOUSE_FEATURE_PASSWORD",
        "POSTGRES_FEATURE_PASSWORD",
        "SIGN_IN_KEY",
    ];
    write(
        home,
        ".local/state/scry/secrets.env",
        keys.map(|key| format!("SCRY_{key}=synthetic\n")).concat(),
    );
    let mut cmd = verify(home);
    cmd.args(args);
    std::thread::scope(|scope| {
        let output = scope.spawn(|| {
            let output = cmd.output();
            // Ends the wait for a request the command never sent, which then fails the test.
            drop(TcpStream::connect(("127.0.0.1", port)));
            read(output, code)
        });
        let mut during_read = Some(during_read);
        for (query, status, body) in answers {
            let (mut stream, _) = listener.accept().expect("server fixture");
            let request = BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|s| !s.is_empty())
                .collect::<Vec<_>>();
            assert_eq!(
                request.first().cloned().unwrap_or_default(),
                format!("GET /api/v0/admin/verify{query} HTTP/1.0")
            );
            assert!(
                request
                    .iter()
                    .any(|s| s == "Authorization: Bearer synthetic")
            );
            if let Some(during_read) = during_read.take() {
                during_read();
            }
            write!(stream, "HTTP/1.0 {status} Any\r\n\r\n{body}").expect("server fixture");
        }
        output.join().expect("server fixture")
    })
}

fn page(lines: &[Value]) -> Value {
    json!({"table":42,"lines":lines,"importing":false,"next":null})
}

/// What `--json` says when the server counts `lines`.
fn check(home: &Path, lines: &[Value], code: i32) -> Value {
    let output = serve(home, (200, &page(lines)), || {}, code, &["--json"]);
    serde_json::from_str(&output).expect("the JSON")
}

fn line(id: &str, input: u64) -> Value {
    json!({"event":LlmCallId::derive(OWNER,&[&id.parse().expect("server fixture")]),
        "session":SessionId::derive(OWNER,&[&"s".parse().expect("server fixture")]),
        "calls":1,"tokens":[input,0,0,0,2,0],"reasoning":0,"unlisted":false})
}

/// What a running total of session `name` holds beyond its calls.
fn rest(name: &str, input: u64) -> Value {
    let mut rest = line(name, input);
    rest["session"] = json!(SessionId::derive(
        OWNER,
        &[&name.parse().expect("server fixture")]
    ));
    rest["calls"] = json!(0);
    rest["tokens"][4] = json!(0);
    rest["unlisted"] = json!(true);
    rest
}

/// Adds a total of Claude Code's own that holds `more` tokens than the replies of [`example`].
fn example_with_more(home: &Path, more: u64) {
    example(home);
    let replies = fs::read_to_string(home.join(FILE)).expect("the example");
    let replies = replies.lines().take(3).collect::<Vec<_>>().join("\n");
    let total = json!({"type":"cost-state","sessionId":"s","startTime":1,
        "modelUsage":{"claude-opus-5-5":{"inputTokens":30 + more,"outputTokens":6}}});
    write(home, FILE, format!("{replies}\n{total}\n"));
}

#[test]
fn tokens_in_no_call_count_on_both_sides_and_never_fail_the_check() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    example_with_more(home, 100);
    let check = |more: &[Value]| {
        let calls = ["a", "b", "c"].map(|id| line(id, 10));
        check(home, &[&calls[..], more].concat(), 0)
    };
    let both: Value = serde_json::from_str(&run(verify(home).arg("--json"), 0)).unwrap();
    for result in [both, check(&[rest("s", 60), rest("s", 40)])] {
        assert_eq!(result["scry"], result["separate"]);
        assert_eq!(result["scry"]["calls"], 3);
        assert_eq!(result["scry"]["tokens"], 136);
        assert_eq!(result["scry"]["unlisted"], 100);
        let claude = &result["claude"][0];
        assert_eq!(
            [&claude["scry"], &claude["separate"], &claude["claude"]],
            [136; 3]
        );
    }
    let fewer = check(&[rest("s", 90)]);
    assert_eq!(fewer["scry"]["unlisted"], 90);
    assert_eq!(fewer["separate"]["unlisted"], 100);
    assert_eq!(fewer["claude"][0]["scry"], 126);
    assert_eq!(fewer["differences"], json!([]));
    let gone = check(&[rest("s", 100), rest("gone", 7)]);
    assert_eq!(gone["scry"], gone["separate"]);
    assert_eq!(gone["without_file"]["unlisted"], 7);

    // Only scry finds a rest here, in a session whose file is there.
    example(home);
    let only_scry = check(&[rest("s", 7)]);
    assert_eq!(only_scry["scry"]["unlisted"], 7);
    assert_eq!(only_scry["without_file"]["unlisted"], 0);
    assert_eq!(only_scry["claude"][0]["scry"], 43);
}

#[test]
fn a_running_total_is_left_out_with_a_file_of_its_subagents() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    example_with_more(home, 100);
    let file = ".claude/projects/demo/s/subagents/agent-x.jsonl";
    write(home, file, "{}\n");
    let calls = ["a", "b", "c"].map(|id| line(id, 10));
    assert_eq!(check(home, &calls, 0)["separate"]["unlisted"], 100);
    age(&home.join(file), Duration::ZERO);
    let result = check(home, &calls, 0);
    assert_eq!(result["files_left_out"], json!([home.join(file)]));
    assert_eq!(result["separate"]["unlisted"], 0);
    assert_eq!(result["separate"]["calls"], 3);
    assert_eq!(result["claude"], json!([]));

    example(home);
    let result = check(home, &[&calls[..], &[rest("s", 7)]].concat(), 0);
    assert_eq!(result["scry"]["unlisted"], 0);

    // Only scry finds a rest here, in a file that is left out.
    example(home);
    age(&home.join(FILE), Duration::ZERO);
    let result = check(home, &[rest("s", 7)], 0);
    assert_eq!(result["scry"]["tokens"], 0);
    assert_eq!(result["without_file"]["tokens"], 0);
}

#[test]
fn a_recent_total_without_listed_calls_is_left_out_on_both_sides() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let reading = json!({"type":"cost-state","sessionId":"s","startTime":1,"modelUsage":{}});
    write(home, FILE, format!("{reading}\n"));
    let text = serve(home, (200, &page(&[rest("s", 7)])), || {}, 0, &[]);
    assert_eq!(
        text.lines().last(),
        Some("No calls to check. Unassigned tokens differ (exit 0).")
    );
    age(&home.join(FILE), Duration::ZERO);
    let result = check(home, &[rest("s", 7)], 0);
    assert_eq!(result["scry"]["tokens"], 0);
    assert_eq!(result["claude"], json!([]));

    // The file need not have a reading yet for the server to have received one.
    write(home, FILE, "{\"type\":\"system\",\"sessionId\":\"s\"}\n");
    age(&home.join(FILE), Duration::ZERO);
    assert_eq!(check(home, &[rest("s", 7)], 0)["scry"]["tokens"], 0);
}

#[test]
fn missing_changed_and_doubled_calls_each_name_the_right_line() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    example(home);
    let original = [line("a", 10), line("b", 10), line("c", 10)];
    let check = |lines: &[Value], code| check(home, lines, code);
    let agreed = check(&original, 0);
    assert_eq!(agreed["source"], "scry server");
    assert_eq!(agreed["scry"]["tokens"], 36);
    let mut copies = original;
    for copy in &mut copies {
        copy["session"] = json!(SessionId::derive(OWNER, &[&"fork".parse().unwrap()]));
    }
    assert_eq!(check(&copies, 0)["claude"][0]["scry"], 36);
    // The same number of tokens, of another kind.
    let mut moved = line("a", 0);
    moved["tokens"][1] = json!(10);
    for (index, single) in [
        vec![line("b", 10), line("c", 10)],
        vec![line("a", 10), line("b", 11), line("c", 10)],
        vec![line("a", 10), line("b", 10), line("c", 10), line("c", 10)],
        vec![moved, line("b", 10), line("c", 10)],
    ]
    .into_iter()
    .enumerate()
    {
        let result = check(&single, 3);
        let diffs = result["differences"].as_array().unwrap();
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0]["line"], index % 3 + 1);
        assert_eq!(diffs[0]["file"], json!(home.join(FILE)));
    }
    let broken = [line("b", 11), line("c", 10), line("c", 10)];
    let changed = check(&broken, 3);
    let differences = changed["differences"].as_array().unwrap();
    assert_eq!(differences.len(), 3);
    for (i, (calls, tokens)) in [(0, 0), (1, 13), (2, 24)].into_iter().enumerate() {
        let diff = &differences[i];
        assert_eq!(diff["file"], json!(home.join(FILE)));
        assert_eq!(diff["line"], i + 1);
        assert_eq!(diff["scry"]["calls"], calls);
        assert_eq!(diff["scry"]["tokens"], tokens);
        assert_eq!(diff["separate"]["calls"], 1);
        assert_eq!(diff["separate"]["tokens"], 12);
    }
    let text = serve(home, (200, &page(&broken)), || {}, 3, &[]);
    assert_eq!(text.lines().filter(|l| l.contains("s.jsonl:")).count(), 3);
    assert!(run(verify(home).arg("--files"), 0).contains("scry report"));
    assert!(run(&mut verify(home), 0).contains("scry report"));
}

#[test]
fn opposite_errors_survive_equal_totals_without_a_display_limit() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let mut replies = String::new();
    let mut lines = Vec::new();
    for i in 0..32 {
        let id = format!("req-{i}");
        let reply = json!({"type":"assistant","sessionId":"s","requestId":id,"uuid":id,
            "timestamp":"2026-01-02T00:00:00Z",
            "message":{"id":id,"model":"claude-opus-5-5","stop_reason":"end_turn",
                "usage":{"input_tokens":10,"output_tokens":2}}});
        writeln!(replies, "{reply}").unwrap();
        lines.push(line(&id, if i % 2 == 0 { 9 } else { 11 }));
    }
    write(home, FILE, replies);
    let check = check(home, &lines, 3);
    assert_eq!(check["scry"], check["separate"]);
    assert_eq!(check["differences"].as_array().unwrap().len(), 32);
    let text = serve(home, (200, &page(&lines)), || {}, 3, &[]);
    assert_eq!(text.lines().filter(|l| l.contains("s.jsonl:")).count(), 32);
    let last = "s.jsonl:32: scry counts 13 tokens, the separate count 12 tokens (input 11 and 10)";
    assert!(text.contains(last), "{text}");
    assert!(text.contains("differ on 32 calls."), "{text}");
}

#[test]
fn a_session_written_during_the_check_is_left_out_and_the_others_still_count() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    example(home);
    let other = ".claude/projects/demo/live.jsonl";
    let live = json!({"type":"assistant","sessionId":"live","requestId":"live","uuid":"live",
        "message":{"id":"live","stop_reason":"end_turn","usage":{"input_tokens":1}}});
    write(home, other, format!("{live}\n"));
    let counted = [line("a", 10), line("b", 10), line("c", 10), line("new", 10)];
    // The server already has a reply the separate reading came too early for.
    let more = live.to_string().replace("\"live\"", "\"new\"");
    let grow = || write(home, other, format!("{live}\n{more}\n"));
    let output = serve(home, (200, &page(&counted)), grow, 0, &["--json"]);
    let result: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(result["files_left_out"], json!([home.join(other)]));
    assert_eq!(result["scry"]["calls"], 3);
    let wrong = [line("a", 10), line("b", 10), line("c", 11)];
    let grow = || write(home, other, format!("{live}\n"));
    serve(home, (200, &page(&wrong)), grow, 3, &[]);
    let vanish = || fs::remove_file(home.join(other)).unwrap();
    let output = serve(home, (200, &page(&counted[..3])), vanish, 0, &["--json"]);
    let result: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(result["files_left_out"], json!([home.join(other)]));
}

#[test]
fn a_server_answers_neither_for_what_was_just_written_nor_for_what_it_never_read() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    example(home);
    for (by, left_out, excludes) in [(1, 1, false), (20, 0, false), (40 * 24 * 60, 0, true)] {
        age(&home.join(FILE), Duration::from_mins(by));
        let code = if by == 20 { 3 } else { 0 };
        let result = check(home, &[], code);
        let files = result["files_left_out"].as_array().unwrap();
        assert_eq!(files.len(), left_out, "{by} minutes");
        assert_eq!(result["excludes_sessions"], excludes, "{by} minutes");
        let readings = result["claude"].as_array().unwrap().len();
        assert_eq!(readings, usize::from(by == 20), "{by} minutes");
        // The report read the same files itself a moment ago.
        let offline: Value =
            serde_json::from_str(&run(verify(home).args(["--files", "--json"]), 0)).unwrap();
        assert_eq!(offline["scry"]["calls"], 3, "{by} minutes");
    }
}

#[test]
fn usage_without_a_file_is_told_apart_from_a_difference() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    example(home);
    let calls = ["a", "b", "c", "gone"].map(|id| line(id, 10));
    let result = check(home, &calls, 0);
    assert_eq!(result["scry"]["calls"], 3);
    assert_eq!(result["without_file"]["calls"], 1);
    assert_eq!(result["without_file"]["tokens"], 12);
}

#[test]
fn a_path_neither_count_can_read_leaves_the_others_to_check() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    example(home);
    let link = home.join(".claude/projects/demo/link.jsonl");
    write(home, "elsewhere.jsonl", "{}\n");
    std::os::unix::fs::symlink(home.join("elsewhere.jsonl"), &link).unwrap();
    let broken = ".codex/sessions/2026/01/02/rollout-2026-01-02T00-00-00-t.jsonl.zst";
    write(home, broken, "not compressed");
    let result: Value = serde_json::from_str(&run(verify(home).arg("--json"), 0)).unwrap();
    assert_eq!(result["unread_paths"], json!([link, home.join(broken)]));
    assert_eq!(result["scry"]["calls"], 3);
    let served = check(home, &["a", "b", "c"].map(|id| line(id, 10)), 0);
    assert_eq!(served["unread_paths"], result["unread_paths"]);
}

#[test]
fn a_server_that_cannot_answer_points_to_the_check_without_it() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    example(home);
    let mut importing = page(&[]);
    importing["importing"] = json!(true);
    let busy = json!({"title":"Busy","detail":"The first usage count is loading."});
    // A server from before this command answers 404 without a body.
    for answer in [(200, &importing), (503, &busy), (404, &json!(null))] {
        let error = serve(home, answer, || {}, 1, &[]);
        assert!(error.contains("scry verify --files"), "{error}");
    }
}

#[test]
fn a_deleted_session_is_omitted_even_in_a_mixed_file() {
    use scry_pipeline::{DeletedSession, DeletedSessions, DeletionCause};
    let dir = tempdir().unwrap();
    let home = dir.path();
    example(home);
    fs::rename(
        home.join(FILE),
        home.join(".claude/projects/demo/mixed.jsonl"),
    )
    .unwrap();
    // Neither count reads the deleted session's own file, whoever's replies it holds.
    let other = json!({"type":"assistant","sessionId":"other","requestId":"other",
        "message":{"stop_reason":"end_turn","usage":{"input_tokens":1}}});
    write(home, FILE, format!("{other}\n"));
    let delete = || {
        let journal = home.join(".local/state/scry/deleted-sessions.jsonl");
        fs::create_dir_all(journal.parent().unwrap()).unwrap();
        DeletedSessions::load(journal)
            .unwrap()
            .add(DeletedSession {
                session_id: SessionId::derive(OWNER, &[&"s".parse().unwrap()]),
                harness: HarnessKind::ClaudeCode,
                deleted_at: chrono::DateTime::UNIX_EPOCH,
                cause: DeletionCause::Asked,
                keeps_usage: false,
            })
            .unwrap();
    };
    let error = serve(home, (200, &page(&[])), delete, 1, &[]);
    assert!(error.contains("deleted during the check"), "{error}");
    let offline = serde_json::from_str(&run(verify(home).args(["--files", "--json"]), 0)).unwrap();
    // The server may still count what it is about to remove.
    for check in [offline, check(home, &[line("a", 10), rest("s", 5)], 0)] {
        assert_eq!(check["excludes_sessions"], true);
        assert_eq!(check["scry"]["calls"], 0);
        assert_eq!(check["separate"]["calls"], 0);
        assert_eq!(check["without_file"]["tokens"], 0);
        assert_eq!(check["claude"], json!([]));
    }
}

#[test]
fn a_reply_only_scry_recognizes_still_has_a_line() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let reply = json!({"type":"assistant","sessionId":"s","uuid":"a",
        "timestamp":"2026-01-02T00:00:00Z",
        "message":{"model":"claude-opus-5-5","stop_reason":"end_turn",
            "usage":{"input_tokens":10,"output_tokens":2}}});
    write(home, FILE, format!("\n{reply}\n"));
    let result: Value = serde_json::from_str(&run(verify(home).arg("--json"), 3)).unwrap();
    let diff = &result["differences"][0];
    assert_eq!(diff["file"], json!(home.join(FILE)));
    assert_eq!(diff["line"], 2);
    assert_eq!(diff["scry"]["tokens"], 12);
    assert_eq!(diff["separate"]["tokens"], 0);
    let mut counted = line("a", 10);
    counted["event"] = diff["event"].clone();
    assert_eq!(check(home, &[counted.clone()], 3)["differences"][0], *diff);
    age(&home.join(FILE), Duration::ZERO);
    assert_eq!(check(home, &[counted], 0)["differences"], json!([]));
}

#[test]
fn every_page_of_one_table_counts() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    example(home);
    let mut first = page(&[line("a", 10)]);
    first["next"] = first["lines"][0]["session"].clone();
    let query = format!("?table=42&after={}", first["next"].as_str().unwrap());
    let last = page(&[line("b", 10), line("c", 10)]);
    let pages = [("", 200, &first), (&query, 200, &last)];
    serve_pages(home, &pages, || {}, 0, &[]);
    let repeated = [("", 200, &first), (&query, 200, &first)];
    let error = serve_pages(home, &repeated, || {}, 1, &[]);
    assert!(error.contains("repeated a page"), "{error}");
}

#[test]
fn cache_writes_of_no_stated_age_agree() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let reply = json!({"type":"assistant","sessionId":"s","requestId":"a","uuid":"a",
        "timestamp":"2026-01-02T00:00:00Z",
        "message":{"id":"a","model":"claude-opus-5-5","stop_reason":"end_turn",
            "usage":{"input_tokens":10,"cache_creation_input_tokens":5,"output_tokens":2}}});
    write(home, FILE, format!("{reply}\n"));
    let mut counted = line("a", 10);
    counted["tokens"][5] = json!(5);
    assert_eq!(check(home, &[counted], 0)["scry"]["tokens"], 17);
}

/// The whole text where each line of it applies.
#[test]
fn the_text_says_what_was_compared_and_what_was_not() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let text = |command: &mut Command| run(command, 0);
    insta::assert_snapshot!("no_calls", text(&mut verify(home)));
    write(
        home,
        FILE,
        json!({"type":"assistant","sessionId":"s","requestId":"a","uuid":"a",
        "timestamp":"2026-01-02T00:00:00Z",
        "message":{"id":"a","model":"claude-opus-5-5","stop_reason":"end_turn",
            "usage":{"input_tokens":1}}})
        .to_string()
            + "\n",
    );
    insta::assert_snapshot!("no_claude_total", text(&mut verify(home)));
    example(home);
    let calls = ["a", "b", "c", "gone"].map(|id| line(id, 10));
    for (name, claude, rest) in [
        ("claude_higher", 1000, vec![rest("s", 970)]),
        ("running_totals_differ", 1000, vec![rest("s", 900)]),
        ("claude_lower", 5, vec![]),
    ] {
        let lines = [&calls[..], &rest].concat();
        let path = home.join(FILE);
        let replies = fs::read_to_string(&path).unwrap();
        let replies = replies.lines().take(3).collect::<Vec<_>>().join("\n");
        let total = json!({"type":"cost-state","sessionId":"s","startTime":1,
            "modelUsage":{"claude-opus-5-5":{"inputTokens":claude}}});
        write(home, FILE, format!("{replies}\n{total}\n"));
        write(home, ".claude/projects/demo/live.jsonl", "{}\n");
        age(
            &home.join(".claude/projects/demo/live.jsonl"),
            Duration::ZERO,
        );
        write(home, ".claude/projects/demo/old.jsonl", "{}\n");
        age(
            &home.join(".claude/projects/demo/old.jsonl"),
            Duration::from_hours(24 * 40),
        );
        write(
            home,
            ".codex/sessions/2026/01/02/rollout-2026-01-02T00-00-00-t.jsonl.zst",
            "-",
        );
        insta::assert_snapshot!(name, serve(home, (200, &page(&lines)), || {}, 0, &[]));
    }
    let wrong = [line("a", 11), line("c", 10), line("c", 10)];
    let differs = serve(home, (200, &page(&wrong)), || {}, 3, &[]);
    insta::assert_snapshot!("differs", differs.replace(home.to_str().unwrap(), "~"));
}
