//! A deterministic generator of synthetic Codex records, in 0.169.0's shapes and labelled with
//! the tested version.
//!
//! For tests and the install rehearsal's stand-in `codex`: rollouts, live and archived, the
//! OTLP spans and log events Codex exports, and `PostModelRequest` hook payloads.
//!
//! Its calls come from `tests/fixtures/join-check/`, a scripted Codex 0.165.0 run captured to pair each span with its call: three threads, five turns and fifteen calls. The
//! capture's ids were replaced and its times moved to 2000; its token counts and order are kept,
//! so the codex normalizers test the join on records in the formats they read. A fourth rollout
//! holds one line of each other record type the real shape check knows, and a compaction between
//! two calls with spans, one of which writes to the cache. A fifth thread has no rollout, and only
//! its OTel prompts, one logged and one redacted.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;
use std::ops::AddAssign;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use scry_schema::{NativeId, SpanId, TraceId};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::capture::TESTED_VERSION;

const ROLLOUT_ROWS: &str = include_str!("../tests/fixtures/join-check/rollout.jsonl");
pub(crate) const HOOK_ROWS: &str = include_str!("../tests/fixtures/join-check/hooks.jsonl");
pub(crate) const SPAN_ROWS: &str = include_str!("../tests/fixtures/join-check/spans.jsonl");

const MODEL: &str = "gpt-test";
const CWD: &str = "/work/fixture";

/// The token counts of one call, as Codex's own `TokenUsage` counts them.
///
/// Input counts the cached tokens and output the reasoning ones, unlike scry's exclusive token
/// buckets. The fields are named as the join check names them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct TokenUsage {
    /// Input tokens, cached ones included.
    pub input: u64,
    /// Input tokens read from the cache.
    pub cached_input: u64,
    /// Input tokens written to the cache.
    pub cache_write: u64,
    /// Output tokens, reasoning included.
    pub output: u64,
    /// Reasoning output tokens.
    pub reasoning: u64,
}

impl TokenUsage {
    /// The counts as Codex's `TokenUsage` writes them.
    fn to_json(self) -> Value {
        json!({
            "input_tokens": self.input,
            "cached_input_tokens": self.cached_input,
            "cache_write_input_tokens": self.cache_write,
            "output_tokens": self.output,
            "reasoning_output_tokens": self.reasoning,
            "total_tokens": self.input + self.output,
        })
    }
}

impl AddAssign for TokenUsage {
    fn add_assign(&mut self, other: Self) {
        self.input += other.input;
        self.cached_input += other.cached_input;
        self.cache_write += other.cache_write;
        self.output += other.output;
        self.reasoning += other.reasoning;
    }
}

/// One model call, written as a rollout `token_usage_record`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Call {
    /// The call's `response_id`.
    pub response_id: NativeId,
    /// Its thread.
    pub thread_id: NativeId,
    /// Its turn.
    pub turn_id: NativeId,
    /// When its record was written.
    #[serde(deserialize_with = "join_time")]
    pub time: DateTime<Utc>,
    /// Its tokens.
    #[serde(flatten)]
    pub usage: TokenUsage,
}

/// A `PostModelRequest` hook row of the join check.
#[derive(Deserialize)]
pub(crate) struct HookRow {
    pub(crate) thread_id: String,
    pub(crate) turn_id: String,
    #[serde(flatten)]
    pub(crate) usage: TokenUsage,
}

/// A usage span row of the join check; a warm-up has no turn, no tokens and no call.
#[derive(Deserialize)]
pub(crate) struct SpanRow {
    pub(crate) thread_id: String,
    pub(crate) turn_id: Option<String>,
    pub(crate) warmup: bool,
    #[serde(deserialize_with = "join_time")]
    pub(crate) time: DateTime<Utc>,
    #[serde(flatten)]
    pub(crate) usage: Option<TokenUsage>,
    /// The `response_id` of the call the join check found the span's try made.
    pub(crate) truth: Option<NativeId>,
}

impl From<&Call> for SpanRow {
    /// The usage span row of the try that made `call`.
    fn from(call: &Call) -> Self {
        Self {
            thread_id: call.thread_id.to_string(),
            turn_id: Some(call.turn_id.to_string()),
            warmup: false,
            time: call.time,
            usage: Some(call.usage),
            truth: Some(call.response_id.clone()),
        }
    }
}

/// The join check's times, `2000-01-01 00:00:02.239477` in UTC.
fn join_time<'de, D: Deserializer<'de>>(deserializer: D) -> Result<DateTime<Utc>, D::Error> {
    let text = String::deserialize(deserializer)?;
    NaiveDateTime::parse_from_str(&text, "%Y-%m-%d %H:%M:%S%.f")
        .map(|time| time.and_utc())
        .map_err(serde::de::Error::custom)
}

pub(crate) fn rows<T: for<'de> Deserialize<'de>>(text: &str) -> Vec<T> {
    text.lines()
        .map(|line| serde_json::from_str(line).expect("a join check row"))
        .collect()
}

/// How one thread ran: which front end, and where its rollout sits.
pub(crate) struct Thread {
    pub(crate) id: &'static str,
    originator: &'static str,
    /// The `session_meta.source` Codex writes for the front end.
    source: &'static str,
    service_name: &'static str,
    pub(crate) service_tier: Option<&'static str>,
    is_archived: bool,
}

/// The join check's threads: two from an app-server, one from `codex exec`, which is archived.
pub(crate) const THREADS: [Thread; 3] = [
    Thread {
        id: "thread-1",
        originator: "T3 Code",
        source: "vscode",
        service_name: "codex-app-server",
        service_tier: Some("priority"),
        is_archived: false,
    },
    Thread {
        id: "thread-2",
        originator: "T3 Code",
        source: "vscode",
        service_name: "codex-app-server",
        service_tier: None,
        is_archived: false,
    },
    Thread {
        id: "thread-3",
        originator: "codex_exec",
        source: "exec",
        service_name: "codex_exec",
        service_tier: None,
        is_archived: true,
    },
];

/// The thread of the rollout that covers the other record types, from the TUI.
const OTHER_THREAD: Thread = Thread {
    id: "thread-4",
    originator: "codex-tui",
    source: "cli",
    service_name: "codex_cli_rs",
    service_tier: None,
    is_archived: false,
};

/// A thread Codex wrote no rollout for, whose prompts only OTel holds.
const OTEL_ONLY_THREAD: Thread = Thread {
    id: "thread-5",
    originator: "T3 Code",
    source: "vscode",
    service_name: "codex-app-server",
    service_tier: None,
    is_archived: false,
};

/// The thread `id` names, of the join check's, the other rollout's or the OTel-only one.
fn thread(id: &str) -> &'static Thread {
    THREADS
        .iter()
        .chain([&OTHER_THREAD, &OTEL_ONLY_THREAD])
        .find(|thread| thread.id == id)
        .expect("a fixture thread")
}

/// The instant `offset_ms` after the fixture's epoch, 2000-01-01T00:00:00Z.
fn fixture_time(offset_ms: i64) -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + TimeDelta::days(10_957) + TimeDelta::milliseconds(offset_ms)
}

/// The other rollout's three calls: one that writes to the cache, a compaction, whose input is
/// the tokens before it, and the first call after it.
pub(crate) fn other_calls() -> [Call; 3] {
    let id = |text: &str| text.parse::<NativeId>().expect("a valid id");
    let call = |response_id: &str, offset_ms, input, cached_input, cache_write, output| Call {
        response_id: id(response_id),
        thread_id: id(OTHER_THREAD.id),
        turn_id: id("turn-4-1"),
        time: fixture_time(offset_ms),
        usage: TokenUsage {
            input,
            cached_input,
            cache_write,
            output,
            reasoning: 0,
        },
    };
    [
        call("resp-4-before", 103_500, 20_000, 12_000, 3_000, 70),
        call("resp-4-compact", 104_000, 30_000, 28_000, 0, 900),
        call("resp-4-after", 104_500, 3_400, 0, 0, 40),
    ]
}

/// Every record the generator writes, for one `CODEX_HOME`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fixture {
    /// The Codex home folder: hooks name their rollouts under it, and `write_rollouts` writes
    /// them there.
    pub home: PathBuf,
    /// Each rollout's text, by its path under the home folder.
    pub rollouts: BTreeMap<PathBuf, String>,
    /// The OTLP/JSON traces request Codex exports, one resource per thread.
    pub traces: Value,
    /// Each usage span's call, by the span's trace and span ids: the join check's own labels,
    /// and the other rollout's calls.
    pub usage_span_calls: BTreeMap<(TraceId, SpanId), NativeId>,
    /// The OTLP/JSON logs request: each call's `codex.sse_event` `response.completed`, the
    /// warm-ups', the first call's `codex.tool_result`, and the OTel-only thread's
    /// `codex.user_prompt`s.
    pub logs: Value,
    /// The `PostModelRequest` hook payloads, in the order Codex sends them.
    pub hooks: Box<[String]>,
    /// The join check's calls, in file order: the `token_usage_record`s of its three threads,
    /// without the other rollout's.
    pub calls: Box<[Call]>,
}

impl Fixture {
    /// The records of a Codex whose home folder is `home`.
    pub fn new(home: PathBuf) -> Self {
        let calls: Vec<Call> = rows(ROLLOUT_ROWS);
        // The account's input tokens up to each call, across threads: its rate limits climb
        // with them.
        let mut by_time: Vec<&Call> = calls.iter().collect();
        by_time.sort_by_key(|call| call.time);
        let account_inputs: BTreeMap<&NativeId, u64> = by_time
            .iter()
            .scan(0, |total, call| {
                *total += call.usage.input;
                Some((&call.response_id, *total))
            })
            .collect();
        let account_input = calls.iter().map(|call| call.usage.input).sum();
        let rollouts = THREADS
            .iter()
            .map(|thread| {
                let calls: Vec<&Call> = calls
                    .iter()
                    .filter(|call| call.thread_id.as_str() == thread.id)
                    .collect();
                (
                    rollout_path(thread.id, thread.is_archived),
                    rollout(thread, &calls, &account_inputs),
                )
            })
            .chain([(
                rollout_path(OTHER_THREAD.id, false),
                other_rollout(account_input),
            )])
            .collect();
        let Traces {
            request: traces,
            usage_span_calls,
        } = traces();
        Self {
            rollouts,
            traces,
            usage_span_calls,
            logs: logs(&calls.iter().chain(&other_calls()).collect::<Vec<_>>()),
            hooks: hooks(&home),
            calls: calls.into(),
            home,
        }
    }

    /// Writes every rollout under the home folder, creating its folders.
    ///
    /// # Errors
    ///
    /// When a folder or file can't be written.
    pub fn write_rollouts(&self) -> io::Result<()> {
        for (path, text) in &self.rollouts {
            let path = self.home.join(path);
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder)?;
            }
            std::fs::write(path, text)?;
        }
        Ok(())
    }
}

/// A thread's rollout under the home folder: in a day folder, or archived.
fn rollout_path(thread: &str, is_archived: bool) -> PathBuf {
    let name = format!("rollout-2000-01-01T00-00-00-{thread}.jsonl");
    if is_archived {
        Path::new("archived_sessions").join(name)
    } else {
        Path::new("sessions/2000/01/01").join(name)
    }
}

/// One rollout line before the rollout numbers it.
struct Line {
    time: DateTime<Utc>,
    kind: &'static str,
    payload: Value,
}

fn line(time: DateTime<Utc>, kind: &'static str, payload: Value) -> Line {
    Line {
        time,
        kind,
        payload,
    }
}

fn event(time: DateTime<Utc>, payload: Value) -> Line {
    line(time, "event_msg", payload)
}

/// A rollout's text: each line numbered from 0 in file order, as a paginated thread's are, with
/// its keys in the order Codex writes them.
fn rollout_text(lines: &[Line]) -> String {
    let mut text = String::new();
    for (
        ordinal,
        Line {
            time,
            kind,
            payload,
        },
    ) in lines.iter().enumerate()
    {
        let timestamp = time.format("%Y-%m-%dT%H:%M:%S%.3fZ");
        writeln!(
            text,
            r#"{{"timestamp":"{timestamp}","ordinal":{ordinal},"type":"{kind}","payload":{payload}}}"#
        )
        .expect("writing to a String can't fail");
    }
    text
}

fn session_meta(time: DateTime<Utc>, thread: &str, originator: &str, source: &str) -> Line {
    line(
        time,
        "session_meta",
        json!({
            "id": thread,
            "session_id": thread,
            "timestamp": time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            "cwd": CWD,
            "originator": originator,
            "cli_version": TESTED_VERSION,
            "source": source,
            "model_provider": "openai",
            "base_instructions": {"text": "You are a synthetic agent."},
            "history_mode": "paginated",
        }),
    )
}

fn turn_start(time: DateTime<Utc>, turn: &str) -> [Line; 3] {
    [
        event(
            time,
            json!({"type": "task_started", "turn_id": turn, "root_turn_id": turn,
                    "started_at": time.timestamp(), "model_context_window": 272_000,
                    "collaboration_mode_kind": "default"}),
        ),
        line(
            time,
            "turn_context",
            json!({"turn_id": turn, "root_turn_id": turn, "cwd": CWD, "model": MODEL,
                    "approval_policy": "never", "sandbox_policy": {"type": "read-only"},
                    "effort": "low", "summary": "auto"}),
        ),
        line(
            time,
            "response_item",
            json!({"type": "message", "role": "user", "id": format!("msg_user_{turn}"),
                    "content": [{"type": "input_text", "text": "Run two commands, then answer."}]}),
        ),
    ]
}

/// A thread's first turn's start, with the context Codex writes before its prompt
/// (core/src/session/mod.rs `build_initial_context`): its instructions in the developer role,
/// then AGENTS.md and the environment as user-role fragments.
fn first_turn_start(time: DateTime<Utc>, turn: &str) -> [Line; 6] {
    let [started, context, prompt] = turn_start(time, turn);
    [
        started,
        context,
        line(
            time,
            "response_item",
            json!({"type": "message", "role": "developer", "id": "msg_4_permissions",
                "content": [{"type": "input_text", "text": "<permissions instructions>\nApprovals are never requested.\n</permissions instructions>"}]}),
        ),
        line(
            time,
            "response_item",
            json!({"type": "message", "role": "user", "id": "msg_4_agents_md",
                "content": [{"type": "input_text", "text": format!("# AGENTS.md instructions for {CWD}\n\n<INSTRUCTIONS>\nKeep changes small.\n</INSTRUCTIONS>")}]}),
        ),
        line(
            time,
            "response_item",
            json!({"type": "message", "role": "user", "id": "msg_4_environment",
                "content": [{"type": "input_text", "text": format!("<environment_context>\n  <cwd>{CWD}</cwd>\n  <shell>bash</shell>\n</environment_context>")}]}),
        ),
        prompt,
    ]
}

/// The account's input tokens that fill one percent of its primary rate-limit window.
const TOKENS_PER_PERCENT: u64 = 10_000;

/// A turn's and a thread's tokens up to and including one call.
#[derive(Clone, Copy)]
struct Totals {
    turn: TokenUsage,
    thread: TokenUsage,
}

/// `call`'s `token_usage_record` and the `token_count` that follows it, whose rate limits count
/// `account_input`, the account's input tokens so far.
fn usage_lines(call: &Call, totals: Totals, account_input: u64) -> [Line; 2] {
    let (time, usage) = (call.time, call.usage);
    let (thread, turn, response) = (
        call.thread_id.as_str(),
        call.turn_id.as_str(),
        call.response_id.as_str(),
    );
    let Totals {
        turn: turn_total,
        thread: thread_total,
    } = totals;
    // Codex writes the percent as a float.
    let used_percent = f64::from(
        u32::try_from(account_input / TOKENS_PER_PERCENT).expect("fixture percents are small"),
    );
    [
        line(
            time,
            "token_usage_record",
            json!({"thread_id": thread, "turn_id": turn, "session_id": thread, "root_turn_id": turn,
                    "response_id": response, "usage": usage.to_json(),
                    "turn_token_usage": turn_total.to_json(), "thread_token_usage": thread_total.to_json()}),
        ),
        event(
            time,
            json!({"type": "token_count",
                    "info": {"total_token_usage": thread_total.to_json(), "last_token_usage": usage.to_json(),
                             "model_context_window": 272_000},
                    "rate_limits": {"limit_id": "codex", "limit_name": null,
                                    "primary": {"used_percent": used_percent, "window_minutes": 300, "resets_at": 946_702_800},
                                    "secondary": null,
                                    "credits": {"has_credits": false, "unlimited": false, "balance": null},
                                    "individual_limit": null, "plan_type": "plus",
                                    "rate_limit_reached_type": null, "spend_control_reached": null}}),
        ),
    ]
}

/// One join check thread's rollout: each turn runs two code-mode cells (`exec`), each running one
/// command, then answers. `account_inputs` holds the account's input tokens up to each call, by its
/// `response_id`.
fn rollout(thread: &Thread, calls: &[&Call], account_inputs: &BTreeMap<&NativeId, u64>) -> String {
    let first = calls.first().expect("every thread has calls").time;
    let mut lines = vec![session_meta(
        first - TimeDelta::seconds(2),
        thread.id,
        thread.originator,
        thread.source,
    )];
    let mut settings = json!({"model": MODEL, "model_provider_id": "openai", "approval_policy": "never",
                              "approvals_reviewer": "user", "cwd": CWD});
    if let Some(tier) = thread.service_tier {
        settings["service_tier"] = tier.into();
    }
    lines.push(event(
        first - TimeDelta::seconds(2),
        json!({"type": "thread_settings_applied", "thread_id": thread.id, "thread_settings": settings}),
    ));

    let mut thread_total = TokenUsage::default();
    let turns = calls.chunk_by(|a, b| a.turn_id == b.turn_id);
    let last_turn = turns.clone().count() - 1;
    for (turn_number, turn) in turns.enumerate() {
        let start = turn[0].time - TimeDelta::seconds(1);
        lines.extend(turn_start(start, turn[0].turn_id.as_str()));
        let mut turn_total = TokenUsage::default();
        for (position, call) in turn.iter().enumerate() {
            let is_last = position + 1 == turn.len();
            let call_id = format!("call_{}", call.response_id);
            lines.push(line(
                call.time - TimeDelta::milliseconds(500),
                "response_item",
                json!({"type": "reasoning", "id": format!("rs_{}", call.response_id),
                        "summary": [{"type": "summary_text", "text": "**Planning the step**"}],
                        "content": null, "encrypted_content": "c3ludGhldGlj"}),
            ));
            lines.push(if is_last {
                line(
                    call.time - TimeDelta::milliseconds(100),
                    "response_item",
                    json!({"type": "message", "role": "assistant", "id": format!("msg_{}", call.response_id),
                            "content": [{"type": "output_text", "text": "done"}]}),
                )
            } else {
                line(
                    call.time - TimeDelta::milliseconds(100),
                    "response_item",
                    json!({"type": "custom_tool_call", "id": format!("ctc_{}", call.response_id),
                            "call_id": call_id, "name": "exec", "status": "completed",
                            "input": format!(r#"text((await tools.exec_command({{cmd: "echo {position}"}})).output);"#)}),
                )
            });
            turn_total += call.usage;
            thread_total += call.usage;
            let totals = Totals {
                turn: turn_total,
                thread: thread_total,
            };
            lines.extend(usage_lines(call, totals, account_inputs[&call.response_id]));
            if !is_last {
                // The cell's command completes before the cell returns its output.
                lines.push(event(
                    call.time + TimeDelta::milliseconds(40),
                    json!({"type": "item_completed", "thread_id": thread.id, "turn_id": call.turn_id,
                            "item": {"type": "CommandExecution", "id": format!("exec-{}", call.response_id),
                                     "command": ["/bin/bash", "-lc", format!("echo {position}")],
                                     "status": "completed", "exit_code": 0},
                            "started_at_ms": (call.time - TimeDelta::milliseconds(100)).timestamp_millis(),
                            "completed_at_ms": (call.time + TimeDelta::milliseconds(40)).timestamp_millis()}),
                ));
                lines.push(line(
                    call.time + TimeDelta::milliseconds(50),
                    "response_item",
                    json!({"type": "custom_tool_call_output", "call_id": call_id, "output": format!("{position}\n")}),
                ));
            }
        }
        let end = turn[turn.len() - 1].time + TimeDelta::milliseconds(100);
        let mut complete = json!({"type": "task_complete", "turn_id": turn[0].turn_id, "root_turn_id": turn[0].turn_id,
                                  "started_at": start.timestamp(), "completed_at": end.timestamp(),
                                  "duration_ms": (end - start).num_milliseconds(), "time_to_first_token_ms": 400,
                                  "last_agent_message": "done"});
        // The `codex exec` thread's last turn fails, as a turn the server turned away does.
        if thread.source == "exec" && turn_number == last_turn {
            complete["error"] = json!({"message": "Selected model is at capacity. Please try a different model.",
                                       "codex_error_info": "server_overloaded"});
        }
        lines.push(event(end, complete));
    }
    rollout_text(&lines)
}

/// The rollout of every other record type: a function call, a custom tool call, a message to
/// another agent, a configuration update, a compaction between two calls and an aborted turn.
/// `account_input` is the account's input tokens before it.
fn other_rollout(account_input: u64) -> String {
    let [before, compaction, after] = other_calls();
    let turn = compaction.turn_id.as_str();
    let mut lines = vec![
        session_meta(
            fixture_time(100_000),
            OTHER_THREAD.id,
            OTHER_THREAD.originator,
            OTHER_THREAD.source,
        ),
        line(
            fixture_time(100_000),
            "world_state",
            json!({"full": true, "state": {"model": MODEL}}),
        ),
        line(
            fixture_time(100_000),
            "inter_agent_communication_metadata",
            json!({"trigger_turn": false}),
        ),
    ];
    lines.extend(first_turn_start(fixture_time(101_000), turn));
    lines.extend([
        line(fixture_time(101_000), "response_item", json!({"type": "configuration_update", "reasoning": {"effort": "low"}})),
        line(fixture_time(101_000), "response_item", json!({"type": "additional_tools", "id": "at_4", "role": "developer", "tools": []})),
        // Outside code mode `exec_command` is a function tool (core/src/tools/handlers/shell_spec.rs:
        // 14), so it writes a `function_call` and its output (protocol/src/models.rs:1124-1191),
        // headed as core/src/tools/context.rs:568-591 heads it.
        line(fixture_time(101_500), "response_item", json!({"type": "function_call", "id": "fc_4", "name": "exec_command", "arguments": r#"{"cmd":"ls"}"#, "call_id": "call_4_ls", "status": "completed"})),
        line(fixture_time(101_800), "response_item", json!({"type": "function_call_output", "call_id": "call_4_ls", "output": "Wall time: 0.0100 seconds\nProcess exited with code 0\nOutput:\nREADME.md\n"})),
        line(
            fixture_time(102_000),
            "response_item",
            json!({"type": "custom_tool_call", "id": "ctc_4", "call_id": "call_4_patch", "name": "apply_patch",
                    "status": "completed", "input": "*** Begin Patch\n*** Add File: notes.txt\n+synthetic\n*** End Patch\n"}),
        ),
        line(
            fixture_time(102_500),
            "response_item",
            json!({"type": "custom_tool_call_output", "id": "ctco_4", "call_id": "call_4_patch", "output": "Success."}),
        ),
        line(
            fixture_time(103_000),
            "response_item",
            json!({"type": "agent_message", "id": "am_4", "author": "/root", "recipient": "/root/worker",
                    "content": [{"type": "output_text", "text": "Check the notes."}]}),
        ),
    ]);
    let before_totals = Totals {
        turn: before.usage,
        thread: before.usage,
    };
    let account_input = account_input + before.usage.input;
    lines.extend(usage_lines(&before, before_totals, account_input));
    // Codex's running totals leave compaction calls out; its rate limits don't.
    let compaction_totals = before_totals;
    let account_input = account_input + compaction.usage.input;
    lines.extend(usage_lines(&compaction, compaction_totals, account_input));
    lines.extend([
        line(
            fixture_time(104_000),
            "compacted",
            json!({"message": "A synthetic summary.", "compaction_response_id": compaction.response_id.as_str(),
                    "replacement_history": [], "window_id": "w-2", "previous_window_id": "w-1", "window_number": 2}),
        ),
        // Codex's estimate of the tokens after the compaction: every count 0 but the total.
        event(
            fixture_time(104_000),
            json!({"type": "token_count",
                    "info": {"total_token_usage": compaction_totals.thread.to_json(),
                             "last_token_usage": json!({"input_tokens": 0, "cached_input_tokens": 0,
                                                        "cache_write_input_tokens": 0, "output_tokens": 0,
                                                        "reasoning_output_tokens": 0, "total_tokens": 3_100}),
                             "model_context_window": 272_000},
                    "rate_limits": null}),
        ),
    ]);
    // The first call after the compaction, whose input is the summary and what follows it.
    let mut after_total = before.usage;
    after_total += after.usage;
    lines.push(line(
        after.time - TimeDelta::milliseconds(100),
        "response_item",
        json!({"type": "message", "role": "assistant", "id": "msg_4_after",
                "content": [{"type": "output_text", "text": "Compacted."}]}),
    ));
    lines.extend(usage_lines(
        &after,
        Totals {
            turn: after_total,
            thread: after_total,
        },
        account_input + after.usage.input,
    ));
    lines.extend([
        event(
            fixture_time(105_000),
            json!({"type": "turn_aborted", "turn_id": turn, "root_turn_id": turn, "reason": "interrupted",
                    "started_at": fixture_time(101_000).timestamp(), "completed_at": fixture_time(105_000).timestamp(), "duration_ms": 4000}),
        ),
    ]);
    rollout_text(&lines)
}

/// Each join check hook row as the `PostModelRequest` payload Codex sends.
fn hooks(home: &Path) -> Box<[String]> {
    rows::<HookRow>(HOOK_ROWS)
        .iter()
        .map(|hook| {
            // Codex sends hooks while the rollout is live, before any archive.
            let transcript = home.join(rollout_path(&hook.thread_id, false));
            json!({
                "session_id": hook.thread_id,
                "turn_id": hook.turn_id,
                "cwd": CWD,
                "transcript_path": transcript,
                "model": MODEL,
                "hook_event_name": "PostModelRequest",
                "status": "completed",
                "error": null,
                "token_usage": hook.usage.to_json(),
            })
            .to_string()
        })
        .collect()
}

fn text(key: &str, value: &str) -> Value {
    json!({"key": key, "value": {"stringValue": value}})
}

fn int(key: &str, value: u64) -> Value {
    json!({"key": key, "value": {"intValue": value.to_string()}})
}

fn flag(key: &str, value: bool) -> Value {
    json!({"key": key, "value": {"boolValue": value}})
}

fn nanos(time: DateTime<Utc>) -> String {
    time.timestamp_nanos_opt()
        .expect("fixture times fit in nanoseconds")
        .to_string()
}

/// OTLP/JSON spans of one trace. Each span's id is `span_counter`, advanced by one and
/// scrambled; the counter starts at a per-trace offset, so no two traces share a span id.
struct Trace {
    id: TraceId,
    spans: Vec<Value>,
    span_counter: u64,
}

impl Trace {
    /// Adds one span and returns its id. Ids look random, as an OTel SDK's do, so their order
    /// says nothing about the spans' start times; they hold decimal digits only, so no id reads
    /// as a word to the spell checker.
    fn push_span(
        &mut self,
        name: &str,
        parent: Option<&SpanId>,
        (start, end): (DateTime<Utc>, DateTime<Utc>),
        attributes: &[Value],
    ) -> SpanId {
        self.span_counter += 1;
        let span_id: SpanId = format!("{:016}", scrambled(self.span_counter) % 10_u64.pow(16))
            .parse()
            .expect("16 decimal digits are a valid span id");
        let mut span = json!({
            "traceId": self.id, "spanId": span_id, "name": name, "kind": 1,
            "startTimeUnixNano": nanos(start), "endTimeUnixNano": nanos(end),
            "attributes": attributes, "status": {},
        });
        if let Some(parent) = parent {
            span["parentSpanId"] = parent.as_str().into();
        }
        self.spans.push(span);
        span_id
    }

    /// Adds a sampling try's spans, as Codex exports them around its usage at `row.time`: the
    /// try (`try_run_sampling_request`) with its `codex.sampling` and `receiving_stream` children
    /// and the usage-bearing `handle_responses` below that, or a warm-up under
    /// `startup_prewarm`. Returns the usage span's id, which a warm-up has none of.
    fn push_try(&mut self, row: &SpanRow) -> Option<SpanId> {
        let at = |offset_ms: i64| row.time + TimeDelta::milliseconds(offset_ms);
        if row.warmup {
            let prewarm = self.push_span(
                "startup_prewarm",
                None,
                (at(0), at(400)),
                &[text("thread.id", &row.thread_id)],
            );
            self.push_span(
                "model_client.stream_responses_websocket",
                Some(&prewarm),
                (at(10), at(390)),
                &[flag("websocket.warmup", true)],
            );
            return None;
        }
        let turn = row
            .turn_id
            .as_deref()
            .expect("a call's span row names its turn");
        let usage = row.usage.expect("a call's span row has tokens");
        let try_span = self.push_span(
            "try_run_sampling_request",
            None,
            (at(-701), at(50)),
            &[text("turn_id", turn), text("model", MODEL)],
        );
        self.push_span(
            "codex.sampling",
            Some(&try_span),
            (at(-700), at(4)),
            &[
                text("codex.turn.phase", "sampling"),
                text("conversation.id", &row.thread_id),
                text("turn.id", turn),
            ],
        );
        let receiving =
            self.push_span("receiving_stream", Some(&try_span), (at(-690), at(49)), &[]);
        Some(self.push_span(
            "handle_responses",
            Some(&receiving),
            (at(0), at(3)),
            &[
                int("gen_ai.usage.input_tokens", usage.input),
                int("gen_ai.usage.cache_read.input_tokens", usage.cached_input),
                int("gen_ai.usage.cache_write.input_tokens", usage.cache_write),
                int("gen_ai.usage.output_tokens", usage.output),
                int("codex.usage.reasoning_output_tokens", usage.reasoning),
                int("codex.usage.total_tokens", usage.input + usage.output),
            ],
        ))
    }

    /// Adds the live exec cell and the broker event that names its existing inner command.
    fn push_cell(&mut self, call: &Call, cell: u64) {
        let at = |offset_ms: i64| call.time + TimeDelta::milliseconds(offset_ms);
        let cell = cell.to_string();
        let runtime_call = format!("runtime_{}", call.response_id);
        self.push_span(
            "code_mode.handler.execute",
            None,
            (at(-100), at(50)),
            &[
                text("conversation.id", call.thread_id.as_str()),
                text("turn_id", call.turn_id.as_str()),
                text("call_id", &format!("call_{}", call.response_id)),
                text("cell.id", &cell),
                text("outcome", "completed"),
            ],
        );
        self.push_span(
            "code_mode.broker.invoke_tool",
            None,
            (at(-50), at(40)),
            &[
                text("conversation.id", call.thread_id.as_str()),
                text("cell.id", &cell),
                text("runtime_tool_call_id", &runtime_call),
                text("tool_name", "exec_command"),
            ],
        );
        // Native dispatch runs under the broker context, after its owning turn is known.
        self.spans.last_mut().expect("the broker span")["events"] = json!([{
            "name": "codex.code_mode.nested_tool_dispatched",
            "timeUnixNano": nanos(at(-50)),
            "attributes": [
                text("event.name", "codex.code_mode.nested_tool_dispatched"),
                text("conversation.id", call.thread_id.as_str()),
                text("turn_id", call.turn_id.as_str()),
                text("cell.id", &cell),
                text("runtime_tool_call_id", &runtime_call),
                text("call_id", &format!("exec-{}", call.response_id)),
                text("level", "INFO"),
                text("target", "codex_otel.trace_safe"),
            ],
        }]);
    }
}

/// `counter` with its bits mixed by `SplitMix64`'s finalizer.
const fn scrambled(counter: u64) -> u64 {
    let mixed = (counter ^ (counter >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^ (mixed >> 31)
}

/// The OTLP/JSON traces request, and each usage span's call by the span's trace and span ids.
struct Traces {
    request: Value,
    usage_span_calls: BTreeMap<(TraceId, SpanId), NativeId>,
}

/// Each join check span row as the spans Codex exports around it, the other rollout's calls but
/// its compaction, which runs under no try, and an MCP call's span in the other rollout's thread.
fn traces() -> Traces {
    let [before, _, after] = other_calls();
    let calls: Vec<Call> = rows(ROLLOUT_ROWS);
    let rows: Vec<SpanRow> = rows::<SpanRow>(SPAN_ROWS)
        .into_iter()
        .chain([&before, &after].map(SpanRow::from))
        .collect();
    let mut resources = Vec::new();
    let mut usage_span_calls = BTreeMap::new();
    for (index, thread) in THREADS.iter().chain([&OTHER_THREAD]).enumerate() {
        let mut trace = Trace {
            id: format!("{:032x}", index + 1)
                .parse()
                .expect("32 hex digits are a valid trace id"),
            spans: Vec::new(),
            span_counter: (index as u64 + 1) << 16,
        };
        for row in rows.iter().filter(|row| row.thread_id == thread.id) {
            if let Some(usage_span) = trace.push_try(row) {
                let call = row.truth.clone().expect("a call's span row names its call");
                // A span id is unique only within its trace, so each key carries the trace's id.
                usage_span_calls.insert((trace.id.clone(), usage_span), call);
            }
        }
        // An MCP call whose tool reported an error (core/src/mcp_tool_call.rs:683-717;
        // mcp_tool_call/telemetry.rs:216-224), after the other rollout's first call.
        if thread.id == OTHER_THREAD.id {
            let at = |offset_ms: i64| before.time + TimeDelta::milliseconds(offset_ms);
            trace.push_span(
                "mcp.tools.call",
                None,
                (at(100), at(400)),
                &[
                    text("rpc.system", "jsonrpc"),
                    text("rpc.method", "tools/call"),
                    text("mcp.server.name", "linear"),
                    text("mcp.server.origin", "stdio"),
                    text("mcp.transport", "stdio"),
                    text("tool.name", "get_issue"),
                    text("tool.call_id", "call_mcp_1"),
                    text("conversation.id", thread.id),
                    text("session.id", thread.id),
                    text("turn.id", before.turn_id.as_str()),
                    text("error.type", "tool_result"),
                    text("codex.mcp.error.code", "unknown"),
                ],
            );
        }
        let mut cell = 0;
        for (call, next) in calls.iter().zip(calls.iter().skip(1)) {
            if call.thread_id.as_str() != thread.id
                || call.thread_id != next.thread_id
                || call.turn_id != next.turn_id
            {
                continue;
            }
            cell += 1;
            trace.push_cell(call, cell);
        }
        resources.push(json!({
            "resource": {"attributes": [text("service.name", thread.service_name)]},
            "scopeSpans": [{"scope": {"name": "codex_otel"}, "spans": trace.spans}],
        }));
    }
    Traces {
        request: json!({"resourceSpans": resources}),
        usage_span_calls,
    }
}

/// Each call's `codex.sse_event` `response.completed`, with the thread's tier, and each
/// warm-up's, which reports 2 input tokens, no output, no turn and never a tier or effort; the
/// first call's HTTP attempt, skill use and tool result; and the OTel-only thread's prompts.
fn logs(calls: &[&Call]) -> Value {
    let warmups = rows::<SpanRow>(SPAN_ROWS)
        .into_iter()
        .filter(|row| row.warmup)
        .map(|row| {
            (
                row.thread_id,
                row.time,
                TokenUsage {
                    input: 2,
                    ..TokenUsage::default()
                },
                true,
            )
        });
    let mut completed: Vec<(String, DateTime<Utc>, TokenUsage, bool)> = calls
        .iter()
        .map(|call| (call.thread_id.to_string(), call.time, call.usage, false))
        .chain(warmups)
        .collect();
    completed.sort_by_key(|(_, time, _, _)| *time);
    let mut by_thread: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (thread_id, time, usage, is_warmup) in completed {
        let thread = thread(&thread_id);
        let mut attributes = vec![
            text("event.name", "codex.sse_event"),
            text("event.kind", "response.completed"),
            text(
                "event.timestamp",
                &time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            ),
            text("conversation.id", thread.id),
            text("originator", thread.originator),
            text("app.version", TESTED_VERSION),
            text("model", MODEL),
            int("input_token_count", usage.input),
            int("cached_token_count", usage.cached_input),
            int("cache_write_token_count", usage.cache_write),
            int("output_token_count", usage.output),
            int("reasoning_token_count", usage.reasoning),
        ];
        if !is_warmup {
            attributes.push(text("model_reasoning_effort", "low"));
            attributes.extend(thread.service_tier.map(|tier| text("service_tier", tier)));
        }
        by_thread.entry(thread_id).or_default().push(json!({
            "timeUnixNano": nanos(time), "eventName": "codex.sse_event",
            "body": {"stringValue": "codex.sse_event"}, "attributes": attributes,
        }));
    }
    let first = calls.first().expect("the fixture has calls");
    by_thread
        .entry(first.thread_id.to_string())
        .or_default()
        .extend(first_call_events(first));
    by_thread
        .entry(OTEL_ONLY_THREAD.id.to_owned())
        .or_default()
        .extend(otel_only_prompts());
    let resources: Vec<Value> = by_thread
        .into_iter()
        .map(|(thread_id, records)| {
            let thread = thread(&thread_id);
            json!({
                "resource": {"attributes": [text("service.name", thread.service_name)]},
                "scopeLogs": [{"scope": {"name": "codex_otel"}, "logRecords": records}],
            })
        })
        .collect();
    json!({"resourceLogs": resources})
}

/// Log event `name` of `thread` at `time`, with the keys Codex logs every event with and its
/// `own`.
fn log_event(thread: &Thread, name: &str, time: DateTime<Utc>, own: Vec<Value>) -> Value {
    let attributes: Vec<Value> = [
        text("event.name", name),
        text(
            "event.timestamp",
            &time.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        ),
        text("conversation.id", thread.id),
        text("originator", thread.originator),
        text("app.version", TESTED_VERSION),
        text("model", MODEL),
    ]
    .into_iter()
    .chain(own)
    .collect();
    json!({
        "timeUnixNano": nanos(time), "eventName": name,
        "body": {"stringValue": name}, "attributes": attributes,
    })
}

/// The OTel-only thread's two prompts (otel/src/events/session_telemetry.rs:1150-1195): one
/// logged, and one redacted as with `log_user_prompt` off, which keeps its length.
fn otel_only_prompts() -> [Value; 2] {
    // Codex logs the length as text (`%prompt.chars().count()`).
    let prompt = |offset_ms, length: &str, logged: &str| {
        log_event(
            &OTEL_ONLY_THREAD,
            "codex.user_prompt",
            fixture_time(offset_ms),
            vec![text("prompt_length", length), text("prompt", logged)],
        )
    };
    [
        prompt(110_000, "18", "Rename the helper."),
        prompt(111_000, "24", "[REDACTED]"),
    ]
}

/// The first call's HTTP attempt, its turn's skill use and its tool result, each with the keys
/// Codex logs every event with.
fn first_call_events(first: &Call) -> [Value; 3] {
    let event = |name: &str, time: DateTime<Utc>, own: Vec<Value>| {
        log_event(thread(first.thread_id.as_str()), name, time, own)
    };
    // The HTTP attempt that opened the first call's stream
    // (otel/src/events/session_telemetry.rs:752-815), and a skill Codex found its turn used
    // (otel/src/skill_invocation.rs:30-58).
    let opened = first.time - TimeDelta::milliseconds(700);
    let api_request = event(
        "codex.api_request",
        opened,
        vec![
            int("duration_ms", 120),
            int("http.response.status_code", 200),
            int("attempt", 1),
            text("endpoint", "/responses"),
        ],
    );
    let skill_invocation = event(
        "codex.skill_invocation",
        opened,
        vec![
            text("turn.id", first.turn_id.as_str()),
            text("skill.name", "review"),
            text("skill.scope", "repo"),
            text("skill.invocation_type", "explicit"),
        ],
    );
    // The first call's `exec` tool call's result (otel/src/tool_result.rs:35-82), which Codex
    // logs as the cell returns, 50 ms after the call.
    let tool_result = event(
        "codex.tool_result",
        first.time + TimeDelta::milliseconds(50),
        vec![
            int("tool_result_seq", 1),
            text("tool_name", "exec"),
            text("tool_namespace", "functions"),
            text("call_id", &format!("call_{}", first.response_id)),
            int("duration_ms", 150),
            flag("success", true),
            flag("output_truncated", false),
            text(
                "arguments",
                r#"text((await tools.exec_command({cmd: "echo 0"})).output);"#,
            ),
            text("output", "0\n"),
            text("mcp_server", ""),
            text("mcp_server_origin", ""),
        ],
    );
    [api_request, skill_invocation, tool_result]
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use scry_pipeline::{LinkInput, Linker as _, RawRecord, RawSignal, RawSpan, RawSpanEvent};
    use scry_schema::{
        CodexCellId, CodexCellRole, CoreRow, EdgeKind, EventId, HarnessKind, Link, Owner,
        SessionId, StepStatus, TableRows, TurnId, Unit,
    };

    use super::*;

    #[test]
    fn every_hook_names_a_rollout_the_fixture_writes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fixture = Fixture::new(dir.path().join("codex"));
        fixture.write_rollouts().expect("writes");
        // A hook names its rollout's live path: Codex archives a rollout only after its hooks.
        for hook in &fixture.hooks {
            let hook: Value = serde_json::from_str(hook).expect("JSON");
            let transcript = hook["transcript_path"].as_str().expect("a transcript path");
            let path = Path::new(transcript)
                .strip_prefix(fixture.home.join("sessions"))
                .expect("under the live folder");
            let name = path.file_name().expect("a file name");
            let written = fixture
                .rollouts
                .keys()
                .filter(|rollout| rollout.file_name() == Some(name))
                .count();
            assert_eq!(written, 1, "{transcript}");
        }
    }

    fn fixture() -> Fixture {
        Fixture::new(PathBuf::from("/codex-home"))
    }

    fn fixture_attributes(attributes: &Value) -> BTreeMap<String, String> {
        attributes
            .as_array()
            .expect("fixture attributes")
            .iter()
            .map(|attribute| {
                let value = &attribute["value"];
                assert_eq!(value.as_object().expect("an attribute value").len(), 1);
                let value = value
                    .get("stringValue")
                    .or_else(|| value.get("intValue"))
                    .or_else(|| value.get("boolValue"))
                    .expect("a fixture attribute type");
                let value = match value {
                    Value::String(value) => value.to_owned(),
                    Value::Number(_) | Value::Bool(_) => value.to_string(),
                    _ => panic!("a scalar fixture attribute"),
                };
                (
                    attribute["key"]
                        .as_str()
                        .expect("an attribute key")
                        .to_owned(),
                    value,
                )
            })
            .collect()
    }

    /// Keep generated span events, which the sampling-only fixture adapter discards.
    fn fixture_span_records(fixture: &Fixture) -> Vec<RawRecord> {
        let nanos = |value: &Value| -> i64 {
            value
                .as_str()
                .expect("nanoseconds")
                .parse()
                .expect("an i64")
        };
        let mut records = Vec::new();
        for resource in fixture.traces["resourceSpans"]
            .as_array()
            .expect("resources")
        {
            let attributes = fixture_attributes(&resource["resource"]["attributes"]);
            for scope in resource["scopeSpans"].as_array().expect("scopes") {
                for span in scope["spans"].as_array().expect("spans") {
                    let start = nanos(&span["startTimeUnixNano"]);
                    let signal = RawSignal::Span(Box::new(RawSpan {
                        start: DateTime::from_timestamp_nanos(start),
                        duration_ns: u64::try_from(nanos(&span["endTimeUnixNano"]) - start)
                            .expect("a span ends after its start"),
                        trace_id: span["traceId"]
                            .as_str()
                            .expect("trace id")
                            .parse()
                            .expect("valid trace"),
                        span_id: span["spanId"]
                            .as_str()
                            .expect("span id")
                            .parse()
                            .expect("valid span"),
                        parent_span_id: span["parentSpanId"]
                            .as_str()
                            .map(|id| id.parse().expect("valid parent")),
                        name: span["name"].as_str().expect("span name").to_owned(),
                        status_code: span["status"]["code"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                        attributes: fixture_attributes(&span["attributes"]),
                        events: span["events"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|event| RawSpanEvent {
                                timestamp: DateTime::from_timestamp_nanos(nanos(
                                    &event["timeUnixNano"],
                                )),
                                name: event["name"].as_str().expect("event name").to_owned(),
                                attributes: fixture_attributes(&event["attributes"]),
                            })
                            .collect(),
                    }));
                    // Each raw record owns the resource attributes exported with its span.
                    records.push(crate::test_rows::record(
                        crate::OTEL,
                        20_000 + records.len() as u64,
                        attributes.clone(),
                        signal,
                    ));
                }
            }
        }
        records
    }

    #[derive(Debug)]
    struct NativeCellPair {
        session: SessionId,
        turn: TurnId,
        cell: CodexCellId,
        child: EventId,
        parent: EventId,
    }

    /// Derive pairs from serialized tool records and original native calls, not cell evidence.
    fn expected_native_cell_pairs(fixture: &Fixture) -> Vec<NativeCellPair> {
        let mut outer = BTreeSet::new();
        let mut inner = BTreeMap::new();
        for text in fixture.rollouts.values() {
            for line in text.lines() {
                let line: Value = serde_json::from_str(line).expect("fixture JSON");
                let payload = &line["payload"];
                if line["type"] == "response_item"
                    && payload["type"] == "custom_tool_call"
                    && payload["name"] == "exec"
                {
                    outer.insert(payload["call_id"].as_str().expect("outer id").to_owned());
                }
                if line["type"] == "event_msg"
                    && payload["type"] == "item_completed"
                    && payload["item"]["type"] == "CommandExecution"
                {
                    inner.insert(
                        payload["item"]["id"].as_str().expect("inner id").to_owned(),
                        (
                            payload["thread_id"].as_str().expect("thread").to_owned(),
                            payload["turn_id"].as_str().expect("turn").to_owned(),
                        ),
                    );
                }
            }
        }
        let mut cells = BTreeMap::<&NativeId, u64>::new();
        let mut pairs = Vec::new();
        for call in &fixture.calls {
            let parent = format!("call_{}", call.response_id);
            if !outer.contains(&parent) {
                continue;
            }
            let child = format!("exec-{}", call.response_id);
            let (thread, turn) = inner.get(&child).expect("the serialized inner command");
            assert_eq!(thread.as_str(), call.thread_id.as_str());
            assert_eq!(turn.as_str(), call.turn_id.as_str());
            let cell = cells.entry(&call.thread_id).or_default();
            *cell += 1;
            pairs.push(NativeCellPair {
                session: crate::normalize::tools::session(&call.thread_id),
                turn: TurnId::derive(Owner::Harness(&HarnessKind::Codex), &[&call.turn_id]),
                cell: cell.to_string().parse().expect("a native cell id"),
                child: crate::normalize::tools::tool_call(
                    &child.parse().expect("a native inner id"),
                ),
                parent: crate::normalize::tools::tool_call(
                    &parent.parse().expect("a native outer id"),
                ),
            });
        }
        assert_eq!(
            pairs.len(),
            outer.len(),
            "every serialized exec has its native pair"
        );
        pairs
    }

    fn normalized_tool_rows(records: &[RawRecord]) -> Vec<CoreRow> {
        let normalizers = crate::normalize::tools::normalizers();
        TableRows::group(
            records
                .iter()
                .flat_map(|record| scry_pipeline::test_util::rows(&normalizers, record)),
        )
        .into_iter()
        .flat_map(|group| group.rows().to_vec())
        .collect()
    }

    fn native_cell_edges(rows: &[CoreRow], pairs: &[NativeCellPair]) -> Vec<(EventId, EventId)> {
        let linker = crate::link::tools::InnerCommand::new();
        let sessions: BTreeSet<_> = pairs.iter().map(|pair| pair.session).collect();
        let mut edges = Vec::new();
        for session in sessions {
            let read: Vec<_> = rows
                .iter()
                .filter(|row| {
                    matches!(row,
                        CoreRow::CodexToolCallCell(cell) if cell.session_id == session
                    )
                })
                .cloned()
                .collect();
            for link in linker.link(&LinkInput {
                unit: Unit::Session(session),
                rows: &read,
                related: &[],
                raw: scry_pipeline::RawLines::Read(&[]),
            }) {
                let Link::Edge {
                    kind: EdgeKind::ParentToolCall,
                    child,
                    parent,
                } = link
                else {
                    panic!("only native parent-tool-call edges");
                };
                edges.push((child, parent));
            }
        }
        edges.sort_unstable();
        edges
    }

    #[test]
    fn each_generated_inner_command_links_to_its_native_cell_exec() {
        let fixture = fixture();
        let pairs = expected_native_cell_pairs(&fixture);
        assert_eq!(pairs.len(), 10, "the original serialized command pairs");
        let mut expected: Vec<_> = pairs.iter().map(|pair| (pair.child, pair.parent)).collect();
        expected.sort_unstable();
        let mut records = crate::normalize::tools::tests::fixture_records();
        records.extend(fixture_span_records(&fixture));
        let rows = normalized_tool_rows(&records);
        let edges = native_cell_edges(&rows, &pairs);
        assert_eq!(
            edges, expected,
            "each original inner command needs its exact native exec parent"
        );
        for record in &records {
            if let RawSignal::Span(span) = &record.signal
                && matches!(
                    span.name.as_str(),
                    "code_mode.handler.execute" | "code_mode.broker.invoke_tool"
                )
            {
                assert_eq!(
                    crate::normalize::inventory::tests::outcome(record),
                    scry_pipeline::RecordOutcome::Mapped,
                    "native cell evidence must map without an unexpected disposition"
                );
            }
        }
        let linked: BTreeSet<_> = edges.iter().map(|(child, _)| *child).collect();
        assert!(
            pairs.iter().all(|pair| linked.contains(&pair.child)),
            "no original child may be omitted"
        );
        let cells: BTreeMap<_, _> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::CodexToolCallCell(cell) => Some((cell.header.event_id, cell.as_ref())),
                _ => None,
            })
            .collect();
        assert_eq!(cells.len(), 2 * pairs.len());
        for pair in &pairs {
            for (id, role, status) in [
                (pair.parent, CodexCellRole::Exec, Some(StepStatus::Ok)),
                (pair.child, CodexCellRole::Nested, None),
            ] {
                let cell = cells[&id];
                assert_eq!(cell.header.tenant_id, records[0].tenant_id);
                assert_eq!((cell.session_id, cell.turn_id), (pair.session, pair.turn));
                assert_eq!(cell.cell_id, pair.cell);
                assert_eq!(cell.role, role);
                assert_eq!(cell.status, status);
            }
        }
        assert_eq!(
            rows.iter()
                .filter(|row| matches!(row, CoreRow::ToolCall(_)))
                .count(),
            22
        );
        assert_eq!(
            rows.iter()
                .filter(|row| matches!(row, CoreRow::ToolCallEnd(_)))
                .count(),
            22
        );
        let mut replayed = records.clone();
        replayed.reverse();
        replayed.extend(records);
        let replayed = normalized_tool_rows(&replayed);
        assert_eq!(native_cell_edges(&replayed, &pairs), expected);
        assert_eq!(
            replayed.len(),
            rows.len(),
            "duplicate replay does not multiply rows"
        );
    }

    #[test]
    fn the_generated_records_are_pinned() {
        // Every time, id and running total the generator writes, so a change to any is reviewed.
        let fixture = fixture();
        let mut rollouts = String::new();
        for (path, text) in &fixture.rollouts {
            writeln!(rollouts, "== {}\n{text}", path.display()).expect("writes to a String");
        }
        insta::assert_snapshot!("rollouts", rollouts);
        insta::assert_snapshot!(
            "traces",
            otlp_listing(&fixture.traces, "resourceSpans", "scopeSpans", "spans")
        );
        insta::assert_snapshot!(
            "logs",
            otlp_listing(&fixture.logs, "resourceLogs", "scopeLogs", "logRecords")
        );
        insta::assert_snapshot!("hooks", fixture.hooks.join("\n"));
    }

    /// An OTLP/JSON request as one line per resource's `service.name`, then one compact line
    /// per record.
    fn otlp_listing(request: &Value, resources: &str, scopes: &str, items: &str) -> String {
        let mut text = String::new();
        for resource in request[resources].as_array().expect("resources") {
            let service = &resource["resource"]["attributes"][0]["value"]["stringValue"];
            writeln!(text, "== {service}").expect("writes to a String");
            for record in resource[scopes][0][items].as_array().expect("records") {
                writeln!(text, "{record}").expect("writes to a String");
            }
        }
        text
    }

    #[test]
    fn each_rollout_line_carries_its_ordinal_after_the_timestamp() {
        for text in fixture().rollouts.values() {
            for (ordinal, line) in text.lines().enumerate() {
                let parsed: Value = serde_json::from_str(line).expect("JSON");
                assert_eq!(parsed["ordinal"], ordinal, "{line}");
                let key_at = |key: &str| line.find(&format!(r#""{key}":"#)).expect("a key");
                assert!(
                    key_at("timestamp") < key_at("ordinal") && key_at("ordinal") < key_at("type")
                );
            }
            let meta: Value =
                serde_json::from_str(text.lines().next().expect("a line")).expect("JSON");
            assert_eq!(meta["payload"]["history_mode"], "paginated");
        }
    }

    #[test]
    fn each_front_end_writes_the_session_source_codex_gives_it() {
        let expected = [
            ("T3 Code", "vscode"),
            ("T3 Code", "vscode"),
            ("codex_exec", "exec"),
            ("codex-tui", "cli"),
        ];
        let mut pairs: Vec<(String, String)> = fixture()
            .rollouts
            .values()
            .map(|text| {
                let meta: Value =
                    serde_json::from_str(text.lines().next().expect("a line")).expect("JSON");
                let field = |key: &str| meta["payload"][key].as_str().expect(key).to_owned();
                (field("originator"), field("source"))
            })
            .collect();
        pairs.sort();
        let mut expected =
            expected.map(|(originator, source)| (originator.to_owned(), source.to_owned()));
        expected.sort();
        assert_eq!(pairs, expected);
    }

    #[test]
    fn the_accounts_rate_limit_climbs_across_threads_and_stays_within_100_percent() {
        let mut samples: Vec<(String, f64)> = fixture()
            .rollouts
            .values()
            .flat_map(|text| text.lines())
            .map(|line| serde_json::from_str::<Value>(line).expect("JSON"))
            .filter_map(|line| {
                let percent = line["payload"]["rate_limits"]["primary"]["used_percent"].as_f64()?;
                Some((line["timestamp"].as_str()?.to_owned(), percent))
            })
            .collect();
        samples.sort_by(|a, b| a.0.cmp(&b.0));
        assert!(samples.len() > 3);
        let percents: Vec<f64> = samples.iter().map(|(_, percent)| *percent).collect();
        assert!(
            percents.is_sorted() && percents.iter().all(|percent| *percent <= 100.0),
            "{percents:?}"
        );
    }
}
