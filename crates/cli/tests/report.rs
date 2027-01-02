//! Exercise the installed command shape with isolated homes and no service or settings.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use scry_known_totals::{Harness, History, MISCOUNTED, Trouble};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tempfile::tempdir;

fn report(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_scry"));
    command
        .env_clear()
        .env("HOME", home)
        .env("TZ", "UTC")
        .env("NO_COLOR", "1")
        .env("SCRY_CONFIG", home)
        .arg("report");
    command
}

fn stdout(command: &mut Command) -> String {
    let output = command.output().expect("runs scry report");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

fn json(command: &mut Command) -> Value {
    serde_json::from_str(&stdout(command.arg("--json"))).expect("JSON report")
}

fn write(home: &Path, path: &Path, bytes: &[u8]) -> PathBuf {
    let file = home.join(path);
    fs::create_dir_all(file.parent().expect("path under the home")).expect("creates folders");
    fs::write(&file, bytes).expect("writes a session file");
    file
}

fn invent(home: &Path, harness: Harness, history: &History) {
    let folder = match harness {
        Harness::ClaudeCode => ".claude",
        Harness::Codex => ".codex",
    };
    for file in &history.files {
        write(&home.join(folder), &file.path, &file.bytes);
    }
}

fn exact(usage: &Value) -> u128 {
    usage["cost_usd"]
        .as_str()
        .expect("decimal cost as text")
        .replace('.', "")
        .parse()
        .expect("a dollar amount in units of 10 to the minus 15")
}

#[test]
fn every_breakdown_preserves_the_invented_calls_tokens_and_cost() {
    for harness in Harness::ALL {
        let troubles = Trouble::of(harness)
            .iter()
            .map(std::slice::from_ref)
            .chain(
                MISCOUNTED
                    .iter()
                    .filter(|m| m.harness == harness && m.troubles.len() > 1)
                    .map(|m| m.troubles),
            )
            .chain([&[][..]]);
        for (seed, case) in troubles.enumerate() {
            let home = tempdir().unwrap();
            let history = History::invent(harness, case, seed as u64);
            invent(home.path(), harness, &history);
            let expected = history.totals();
            let tokens: u64 = expected
                .values()
                .map(|t| t.tokens.prompt() + t.tokens.output)
                .sum();
            let cost: u128 = expected
                .values()
                .map(|t| u128::from(t.cost_nano_usd) * 1_000_000)
                .sum();
            for zone in ["UTC", "America/Los_Angeles", "Asia/Kathmandu"] {
                for by in ["day", "model", "project", "session", "agent", "subagent"] {
                    let output = json(
                        report(home.path())
                            .env("TZ", zone)
                            .args(["--all", "--by", by]),
                    );
                    let total = &output["total"];
                    let rows = output["rows"].as_array().unwrap();
                    assert_eq!(output["version"], 1);
                    assert_eq!(
                        total["calls"],
                        history.calls.len(),
                        "{harness:?} {case:?} {by}"
                    );
                    assert_eq!(total["tokens"], tokens, "{harness:?} {case:?}");
                    assert_eq!(exact(total), cost, "{harness:?} {case:?}");
                    for key in ["sessions", "calls", "tokens"] {
                        let sum: u64 = rows.iter().map(|r| r["usage"][key].as_u64().unwrap()).sum();
                        assert_eq!(total[key], sum, "{key} {case:?} {by}");
                    }
                    assert_eq!(rows.iter().map(|r| exact(&r["usage"])).sum::<u128>(), cost);
                    if by == "session" {
                        // A copy with no requester leaves no evidence to pin it to one holder.
                        if case == [Trouble::InteractiveForkWithoutRequester] {
                            assert!(output["uncertain_owners"].as_u64().unwrap() > 0);
                            let text = stdout(report(home.path()).arg("--since").arg("2000-01-01"));
                            assert!(text.contains("gaps cover all dates"));
                            continue;
                        }
                        assert_eq!(rows.len(), expected.len(), "{harness:?} {case:?}");
                        for (name, totals) in &expected {
                            let row =
                                rows.iter().find(|r| r["name"] == *name).unwrap_or_else(|| {
                                    panic!("{harness:?} {case:?} missing {name}: {rows:?}")
                                });
                            assert_eq!(row["agent"], harness.as_str());
                            assert!(row["project"].is_string());
                            assert!(row["started"].is_string());
                            let usage = &row["usage"];
                            assert_eq!(usage["calls"], totals.calls);
                            assert_eq!(
                                usage["tokens"],
                                totals.tokens.prompt() + totals.tokens.output
                            );
                            assert_eq!(exact(usage), u128::from(totals.cost_nano_usd) * 1_000_000);
                        }
                    }
                }
            }
        }
    }
}

const PATH: &str = ".claude/projects/demo/sample.jsonl";
const PRIVATE_TEXT: &str = "a conversation that must stay out of every report";

#[test]
fn first_run_and_help_fit_a_narrow_terminal_without_config() {
    let home = tempdir().unwrap();
    let cmd = || {
        let mut cmd = report(home.path());
        cmd.env("COLUMNS", "60").env("TZ", "America/Los_Angeles");
        cmd
    };
    let output = cmd().arg("--config").arg(home.path()).output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let roots = String::from_utf8(output.stderr).unwrap();
    assert!(text.starts_with("Last 7 days, "));
    assert!(
        text.lines()
            .next()
            .unwrap()
            .ends_with("America/Los_Angeles")
    );
    assert!(text.contains("No session files") && text.contains("Run a coding agent"));
    assert!(roots.contains("Claude Code  ~/.claude") && roots.contains("Codex  ~/.codex"));
    let help = stdout(cmd().arg("--help"));
    assert!(help.contains("--json") && help.contains("native ID"));
    for line in text.lines().chain(roots.lines()).chain(help.lines()) {
        assert!(line.chars().count() <= 60, "{line}");
    }
}

#[test]
fn a_model_change_and_a_subagent_split_one_project() {
    for harness in Harness::ALL {
        let home = tempdir().unwrap();
        let history = History::invent(harness, &[Trouble::Subagent, Trouble::ModelChange], 2);
        invent(home.path(), harness, &history);
        let groups = |by: &str| {
            let result = json(report(home.path()).args(["--all", "--by", by]));
            result["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["name"].as_str().unwrap().to_owned())
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(groups("agent"), [harness.as_str().to_owned()].into());
        assert_eq!(groups("project"), ["demo".to_owned()].into());
        let models = history
            .calls
            .iter()
            .flat_map(|c| &c.requests)
            .map(|r| r.model.as_str().to_owned())
            .collect();
        assert_eq!(groups("model"), models);
        let subs = groups("subagent");
        assert!(subs.contains("none"));
        assert_eq!(subs.len(), 2);
        assert!(subs.contains("unnamed"));
        assert!(subs.is_disjoint(&groups("session")));
    }
}

fn reply(id: &str, at: &str, model: &str) -> String {
    let line = json!({
        "type":"assistant","sessionId":"one","timestamp":at,"requestId":id,
        "uuid":id,"cwd":"/work/demo","message":{
            "id":id,"model":model,"stop_reason":"end_turn",
            "content":[{"type":"text","text":PRIVATE_TEXT}],
            "usage":{"input_tokens":1000,"output_tokens":100}
        }
    });
    format!("{line}\n")
}

#[test]
fn unreliable_labels_never_combine_sessions_and_starts_use_the_earliest_time() {
    let home = tempdir().unwrap();
    let mut lines = String::new();
    for (key, id, day) in [
        ("a", "one bad id", 2),
        ("b", "one bad id", 1),
        ("c", "another bad id", 1),
    ] {
        let mut line: Value = serde_json::from_str(&reply(
            key,
            &format!("2026-01-0{day}T12:00:00Z"),
            "claude-opus-5-5",
        ))
        .unwrap();
        line["sessionId"] = json!(id);
        writeln!(lines, "{line}").unwrap();
    }
    write(home.path(), Path::new(PATH), lines.as_bytes());
    let output = json(report(home.path()).args(["--all", "--by", "session"]));
    let rows = output["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["started"], "2026-01-01");
        assert_eq!(row["usage"]["sessions"], 1);
        assert_eq!(row["name"], "unknown");
    }
    let text = stdout(report(home.path()).args(["--all", "--by", "session"]));
    assert!(!text.contains("Sessions"));
    assert!(text.contains("unknown #1") && text.contains("unknown #2"));
    let invalid = report(home.path()).env("TZ", "No/Such").output().unwrap();
    assert!(!invalid.status.success() && invalid.stdout.is_empty());
}

#[test]
fn session_ids_stay_unique_after_sorting_and_starts_precede_the_selected_window() {
    let home = tempdir().unwrap();
    for (n, id) in ["12345678abc", "12345678def", "abcdef01234"]
        .into_iter()
        .enumerate()
    {
        let prompt = json!({"type":"user","sessionId":id,"timestamp":"2025-12-31T22:00:00Z",
            "cwd":"/work/demo","message":{"content":PRIVATE_TEXT}});
        let mut message: Value =
            serde_json::from_str(&reply(id, "2026-01-02T02:00:00Z", "claude-opus-5-5")).unwrap();
        message["sessionId"] = json!(id);
        message["message"]["usage"]["output_tokens"] = json!(n * 200);
        write(
            home.path(),
            Path::new(&format!(".claude/projects/demo/{id}.jsonl")),
            format!("{prompt}\n{message}\n").as_bytes(),
        );
    }
    let range = [
        "--since",
        "2026-01-01",
        "--until",
        "2026-01-02",
        "--time-zone",
        "America/Los_Angeles",
    ];
    let text = stdout(
        report(home.path())
            .env("COLUMNS", "60")
            .args(range)
            .args(["--by", "session"]),
    );
    assert!(text.lines().all(|line| line.chars().count() <= 60));
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some("1 Jan 2026 to 2 Jan 2026, America/Los_Angeles")
    );
    for id in ["abcdef01", "12345678d", "12345678a"] {
        assert!(
            text.contains(&format!("31 Dec 2025  demo  {id} ")),
            "{text}"
        );
    }
    assert!(text.find("abcdef01").unwrap() < text.find("12345678d").unwrap());
    assert!(text.find("12345678d").unwrap() < text.find("12345678a").unwrap());
    let days = stdout(report(home.path()).args(range));
    assert!(days.contains("Started"));
    assert!(
        days.lines().any(|s| s
            .split_whitespace()
            .take(5)
            .eq(["1", "Jan", "2026", "0", "3"])),
        "{days}"
    );
    let model = stdout(report(home.path()).args(range).args(["--by", "model"]));
    assert!(!model.contains("Sessions"));
    assert!(model.contains("3,600"));
    let full = stdout(report(home.path()).env("COLUMNS", "60").args([
        "--all",
        "--time-zone",
        "America/Argentina/Buenos_Aires",
    ]));
    assert!(
        full.starts_with("31 Dec 2025 to 1 Jan 2026, America/Argentina/Buenos_Aires\n"),
        "{full}"
    );
    assert!(full.contains("The files reach back to 31 Dec 2025."));
    let before_reply = stdout(report(home.path()).args(["--until", "2025-12-31"]));
    for output in [full, before_reply] {
        assert!(
            output.lines().any(|line| {
                line.split_whitespace()
                    .eq(["31", "Dec", "2025", "3", "0", "0", "$0.00"])
            }),
            "{output}"
        );
    }
}

#[test]
fn child_types_from_claude_results_combine_and_survive_a_cache_hit() {
    let home = tempdir().unwrap();
    let mut results = String::new();
    for (index, id) in ["child-alpha", "child-beta", "child-gamma"]
        .into_iter()
        .enumerate()
    {
        let mut line: Value =
            serde_json::from_str(&reply(id, "2026-01-02T00:00:03Z", "claude-opus-5-5")).unwrap();
        line["agentId"] = json!(id);
        line["isSidechain"] = json!(true);
        write(
            home.path(),
            Path::new(&format!(
                ".claude/projects/demo/one/subagents/agent-{id}.jsonl"
            )),
            line.to_string().as_bytes(),
        );
        let mut result = json!({"type":"user","sessionId":"one","timestamp":"2026-01-02T00:00:04Z",
            "uuid":id,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":PRIVATE_TEXT}]},
            "toolUseResult":{"agentId":id,"agentType":"Explore"}});
        if index == 2 {
            let request = json!({"type":"assistant","sessionId":"one","timestamp":"2026-01-02T00:00:01Z",
                "uuid":"launch","message":{"role":"assistant","content":[{"type":"tool_use","name":"Agent","id":id,
                    "input":{"subagent_type":"general-purpose","prompt":PRIVATE_TEXT}}]}});
            writeln!(results, "{request}").unwrap();
            result["toolUseResult"] = json!({"resumedAgentId":id});
        }
        writeln!(results, "{result}").unwrap();
    }
    let parent = write(home.path(), Path::new(PATH), results.as_bytes());
    let by_kind = || json(report(home.path()).args(["--all", "--by", "subagent"]));
    let result = by_kind();
    assert_eq!(result, by_kind());
    assert_eq!(result["rows"][0]["name"], "Explore", "{result}");
    assert_eq!(result["rows"][0]["usage"]["sessions"], 2);
    assert_eq!(result["rows"][1]["name"], "general-purpose");
    fs::remove_file(parent).unwrap();
    assert_eq!(by_kind()["rows"][0]["name"], "unnamed");
}

#[test]
fn codex_uses_the_role_or_its_older_name_from_the_thread() {
    let home = tempdir().unwrap();
    let id = "01234567-89ab-4def-a012-3456789abcde";
    for field in ["agent_role", "agent_type"] {
        let at = "2026-01-02T12:00:00Z";
        let meta = json!({"type":"session_meta","timestamp":at,"payload":{"id":id,
            "source":{"subagent":{}},"parent_thread_id":"main","cwd":"/work/demo",(field):"explorer"}});
        let call = json!({"type":"token_usage_record","timestamp":at,"payload":{"thread_id":id,
            "response_id":"response_demo","model":"gpt-5.6-terra","usage":{"input_tokens":100,"cached_input_tokens":0,
                "output_tokens":20,"reasoning_output_tokens":5,"total_tokens":120}}});
        let path = format!(".codex/sessions/2026/01/02/rollout-2026-01-02T12-00-00-{id}.jsonl");
        write(
            home.path(),
            Path::new(&path),
            format!("{meta}\n{call}\n").as_bytes(),
        );
        let output = json(report(home.path()).args(["--all", "--by", "subagent"]));
        assert_eq!(output["rows"][0]["name"], "explorer", "{output}");
    }
}

#[test]
fn days_follow_both_clock_changes_and_the_flag_overrides_the_environment() {
    let home = tempdir().unwrap();
    for (day, times) in [
        (
            "2026-03-08",
            [
                "2026-03-08T07:59:59Z",
                "2026-03-08T08:00:00Z",
                "2026-03-09T06:59:59Z",
                "2026-03-09T07:00:00Z",
            ],
        ),
        (
            "2026-11-01",
            [
                "2026-11-01T06:59:59Z",
                "2026-11-01T07:00:00Z",
                "2026-11-02T07:59:59Z",
                "2026-11-02T08:00:00Z",
            ],
        ),
    ] {
        let lines: String = times
            .iter()
            .map(|t| reply(t, t, "claude-opus-5-5"))
            .collect();
        write(home.path(), Path::new(PATH), lines.as_bytes());
        let range = ["--since", day, "--until", day];
        let by_flag = json(
            report(home.path())
                .args(range)
                .args(["--time-zone", "America/Los_Angeles"]),
        );
        let by_env = json(
            report(home.path())
                .args(range)
                .env("TZ", "America/Los_Angeles"),
        );
        assert_eq!(by_env, by_flag);
        assert_eq!(by_flag["total"]["calls"], 2);
        assert_eq!(by_flag["rows"][0]["name"], day);
    }
}

#[test]
fn a_full_scan_leaves_unrelated_files_in_the_report_directory_alone() {
    let home = tempdir().unwrap();
    let folder = home.path().join(".local/state/scry/report");
    fs::create_dir_all(&folder).unwrap();
    let note = folder.join("notes.new");
    let interrupted = folder.join(format!("{}.new", "a".repeat(64)));
    fs::write(&note, "unrelated").unwrap();
    fs::write(&interrupted, "partial").unwrap();
    json(report(home.path()).arg("--all"));
    assert_eq!(fs::read_to_string(note).unwrap(), "unrelated");
    assert!(!interrupted.exists());
}

#[test]
fn deleting_or_expiring_a_session_removes_its_lists_and_prevents_reimport() {
    use scry_pipeline::{DeletedSession, DeletedSessions, DeletionCause};
    use scry_schema::{HarnessKind, Owner, SessionId};
    for cause in [DeletionCause::Asked, DeletionCause::Expired] {
        let home = tempdir().unwrap();
        let state = home.path().join(".local/state/scry");
        let lists = state.join("report");
        let line = reply("one", "2026-03-01T09:00:00Z", "claude-opus-5-5");
        write(home.path(), Path::new(PATH), line.as_bytes());
        let all = || json(report(home.path()).arg("--all"));
        assert_eq!(all()["total"]["calls"], 1);
        let list = DeletedSessions::load(state.join("deleted-sessions.jsonl")).unwrap();
        let session_id = SessionId::derive(
            Owner::Harness(&HarnessKind::ClaudeCode),
            &[&"one".parse().unwrap()],
        );
        list.add(DeletedSession {
            session_id,
            harness: HarnessKind::ClaudeCode,
            cause,
            deleted_at: chrono::DateTime::UNIX_EPOCH,
            keeps_usage: cause == DeletionCause::Expired,
        })
        .unwrap();
        assert_eq!(fs::read_dir(&lists).unwrap().count(), 0);
        assert_eq!(all()["total"]["calls"], 0);
        assert_eq!(fs::read_dir(&lists).unwrap().count(), 0);
        list.take_back(session_id, chrono::DateTime::UNIX_EPOCH)
            .unwrap();
        assert_eq!(all()["total"]["calls"], 1);
    }
}

#[test]
fn stored_lists_survive_changes_damage_and_concurrent_reports() {
    let home = tempdir().unwrap();
    let home = home.path();
    let file = write(
        home,
        Path::new(PATH),
        reply("a", "2026-01-02T00:00:00Z", "claude-opus-5-5").as_bytes(),
    );
    let all = || json(report(home).arg("--all"));
    let first = all();
    assert_eq!(first, all());
    assert_eq!(first["total"]["calls"], 1);
    let folder = home.join(".local/state/scry/report");
    let cache = fs::read_dir(&folder)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        fs::metadata(&folder).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&cache).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let saved = fs::read(&cache).unwrap();
    assert!(!String::from_utf8_lossy(&saved).contains(PRIVATE_TEXT));
    assert_eq!(
        serde_json::from_slice::<Value>(&saved[32..]).unwrap()["version"],
        4
    );
    fs::write(&cache, &saved[..saved.len() - 1]).unwrap();
    assert_eq!(first, all());
    assert_eq!(fs::read(&cache).unwrap(), saved);
    let mut future: Value = serde_json::from_slice(&saved[32..]).unwrap();
    future["evidence"]["lines"] = json!({});
    for version in [3, 999] {
        future["version"] = json!(version);
        let body = serde_json::to_vec(&future).unwrap();
        let mut bytes = Sha256::digest(&body).to_vec();
        bytes.extend(body);
        fs::write(&cache, bytes).unwrap();
        assert_eq!(first, all());
        assert_eq!(fs::read(&cache).unwrap(), saved);
    }
    fs::write(&cache, b"damaged").unwrap();
    assert_eq!(first, all());
    let second = reply("b", "2026-01-03T00:00:00Z", "claude-haiku-5-5");
    fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(second.as_bytes())
        .unwrap();
    let grown = all();
    assert_eq!(grown["total"]["calls"], 2);
    let replacement = write(home, Path::new("replacement"), second.as_bytes());
    fs::rename(replacement, &file).unwrap();
    let replaced = all();
    assert_ne!(first, replaced);
    assert_eq!(replaced["total"]["calls"], 1);
    let compressed = file.with_extension("jsonl.zst");
    fs::write(&compressed, zstd::encode_all(second.as_bytes(), 1).unwrap()).unwrap();
    fs::remove_file(&file).unwrap();
    let other = report(home)
        .args(["--all", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    assert_eq!(replaced, all());
    let output = other.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        replaced
    );
    fs::remove_file(compressed).unwrap();
    assert_eq!(all()["total"]["calls"], 0);
    assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
}

#[test]
fn skipped_records_use_the_same_reasons_and_newest_first_order_as_uncounted() {
    let home = tempdir().unwrap();
    let mut lines = "broken\n".to_owned();
    for day in [1, 2] {
        let mut row: Value = serde_json::from_str(&reply(
            "a",
            &format!("2026-03-0{day}T12:00:00Z"),
            "claude-opus-5-5",
        ))
        .unwrap();
        row["message"]["usage"]["input_tokens"] = json!(10_000_000_000_u64);
        writeln!(lines, "{row}").unwrap();
    }
    let path = write(home.path(), Path::new(PATH), lines.as_bytes());
    let list = stdout(report(home.path()).arg("--uncounted"));
    assert_eq!(list, stdout(report(home.path()).arg("--uncounted")));
    let path = path.display();
    assert_eq!(
        list,
        format!(
            "{path}:3: token counts its model can't have\n{path}:2: token counts its model can't have\n{path}:1: damaged\n"
        )
    );
}

#[test]
fn a_skipped_line_without_a_time_is_listed_at_the_time_of_the_line_before_it() {
    let home = tempdir().unwrap();
    let huge = "x".repeat(8 * 1024 * 1024 + 1);
    let [older, newer] =
        [("older", "1", "broken"), ("newer", "2", &huge)].map(|(file, day, bad)| {
            let time = format!("2026-03-0{day}T12:00:00Z");
            let lines = format!("{bad}\n{}{bad}\n", reply(file, &time, "claude-opus-5-5"));
            let file = format!(".claude/projects/demo/{file}.jsonl");
            write(home.path(), Path::new(&file), lines.as_bytes())
        });
    let (older, newer) = (older.display(), newer.display());
    let expected = format!(
        "{newer}:3: too large to read\n{older}:3: damaged\n{newer}:1: too large to read\n{older}:1: damaged\n"
    );
    for _ in 0..2 {
        assert_eq!(stdout(report(home.path()).arg("--uncounted")), expected);
    }
}

/// A session whose program starts at 18:00 on 1 January and gets its first reply at 00:10 the next
/// day. At 20:00 its running total holds 1,005 tokens that no reply lists.
fn unlisted(home: &Path) -> PathBuf {
    let total = |input: u32| {
        json!({"type":"cost-state","sessionId":"one","startTime":1_767_290_400_000_u64,
            "modelUsage":{"claude-opus-5-5":{"inputTokens":input,"outputTokens":100}}})
    };
    let first = reply("a", "2026-01-02T00:10:00Z", "claude-opus-5-5");
    let later = json!({"type":"system","sessionId":"one","timestamp":"2026-01-02T20:00:00Z"});
    let lines = format!("{first}{}\n{later}\n{}\n", total(1000), total(2005));
    write(home, Path::new(PATH), lines.as_bytes())
}

#[test]
fn usage_with_no_known_day_is_in_the_total_and_in_no_day() {
    let home = tempdir().unwrap();
    unlisted(home.path());
    for (zone, replied, risen) in [
        ("UTC", "2026-01-02", None),
        ("Asia/Kathmandu", "2026-01-02", Some("2026-01-03")),
        ("Etc/GMT+8", "2026-01-01", Some("2026-01-02")),
    ] {
        let run = |args: &[&str]| json(report(home.path()).env("TZ", zone).args(args));
        let all = run(&["--all"]);
        assert_eq!(all["rows"].as_array().unwrap().len(), 1, "{zone}");
        let (day, undated, total) = (&all["rows"][0], &all["undated"], &all["total"]);
        assert_eq!(day["name"], replied);
        assert_eq!(all["first_day"], replied);
        // A running total is no request, so its rise adds tokens and cost but no call.
        assert_eq!(
            (&total["tokens"], &total["calls"]),
            (&json!(2105), &json!(1))
        );
        let by_session = run(&["--all", "--by", "session"]);
        assert_eq!(by_session["rows"][0]["started"], replied);
        assert_eq!(by_session["rows"][0]["usage"], *total);
        assert!(by_session.get("undated").is_none());
        let Some(risen) = risen else {
            assert_eq!(day["usage"], *total);
            assert!(all.get("undated").is_none());
            continue;
        };
        assert_eq!(day["usage"]["tokens"], 1100);
        assert_eq!(
            (&undated["tokens"], &undated["calls"]),
            (&json!(1005), &json!(0))
        );
        assert_eq!(undated["sessions"], 0);
        assert_eq!(exact(&day["usage"]) + exact(undated), exact(total));
        // A period that holds only the second reading counts the rise, as the server does.
        let last = run(&["--since", risen]);
        assert_eq!(last["rows"], json!([]));
        assert_eq!(last["undated"]["tokens"], 1005);
        assert_eq!(last["total"], last["undated"]);
        assert!(run(&["--until", replied]).get("undated").is_none());
        let text = stdout(report(home.path()).env("TZ", zone).arg("--all"));
        assert!(text.contains("\nUndated           0      0   1,005  <$0.01\nTotal "));
        assert!(text.contains("The total includes usage with no known date."));
    }
}

#[test]
fn a_report_of_only_usage_with_no_known_day_has_no_first_day() {
    let home = tempdir().unwrap();
    let file = unlisted(home.path());
    // Without its reply, all the session shows is that its running total rose from zero.
    let text = fs::read_to_string(&file).unwrap();
    let prompt = json!({"type":"user","sessionId":"one","timestamp":"2026-01-02T00:10:00Z"});
    let rest = text.split_once('\n').unwrap().1;
    fs::write(&file, format!("{prompt}\n{rest}")).unwrap();
    let all = json(report(home.path()).env("TZ", "Asia/Kathmandu").arg("--all"));
    assert_eq!(
        (&all["rows"], &all["first_day"]),
        (&json!([]), &Value::Null)
    );
    assert_eq!(all["undated"]["tokens"], 2105);
    assert_eq!(all["undated"], all["total"]);
}

#[test]
fn an_unreadable_deletion_list_stops_the_report_before_it_creates_its_folder() {
    let home = tempdir().unwrap();
    let list = Path::new(".local/state/scry/deleted-sessions.jsonl");
    write(home.path(), list, b"damaged\n{}\n");
    let output = report(home.path()).arg("--all").output().unwrap();
    assert!(!output.status.success() && output.stdout.is_empty());
    assert!(!home.path().join(".local/state/scry/report").exists());
}

#[test]
fn narrow_and_wide_tables_disclose_gaps_without_conversation_text() {
    let home = tempdir().unwrap();
    let home = home.path();
    let snapshot = |case: &str| {
        for width in [60, 80, 120] {
            let text = stdout(
                report(home)
                    .env("COLUMNS", width.to_string())
                    .args(["--all", "--by", "session"]),
            );
            assert!(
                text.lines().all(|line| line.chars().count() <= width),
                "{text}"
            );
            assert!(!text.contains(PRIVATE_TEXT));
            insta::assert_snapshot!(format!("{case}_{width}"), text);
        }
    };
    snapshot("empty");
    let file = write(
        home,
        Path::new(PATH),
        reply("a", "2026-01-02T00:00:00Z", "claude-opus-5-5").as_bytes(),
    );
    snapshot("one_agent");
    let unknown = reply("b", "2026-01-03T00:00:00Z", "model-with-no-price");
    fs::write(file, format!("{unknown}broken\n")).unwrap();
    let outside = write(home, Path::new("outside"), PRIVATE_TEXT.as_bytes());
    symlink(outside, home.join(".claude/projects/demo/link.jsonl")).unwrap();
    invent(
        home,
        Harness::ClaudeCode,
        &History::invent(
            Harness::ClaudeCode,
            &[Trouble::InteractiveForkWithoutRequester],
            0,
        ),
    );
    snapshot("incomplete");
    let list = stdout(report(home).arg("--uncounted"));
    assert!(list.contains("link.jsonl") && list.contains("sample.jsonl:2"));
    assert!(!list.contains(PRIVATE_TEXT));
    let excluded = report(home)
        .args(["--exclude", "claude-code", "--all", "--json"])
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&excluded.stderr).contains(".claude"));
    assert_eq!(
        serde_json::from_slice::<Value>(&excluded.stdout).unwrap()["total"]["calls"],
        0
    );
}

#[test]
fn private_labels_are_neither_printed_nor_saved() {
    let home = tempdir().unwrap();
    let token = format!("{}{}{}", "gh", "p_", "TN2fXqnmZkBRsV69y0H51oC8AzuQ3lJg4tED");
    let long = "z".repeat(10_000);
    for unsafe_name in [
        &token,
        &long,
        PRIVATE_TEXT,
        "hidden\u{1b}[2J",
        "right\u{202e}left",
    ] {
        let mut line: Value =
            serde_json::from_str(&reply("a", "2026-03-01T09:00:00Z", unsafe_name)).unwrap();
        line["cwd"] = json!(format!("/work/{unsafe_name}"));
        write(home.path(), Path::new(PATH), line.to_string().as_bytes());
        let output = json(report(home.path()).args(["--all", "--by", "project"]));
        assert_eq!(output["rows"][0]["name"], "unknown");
        assert_eq!(output["unpriced"]["unknown"], 1100);
        assert!(!output.to_string().contains(unsafe_name));
        for entry in fs::read_dir(home.path().join(".local/state/scry/report")).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains(unsafe_name));
        }
    }
}

#[test]
fn oversized_lines_and_unsafe_model_names_never_enter_the_cache() {
    let home = tempdir().unwrap();
    let home = home.path();
    let mut lines = "x".repeat(8 * 1024 * 1024 + 1);
    lines.push('\n');
    lines.push_str(&reply("a", "2026-01-02T00:00:00Z", PRIVATE_TEXT));
    write(home, Path::new(PATH), lines.as_bytes());
    let output = json(report(home).args(["--all", "--by", "model"]));
    assert_eq!(output["skipped_records"], 1);
    assert_eq!(output["rows"][0]["name"], "unknown");
    assert_eq!(output["unpriced"]["unknown"], 1100);
    assert!(!output.to_string().contains(PRIVATE_TEXT));
    for entry in fs::read_dir(home.join(".local/state/scry/report")).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains(PRIVATE_TEXT));
    }
}

#[test]
fn an_antigravity_step_with_no_working_folder_is_an_unknown_project() {
    let home = tempdir().unwrap();
    let step = json!({
        "type": "PLANNER_RESPONSE", "created_at": "2026-01-02T00:00:00Z",
        "step_index": 3, "model": "gemini-2.5-pro", "input_tokens": 200,
        "cache_read_tokens": 80, "output_tokens": 20, "message": PRIVATE_TEXT
    });
    write(
        home.path(),
        Path::new(".gemini/antigravity/brain/one/.system_generated/logs/transcript_full.jsonl"),
        step.to_string().as_bytes(),
    );
    let project = json(report(home.path()).args(["--all", "--by", "project"]));
    assert_eq!(project["rows"][0]["name"], "unknown");
    assert_eq!(project["total"]["tokens"], 300);
    assert!(!project.to_string().contains(PRIVATE_TEXT));
    let agent = json(report(home.path()).args(["--all", "--by", "agent"]));
    assert_eq!(agent["rows"][0]["name"], "antigravity");
    assert_eq!(agent["total"], project["total"]);
}

#[test]
fn missing_counts_and_errors_are_distinct_from_a_zero_bill() {
    let home = tempdir().unwrap();
    write(home.path(), Path::new(".grok/sessions/demo/one/updates.jsonl"),
        br#"{"timestamp":1780800000,"params":{"sessionId":"one","update":{"sessionUpdate":"agent_message_chunk"}}}
"#);
    let output = report(home.path())
        .args(["--by", "agent"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("Grok Build") && text.contains("no token counts"),
        "{text}"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("--exclude grok-build"));
    for invalid in [
        &["--since", "2026-02-01", "--until", "2026-01-01"][..],
        &["--time-zone", "../etc/passwd"],
        &["week", "--all"],
        &["--exclude", "missing"],
    ] {
        let output = report(home.path()).args(invalid).output().unwrap();
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{invalid:?}"
        );
    }
}
