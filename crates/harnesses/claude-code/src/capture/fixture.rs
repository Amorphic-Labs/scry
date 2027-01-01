//! Deterministic synthetic Claude Code input with known token totals.
//!
//! A session's transcript holding every record type 2.1.312 writes, stamped as 2.1.358 (the
//! fields 2.1.325 adds are built in `normalize::inventory`'s tests, `unfixtured_records`), a
//! subagent transcript and its `meta.json`, a fork of the session made after its compaction, the
//! OTLP `api_request` events of the same calls, the prompt of a session only OTel holds, and hook
//! payloads. Every id, time and text is made up. The transcripts share one clock, which starts at
//! 2026-11-02T17:00:00Z, and each OTLP event carries its call's final line's time.
//!
//! A response streamed over several lines repeats its `message.id` and `requestId`; only its
//! last line carries the final usage, and [`Fixture::totals`] counts that one.
//!
//! [`log_record`] and [`transcript_record`] build the raw records the agent would forward, for
//! tests that feed lines of their own to the normalizers.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, SecondsFormat, Utc};
use scry_pipeline::{FileContext, JsonlTail, RawLog, RawRecord, RawSignal, SurfaceSpec, envelope};
use scry_schema::{NativeId, TokenBuckets};
use serde_json::{Value, json};

/// The version every versioned line names, the one the harness is tested on.
pub const VERSION: &str = super::TESTED_VERSION;
/// The main session.
pub const SESSION_ID: &str = "5e55a0e1-0000-4000-8000-000000000001";
/// The session forked from the main one after its compaction.
const FORK_SESSION_ID: &str = "5e55a0e1-0000-4000-8000-000000000002";
/// A session run without persistence, which sends its OTel events and writes no transcript.
pub(crate) const OTEL_ONLY_SESSION_ID: &str = "5e55a0e1-0000-4000-8000-000000000003";
/// The subagent, whose transcript lives under the main session's folder.
pub const AGENT_ID: &str = "a5ub0000000000001";
/// The subagent's type.
const AGENT_TYPE: &str = "Explore";
/// The project folder under `projects/`, the working folder with `/` replaced by `-`.
const PROJECT: &str = "-work-demo";
const CWD: &str = "/work/demo";
const MODEL: &str = "claude-opus-5-5";
/// The transcripts' clock at second 0, 2026-11-02T17:00:00Z, in seconds since the Unix epoch.
const START_UNIX_SECONDS: u64 = 1_793_638_800;

/// One model call: its ids and its final usage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// `requestId`.
    pub request_id: NativeId,
    /// `message.id`.
    pub message_id: NativeId,
    /// The session or subagent that made it.
    pub session_id: NativeId,
    /// The turn's `promptId`.
    pub prompt_id: NativeId,
    /// The final usage, every bucket counted.
    pub tokens: TokenBuckets,
}

/// One JSONL file, relative to the config folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptFile {
    /// The path under the config folder (`projects/<project>/<session>.jsonl`).
    pub path: PathBuf,
    /// Its lines, without newlines.
    pub lines: Vec<String>,
}

/// A file beside the transcripts that holds no lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetaFile {
    /// The path under the config folder.
    pub path: PathBuf,
    /// Its text, without a final newline.
    pub text: String,
}

/// One hook payload as `scry hook claude-code` gets it on stdin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookPayload {
    /// `hook_event_name`.
    pub event: &'static str,
    /// The JSON text.
    pub body: String,
}

/// The whole synthetic input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fixture {
    /// The main session's transcript.
    pub main: TranscriptFile,
    /// The subagent's transcript, under the main session's folder.
    pub subagent: TranscriptFile,
    /// The subagent's `agent-<id>.meta.json`.
    pub subagent_meta: MetaFile,
    /// The fork's transcript, which copies the main session's lines from its compaction on.
    pub fork: TranscriptFile,
    /// Every model call the transcripts record, in order.
    pub calls: Vec<Call>,
    /// The OTLP/JSON logs request Claude Code exports: one `api_request` event per call, with the
    /// transcript's tokens, then a failed auxiliary request, a tool's result, a hook run and the
    /// OTel-only session's prompt.
    pub otlp_logs: Value,
    /// Hook payloads, in the order Claude Code sends them.
    pub hooks: Vec<HookPayload>,
}

/// Builds one file's lines with a shared header, chaining each conversation line to the one
/// before it, on a clock that advances one second per conversation line.
struct Lines {
    session_id: &'static str,
    agent_id: Option<&'static str>,
    /// The clock at the last conversation line, in seconds after `START_UNIX_SECONDS`.
    second: u32,
    next_uuid: u32,
    /// The last conversation line's uuid, the next one's parent; `None` before the first.
    parent: Option<String>,
    written: Vec<String>,
}

impl Lines {
    /// No lines yet; the first conversation line gets `first_uuid` and the second after
    /// `start_second`.
    fn new(
        session_id: &'static str,
        agent_id: Option<&'static str>,
        first_uuid: u32,
        start_second: u32,
    ) -> Self {
        Self {
            session_id,
            agent_id,
            second: start_second,
            next_uuid: first_uuid,
            parent: None,
            written: Vec::new(),
        }
    }

    /// A time after the last conversation line and before the next.
    fn between(&self) -> String {
        timestamp(self.second, 500)
    }

    /// Writes a line of a conversation record type, with the header every such line carries;
    /// its uuid.
    fn entry(&mut self, kind: &str, fields: Value) -> String {
        let uuid = uuid(self.next_uuid);
        self.next_uuid += 1;
        self.second += 1;
        let mut line = json!({
            "parentUuid": self.parent.replace(uuid.clone()),
            "isSidechain": self.agent_id.is_some(),
            "userType": "external",
            "cwd": CWD,
            "sessionId": self.session_id,
            "version": VERSION,
            "gitBranch": "main",
            "slug": "quiet-river",
            "entrypoint": "cli",
            "type": kind,
            "uuid": uuid,
            "timestamp": timestamp(self.second, 0),
        });
        if let Some(agent_id) = self.agent_id {
            line["agentId"] = agent_id.into();
            // A subagent's requests are attributed to its type.
            if kind == "assistant" {
                line["attributionAgent"] = AGENT_TYPE.into();
            }
        }
        merge(&mut line, fields);
        self.written.push(line.to_string());
        uuid
    }

    /// Writes a line of a bookkeeping type that carries only its own fields.
    fn bare(&mut self, kind: &str, fields: Value) {
        let mut line = json!({ "type": kind, "sessionId": self.session_id });
        merge(&mut line, fields);
        self.written.push(line.to_string());
    }
}

/// The transcript time `second` seconds and `millis` milliseconds after `START_UNIX_SECONDS`.
fn timestamp(second: u32, millis: u32) -> String {
    let seconds = i64::try_from(START_UNIX_SECONDS + u64::from(second))
        .expect("the fixture clock fits an i64");
    DateTime::from_timestamp(seconds, millis * 1_000_000)
        .expect("the fixture clock is in range")
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Sets each of `fields`' keys on the object `line`, over any it already holds.
pub(crate) fn merge(line: &mut Value, fields: Value) {
    if let (Value::Object(line), Value::Object(fields)) = (line, fields) {
        line.extend(fields);
    }
}

fn uuid(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

fn id(text: &str) -> NativeId {
    text.parse().expect("a valid native id")
}

/// The cache writes of both lifetimes.
fn cache_write(tokens: &TokenBuckets) -> Option<u64> {
    tokens
        .cache_write_5m
        .zip(tokens.cache_write_1h)
        .map(|(five_minutes, one_hour)| five_minutes + one_hour)
}

/// The transcript's `message.usage` for `tokens`, made in one sampling iteration, with every
/// key 2.1.312 writes.
fn usage(tokens: &TokenBuckets) -> Value {
    let TokenBuckets {
        input_uncached,
        cache_read,
        cache_write_5m,
        cache_write_1h,
        output,
    } = *tokens;
    let cache_creation = json!({
        "ephemeral_1h_input_tokens": cache_write_1h,
        "ephemeral_5m_input_tokens": cache_write_5m,
    });
    json!({
        "output_tokens_details": { "thinking_tokens": 0 },
        "input_tokens": input_uncached,
        "cache_creation_input_tokens": cache_write(tokens),
        "cache_read_input_tokens": cache_read,
        "output_tokens": output,
        "server_tool_use": { "web_search_requests": 0, "web_fetch_requests": 0 },
        "service_tier": "standard",
        "cache_creation": cache_creation,
        "inference_geo": "global",
        "iterations": [{
            "type": "message",
            "input_tokens": input_uncached,
            "output_tokens": output,
            "cache_read_input_tokens": cache_read,
            "cache_creation_input_tokens": cache_write(tokens),
            "cache_creation": cache_creation,
        }],
        "speed": "standard",
        "fallback_credit": null,
    })
}

/// Where a call's final line sits in its transcript.
struct Answer {
    uuid: String,
    /// Its clock second, as [`Lines::second`].
    second: u32,
}

/// Writes a model call's lines: a thinking line with partial usage, then the final line.
fn call(
    lines: &mut Lines,
    call: &Call,
    content: Value,
    stop_reason: &str,
    request_ref: Option<&str>,
) -> Answer {
    let assistant = |content: Value, stop_reason: Value, tokens: &TokenBuckets| {
        let mut line = json!({
            "requestId": call.request_id,
            "requestedModel": MODEL,
            "effort": "high",
            "message": {
                "id": call.message_id,
                "type": "message",
                "role": "assistant",
                "model": MODEL,
                "content": content,
                "stop_reason": stop_reason,
                "stop_sequence": null,
                "usage": usage(tokens),
            },
        });
        if let Some(request_ref) = request_ref {
            line["requestRef"] = request_ref.into();
        }
        line
    };
    let partial = TokenBuckets {
        output: Some(1),
        ..call.tokens
    };
    let thinking =
        json!([{ "type": "thinking", "thinking": "Plan the edit.", "signature": "c2lnbmF0dXJl" }]);
    lines.entry("assistant", assistant(thinking, Value::Null, &partial));
    let uuid = lines.entry(
        "assistant",
        assistant(content, stop_reason.into(), &call.tokens),
    );
    Answer {
        uuid,
        second: lines.second,
    }
}

fn new_call(n: u32, session_id: &str, prompt_id: &str, tokens: TokenBuckets) -> Call {
    Call {
        request_id: id(&format!("req_fixture{n:04}")),
        message_id: id(&format!("msg_fixture{n:04}")),
        session_id: id(session_id),
        prompt_id: id(prompt_id),
        tokens,
    }
}

/// Buckets that are all counted.
const fn counted(
    input_uncached: u64,
    output: u64,
    cache_read: u64,
    cache_write_5m: u64,
    cache_write_1h: u64,
) -> TokenBuckets {
    TokenBuckets {
        input_uncached: Some(input_uncached),
        cache_read: Some(cache_read),
        cache_write_5m: Some(cache_write_5m),
        cache_write_1h: Some(cache_write_1h),
        output: Some(output),
    }
}

impl Fixture {
    /// The fixture; the same every time.
    pub fn new() -> Self {
        let prompt_id = "f1a7c000-0000-4000-8000-000000000001";
        let calls = [
            new_call(1, SESSION_ID, prompt_id, counted(3, 120, 0, 0, 9_000)),
            new_call(2, AGENT_ID, prompt_id, counted(5, 80, 4_000, 300, 0)),
            new_call(3, SESSION_ID, prompt_id, counted(2, 240, 9_000, 0, 450)),
        ];
        let Transcripts {
            main,
            subagent,
            answered_seconds,
        } = transcripts(prompt_id, &calls);
        let fork_lines = fork(&main);
        let session_folder = Path::new("projects").join(PROJECT);
        let subagents = session_folder.join(SESSION_ID).join("subagents");
        Self {
            main: TranscriptFile {
                path: session_folder.join(format!("{SESSION_ID}.jsonl")),
                lines: main,
            },
            subagent: TranscriptFile {
                path: subagents.join(format!("agent-{AGENT_ID}.jsonl")),
                lines: subagent,
            },
            subagent_meta: MetaFile {
                path: subagents.join(format!("agent-{AGENT_ID}.meta.json")),
                text: json!({ "agentType": AGENT_TYPE, "toolUseId": "toolu_fixture0001" })
                    .to_string(),
            },
            fork: TranscriptFile {
                path: session_folder.join(format!("{FORK_SESSION_ID}.jsonl")),
                lines: fork_lines,
            },
            otlp_logs: otlp_logs(&calls, &answered_seconds),
            hooks: hooks(prompt_id),
            calls: calls.into(),
        }
    }

    /// Every transcript: the main one, the subagent's and the fork's.
    pub fn transcripts(&self) -> [&TranscriptFile; 3] {
        [&self.main, &self.subagent, &self.fork]
    }

    /// The sum of every call's final usage, per bucket.
    pub fn totals(&self) -> TokenBuckets {
        let sum = |bucket: fn(&TokenBuckets) -> Option<u64>| -> Option<u64> {
            self.calls.iter().map(|call| bucket(&call.tokens)).sum()
        };
        TokenBuckets {
            input_uncached: sum(|tokens| tokens.input_uncached),
            cache_read: sum(|tokens| tokens.cache_read),
            cache_write_5m: sum(|tokens| tokens.cache_write_5m),
            cache_write_1h: sum(|tokens| tokens.cache_write_1h),
            output: sum(|tokens| tokens.output),
        }
    }

    /// Writes the transcripts and the subagent's `meta.json` under `config_dir`, as Claude
    /// Code lays them out under its config folder.
    ///
    /// # Errors
    ///
    /// When a folder or file can't be written.
    pub fn write(&self, config_dir: &Path) -> io::Result<()> {
        let files = self
            .transcripts()
            .into_iter()
            .map(|file| (&file.path, file.lines.join("\n") + "\n"))
            .chain([(
                &self.subagent_meta.path,
                format!("{}\n", self.subagent_meta.text),
            )]);
        for (path, text) in files {
            let path = config_dir.join(path);
            std::fs::create_dir_all(path.parent().expect("a file under the config folder"))?;
            std::fs::write(path, text)?;
        }
        Ok(())
    }
}

impl Fixture {
    /// Writes the OTLP/JSON logs request as `otlp-logs.json` and each hook payload as
    /// `hooks/<nn>-<event>.json`, numbered in order, under `dir`, for tests and stand-ins that
    /// post them.
    ///
    /// # Errors
    ///
    /// When a folder or file can't be written.
    pub fn write_payloads(&self, dir: &Path) -> io::Result<()> {
        let hooks = dir.join("hooks");
        std::fs::create_dir_all(&hooks)?;
        let otlp = serde_json::to_string_pretty(&self.otlp_logs).expect("JSON values serialize");
        std::fs::write(dir.join("otlp-logs.json"), otlp + "\n")?;
        for (n, hook) in (1_u32..).zip(&self.hooks) {
            std::fs::write(
                hooks.join(format!("{n:02}-{}.json", hook.event)),
                format!("{}\n", hook.body),
            )?;
        }
        Ok(())
    }
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}

/// The main and subagent transcripts' lines, and the clock second of each call's final line,
/// in call order.
struct Transcripts {
    main: Vec<String>,
    subagent: Vec<String>,
    answered_seconds: [u32; 3],
}

/// The main session, holding every record type 2.1.312 writes in a main transcript, around its
/// two calls and the subagent's run, which makes the delegated call.
fn transcripts(prompt_id: &str, [first, delegated, last]: &[Call; 3]) -> Transcripts {
    let mut lines = Lines::new(SESSION_ID, None, 1, 0);

    // Session start bookkeeping, before any line names a version.
    lines.bare("queue-operation", json!({ "operation": "enqueue", "timestamp": timestamp(0, 0), "content": "Rename the helper." }));
    lines.bare("mode", json!({ "mode": "default" }));
    lines.bare("atis-latch", json!({ "atis": false }));

    // The prompt and its context.
    lines.entry("attachment", json!({ "attachment": { "type": "date", "content": "2026-11-02" }, "rendered": [{ "content": "<system-reminder>\nToday's date is 2026-11-02.\n</system-reminder>" }], "renderedRole": "system" }));
    let prompt = lines.entry(
        "user",
        json!({
            "promptId": prompt_id,
            "turnOrigin": "human",
            "permissionMode": "default",
            "message": { "role": "user", "content": "Rename the helper in lib.rs." },
        }),
    );
    lines.entry("user", json!({ "isMeta": true, "message": { "role": "user", "content": "<local-command-caveat>Synthetic.</local-command-caveat>" } }));

    // The first request, recorded as it is sent, before its answer.
    // The hashes are the SHA-256 of the shape's and the prompt's canonical JSON.
    let api_request_id = "apireq0001";
    let sent_at = lines.between();
    let shape_hash = "036bbc4047f0102cf4742602dc201f76eea105cb521f853af596259be24fbe57";
    let prompt_hash = "054dc9f8281dc784a668fedc73dab7bc2f1e8dbf477ad204e6a95f0422a3ba1e";
    lines.bare("api-request-shape", json!({ "version": VERSION, "shape": { "tools": 12 }, "shapeHash": shape_hash, "timestamp": sent_at }));
    lines.bare(
        "api-request",
        json!({
            "version": VERSION, "id": api_request_id, "querySource": "repl_main_thread",
            "requestDigest": "digest0001", "shapeHash": shape_hash, "timestamp": sent_at,
            "params": { "model": MODEL }, "keep": 0, "tail": [prompt_hash],
            "cacheControl": [{ "path": ["messages", 0, "content", 0], "value": { "type": "ephemeral" } }],
        }),
    );
    lines.bare("api-request-blob", json!({ "hash": prompt_hash, "message": { "role": "user", "content": "Rename the helper in lib.rs." } }));

    // The first call delegates to a subagent, which runs while the call waits for its result.
    let task = json!([{ "type": "tool_use", "id": "toolu_fixture0001", "name": "Task", "input": { "description": "Find the helper", "prompt": "Find the helper.", "subagent_type": AGENT_TYPE } }]);
    let delegating = call(&mut lines, first, task, "tool_use", Some(api_request_id));
    lines.entry("attachment", json!({ "attachment": { "type": "hook_success", "hookName": "PreToolUse:Task", "toolUseID": "toolu_fixture0001", "hookEvent": "PreToolUse", "content": "", "stdout": "", "stderr": "", "exitCode": 0, "command": "/opt/scry/bin/scry hook claude-code --port 14319", "durationMs": 12 } }));
    let mut subagent = Lines::new(SESSION_ID, Some(AGENT_ID), 501, lines.second);
    subagent.entry("user", json!({ "promptId": prompt_id, "message": { "role": "user", "content": "Find the helper." } }));
    let delegated_answer = call(
        &mut subagent,
        delegated,
        json!([{ "type": "text", "text": "It is in lib.rs." }]),
        "end_turn",
        None,
    );
    lines.second = subagent.second;
    lines.entry("user", json!({
        "promptId": prompt_id,
        "sourceToolAssistantUUID": delegating.uuid,
        "toolUseResult": { "status": "completed", "agentId": AGENT_ID, "agentType": AGENT_TYPE },
        "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_fixture0001", "content": "It is in lib.rs." }] },
    }));

    // The second call answers; the turn ends.
    let answer_content = json!([{ "type": "text", "text": "Renamed it." }]);
    let answer = call(&mut lines, last, answer_content, "end_turn", None);
    // The turn end's `Stop` hooks: one formats, one blocks by exiting 2 and has no attachment.
    let leaf = lines.entry("system", json!({ "subtype": "stop_hook_summary", "hookCount": 2, "hookInfos": [{ "command": "./format.sh", "durationMs": 80 }, { "command": "./plan-check.sh" }], "hookErrors": ["[./plan-check.sh]: step 2 of the plan is open"], "hookAdditionalContext": [], "preventedContinuation": false, "stopReason": "", "hasOutput": true, "level": "suggestion", "toolUseID": "toolu_fixture0002", "totalDurationMs": 95 }));
    lines.bare("ai-title", json!({ "aiTitle": "Rename a helper" }));
    lines.bare("frame-link", json!({ "artifactCount": 1, "timestamp": lines.between(), "title": "Helper rename", "path": "/work/demo/notes.html", "frameUrl": "https://frames.example/f-1" }));
    lines.bare(
        "custom-title",
        json!({ "customTitle": "Helper rename", "timestamp": lines.between(), "uuid": uuid(900) }),
    );
    lines.bare("agent-name", json!({ "agentName": "quiet-river" }));
    // The session moves into a subfolder, then works in a worktree.
    lines.bare("relocated", json!({ "relocatedCwd": "/work/demo/app" }));
    let session_id = lines.session_id;
    lines.bare("worktree-state", json!({ "worktreeSession": { "originalCwd": "/work/demo", "preEnterOriginalCwd": "/work/demo/app", "worktreePath": "/work/demo/.claude/worktrees/rename", "worktreeName": "rename", "worktreeBranch": "worktree-rename", "originalBranch": "main", "originalHeadCommit": "0123abc", "sessionId": session_id, "tmuxSessionName": "demo-rename", "hookBased": false, "enteredExisting": false, "madeElsewhere": true } }));
    lines.bare(
        "last-prompt",
        json!({ "lastPrompt": "Rename the helper in lib.rs.", "leafUuid": leaf }),
    );
    lines.bare("tools-used", json!({ "tools": ["Task"] }));
    lines.bare("pr-link", json!({ "prNumber": 7, "prRepository": "example/demo", "prUrl": "https://example.com/example/demo/pull/7", "timestamp": lines.between() }));
    lines.bare("file-history-snapshot", json!({ "messageId": prompt, "isSnapshotUpdate": false, "snapshot": { "trackedFileBackups": {} } }));

    // A request's retried try, a local command and a compaction.
    lines.entry("system", json!({ "subtype": "api_error", "level": "error", "error": { "message": "Overloaded", "status": 529, "requestId": "req_fixture0098", "formatted": "Overloaded", "connection": null, "isNetworkDown": false, "rateLimits": null, "noResponse": null }, "retryAttempt": 1, "maxRetries": 10, "retryInMs": 500, "source": "request_retry" }));
    lines.entry("system", json!({ "subtype": "informational", "level": "notice", "isMeta": false, "content": "Git Bash wasn't found, so a hook ran in PowerShell." }));
    lines.entry("system", json!({ "subtype": "model_refusal_no_fallback", "level": "warning", "isMeta": false, "content": "", "originalModel": MODEL, "requestId": "req_fixture0099", "apiRefusalCategory": "cyber", "apiRefusalExplanation": "Synthetic.", "refusedUserMessageUuid": prompt }));
    lines.entry("assistant", json!({
        "message": {
            "diagnostics": null, "id": uuid(700), "container": null, "model": "<synthetic>", "role": "assistant",
            "stop_details": null, "stop_reason": "stop_sequence", "stop_sequence": "", "type": "message",
            "usage": {
                "output_tokens_details": null, "input_tokens": 0, "output_tokens": 0, "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0, "server_tool_use": { "web_search_requests": 0, "web_fetch_requests": 0 },
                "service_tier": null, "cache_creation": { "ephemeral_1h_input_tokens": 0, "ephemeral_5m_input_tokens": 0 },
                "inference_geo": null, "iterations": null, "speed": null, "fallback_credit": null,
            },
            "content": [{ "type": "text", "text": "API Error: 529 Overloaded." }], "context_management": null,
        },
        "error": "server_error",
        "isApiErrorMessage": true,
    }));
    let command = lines.entry("system", json!({ "subtype": "local_command", "level": "info", "isMeta": false, "content": "<command-name>/cost</command-name>" }));
    lines.entry("system", json!({ "subtype": "compact_boundary", "level": "info", "isMeta": false, "content": "Conversation compacted", "logicalParentUuid": command, "compactMetadata": { "trigger": "manual", "preTokens": 18_812, "postTokens": 2_100, "durationMs": 9_000 } }));
    lines.entry("user", json!({ "isCompactSummary": true, "isVisibleInTranscriptOnly": true, "message": { "role": "user", "content": "Summary: the helper was renamed." } }));
    lines.bare("cost-state", json!({ "totalCostUSD": 0.25, "totalAPIDuration": 9_000, "totalAPIDurationWithoutRetries": 8_500, "totalDuration": 60_000, "totalToolDuration": 1_000, "totalLinesAdded": 1, "totalLinesRemoved": 1, "hasUnknownModelCost": false, "modelUsage": { MODEL: { "inputTokens": 12, "outputTokens": 30, "thinkingTokens": 8, "cacheReadInputTokens": 900, "cacheCreationInputTokens": 400, "cacheCreationEphemeral5mInputTokens": 100, "cacheCreationEphemeral1hInputTokens": 300, "webSearchRequests": 0, "costUSD": 0.25 } }, "startTime": 1_767_225_600_000_i64 }));
    lines.bare("fork-context-ref", json!({ "agentId": AGENT_ID, "parentSessionId": SESSION_ID, "parentLastUuid": delegating.uuid, "contextLength": 3 }));

    hook_lines(&mut lines);
    injected_lines(&mut lines);
    append_session_metadata(&mut lines);
    Transcripts {
        main: lines.written,
        subagent: subagent.written,
        answered_seconds: [delegating.second, delegated_answer.second, answer.second],
    }
}

/// Unversioned session metadata, including the route Claude Code 2.1.346 writes.
fn append_session_metadata(lines: &mut Lines) {
    lines.bare(
        "session-owner",
        json!({ "accountUuid": uuid(801), "organizationUuid": uuid(802) }),
    );
    lines.bare(
        "api-request-route",
        json!({ "provider": "anthropic", "credential": "login" }),
    );
}

/// The hook result attachments of the person's own hooks, after the compaction: one fails, one
/// times out and one succeeds; one blocks and one fails before its command runs; then what runs
/// returned beside their lines, and a queued prompt.
fn hook_lines(lines: &mut Lines) {
    lines.entry("attachment", json!({ "attachment": { "type": "hook_non_blocking_error", "hookName": "PostToolUse:Task", "toolUseID": "toolu_fixture0001", "hookEvent": "PostToolUse", "stderr": "lint: /work/demo/lib.rs:3: unused import\nlint: 1 problem", "stdout": "", "exitCode": 1, "command": "./lint.sh", "durationMs": 340 } }));
    lines.entry("attachment", json!({ "attachment": { "type": "hook_cancelled", "hookName": "Stop", "toolUseID": "e1b20000-0000-4000-8000-000000000001", "hookEvent": "Stop", "command": "./notify.sh", "durationMs": 5_000, "timedOut": true, "timeoutMs": 5_000 } }));
    lines.entry("attachment", json!({ "attachment": { "type": "hook_success", "hookName": "Stop", "toolUseID": "e1b20000-0000-4000-8000-000000000002", "hookEvent": "Stop", "content": "", "stdout": "formatted", "stderr": "", "exitCode": 0, "command": "./format.sh", "durationMs": 80 } }));
    lines.entry("attachment", json!({ "attachment": { "type": "hook_blocking_error", "hookName": "PostToolUse:Task", "toolUseID": "toolu_fixture0001", "hookEvent": "PostToolUse", "blockingError": { "blockingError": "[./guard.sh]: lib.rs changed outside the plan", "command": "./guard.sh" } }, "rendered": [{ "content": "<system-reminder>\nPostToolUse:Task hook blocking error from command: \"./guard.sh\": [./guard.sh]: lib.rs changed outside the plan\n</system-reminder>" }], "renderedRole": "system" }));
    lines.entry("attachment", json!({ "attachment": { "type": "hook_error_during_execution", "hookName": "PostToolUse:Task", "toolUseID": "toolu_fixture0001", "hookEvent": "PostToolUse", "content": "Failed to prepare hook input: tool_response is 2048 bytes over the limit", "command": "./audit.sh", "durationMs": 3 } }));
    lines.entry("attachment", json!({ "attachment": { "type": "hook_additional_context", "content": ["Lint is clean."], "hookName": "PostToolUse:Task", "toolUseID": "toolu_fixture0001", "hookEvent": "PostToolUse" }, "rendered": [{ "content": "<system-reminder>\nPostToolUse:Task hook additional context: Lint is clean.\n</system-reminder>" }], "renderedRole": "system" }));
    lines.entry("attachment", json!({ "attachment": { "type": "hook_system_message", "content": "Formatted 1 file.", "hookName": "Stop", "toolUseID": "e1b20000-0000-4000-8000-000000000002", "hookEvent": "Stop" } }));
    lines.entry("attachment", json!({ "attachment": { "type": "hook_stopped_continuation", "message": "The plan is done.", "hookName": "Stop", "toolUseID": "e1b20000-0000-4000-8000-000000000002", "hookEvent": "Stop" }, "rendered": [{ "content": "<system-reminder>\nStop hook stopped continuation: The plan is done.\n</system-reminder>" }], "renderedRole": "system" }));
    lines.entry("attachment", json!({ "attachment": { "type": "hook_permission_decision", "decision": "allow", "toolUseID": "toolu_fixture0001", "hookEvent": "PermissionRequest" } }));
    lines.entry("attachment", json!({ "attachment": { "type": "hook_deferred_tool", "toolUseID": "toolu_fixture0001", "toolName": "Task", "toolInput": { "description": "Find the helper", "prompt": "Find the helper.", "subagent_type": AGENT_TYPE }, "hookName": "PreToolUse:Task", "hookEvent": "PreToolUse", "permissionMode": "default" } }));
    lines.entry("attachment", json!({ "attachment": { "type": "queued_command", "prompt": "Also rename its test.", "source_uuid": uuid(901), "origin": { "kind": "human" }, "commandMode": "prompt" }, "rendered": [{ "content": "The user sent a new message while you were working:\nAlso rename its test." }], "renderedRole": "system" }));
}

/// Prompts Claude Code queued itself while a turn ran: a background task's notification, with the
/// task's totals, and a coordinator's message, with the `reminderId` its reminders collapse by.
fn queued_by_claude_code(lines: &mut Lines) {
    lines.entry("attachment", json!({ "attachment": { "type": "queued_command", "prompt": "<task-notification>\n<task-id>c3d4</task-id>\n<status>completed</status>\n</task-notification>", "source_uuid": uuid(902), "origin": { "kind": "task-notification" }, "commandMode": "task-notification", "usage": { "totalTokens": 1_200, "toolUses": 3, "durationMs": 4_000 } }, "rendered": [{ "content": "[SYSTEM NOTIFICATION - NOT USER INPUT]\nThis is an automated background-task event, NOT a message from the user.\n<task-notification>\n<task-id>c3d4</task-id>\n<status>completed</status>\n</task-notification>" }], "renderedRole": "system" }));
    lines.entry("attachment", json!({ "attachment": { "type": "queued_command", "prompt": "Check the lint too.", "source_uuid": uuid(903), "origin": { "kind": "coordinator" }, "commandMode": "prompt", "reminderId": "0f1e2d3c4b5a6978" }, "rendered": [{ "content": "<system-reminder>\nThe coordinator sent a message while you were working:\nCheck the lint too.\n</system-reminder>" }], "renderedRole": "system" }));
}

/// Lines Claude Code writes into the conversation itself, after the hooks: prompts it queued, a
/// finished background task's notification, a local command's output, a `SessionStart` hook's
/// output the model gets, and session context it renders nothing for.
fn injected_lines(lines: &mut Lines) {
    queued_by_claude_code(lines);
    lines.entry("user", json!({ "origin": { "kind": "task-notification" }, "message": { "role": "user", "content": "<task-notification>\n<task-id>b7f2</task-id>\n<status>completed</status>\n</task-notification>" } }));
    lines.entry("user", json!({ "message": { "role": "user", "content": "<local-command-stdout>Model: claude-opus-5-5</local-command-stdout>" } }));
    lines.entry("attachment", json!({ "attachment": { "type": "hook_success", "hookName": "SessionStart:compact", "toolUseID": "e1b20000-0000-4000-8000-000000000003", "hookEvent": "SessionStart", "content": "Branch main is clean.", "stdout": "Branch main is clean.", "stderr": "", "exitCode": 0, "command": "./status.sh", "durationMs": 20 }, "rendered": [{ "content": "<system-reminder>\nSessionStart:compact hook success: Branch main is clean.\n</system-reminder>" }], "renderedRole": "system" }));
    lines.entry(
        "attachment",
        json!({ "attachment": { "type": "session_context", "context": {} } }),
    );
}

/// The main session's fork after its compaction, as 2.1.312's branch writes it: a copy of each
/// conversation line from the boundary on.
fn fork(main: &[String]) -> Vec<String> {
    let copied = main
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).expect("JSON"))
        .skip_while(|line| line["subtype"] != "compact_boundary")
        .filter(|line| {
            matches!(
                line["type"].as_str(),
                Some("user" | "assistant" | "attachment" | "system")
            )
        });
    fork_copies(copied, SESSION_ID, FORK_SESSION_ID)
}

/// Session `fork_session`'s copies of `lines` of session `parent_session`, as Claude Code 2.1.312
/// writes a fork: each keeps its line's uuid, names the line it copies, and is chained from the
/// copy before it, the first from no parent.
pub(crate) fn fork_copies(
    lines: impl IntoIterator<Item = Value>,
    parent_session: &str,
    fork_session: &str,
) -> Vec<String> {
    let mut copies = Vec::new();
    let mut parent = Value::Null;
    for mut line in lines {
        let uuid = line["uuid"].clone();
        merge(
            &mut line,
            json!({
                "sessionId": fork_session,
                "parentUuid": parent,
                "isSidechain": false,
                "forkedFrom": { "sessionId": parent_session, "messageUuid": uuid },
            }),
        );
        copies.push(line.to_string());
        parent = uuid;
    }
    copies
}

/// One OTLP/JSON string attribute.
fn attribute(key: &str, value: &str) -> Value {
    json!({ "key": key, "value": { "stringValue": value } })
}

/// A bucket's count as an OTLP attribute value; the fixture counts every bucket.
fn count(bucket: Option<u64>) -> String {
    bucket.unwrap_or_default().to_string()
}

/// The OTLP/JSON logs request with one `api_request` event per call, at the clock second its
/// final line was written, from `answered_seconds`, then the `api_error` of an auxiliary call
/// that failed, which no transcript line records, the subagent tool's `tool_result`, the
/// `PostToolUse` hooks' start and end events, and the OTel-only session's prompt.
fn otlp_logs(calls: &[Call], answered_seconds: &[u32]) -> Value {
    let failed_at = answered_seconds.last().copied().unwrap_or_default() + 1;
    let time_ns = ((START_UNIX_SECONDS + u64::from(failed_at)) * 1_000_000_000).to_string();
    let tool_and_hooks = tool_and_hook_events(&calls[0], &time_ns);
    let failure = json!({
        "timeUnixNano": time_ns,
        "body": { "stringValue": "claude_code.api_error" },
        "attributes": [
            attribute("event.name", "api_error"),
            attribute("session.id", SESSION_ID),
            attribute("prompt.id", calls[0].prompt_id.as_str()),
            attribute("model", MODEL),
            attribute("error", "Request timed out after 60000ms"),
            attribute("duration_ms", "60000"),
            attribute("attempt", "3"),
            attribute("client_request_id", "c11e0000-0000-4000-8000-000000000001"),
            attribute("speed", "normal"),
            attribute("query_source", "hook_prompt"),
        ],
    });
    let records: Vec<Value> = calls
        .iter()
        .zip(answered_seconds)
        .zip(1_u64..)
        .map(|((call, second), n)| {
            let tokens = &call.tokens;
            let time_ns = (START_UNIX_SECONDS + u64::from(*second)) * 1_000_000_000;
            json!({
                "timeUnixNano": time_ns.to_string(),
                "body": { "stringValue": "claude_code.api_request" },
                "attributes": [
                    attribute("event.name", "api_request"),
                    attribute("session.id", SESSION_ID),
                    attribute("prompt.id", call.prompt_id.as_str()),
                    attribute("request_id", call.request_id.as_str()),
                    attribute("model", MODEL),
                    attribute("input_tokens", &count(tokens.input_uncached)),
                    attribute("output_tokens", &count(tokens.output)),
                    attribute("cache_read_tokens", &count(tokens.cache_read)),
                    attribute("cache_creation_tokens", &count(cache_write(tokens))),
                    attribute("duration_ms", &(1_000 * n).to_string()),
                    attribute("ttft_ms", &(300 * n).to_string()),
                ],
            })
        })
        .chain([failure])
        .chain(tool_and_hooks)
        .chain([otel_only_prompt(failed_at + 1)])
        .collect();
    json!({
        "resourceLogs": [{
            "resource": { "attributes": [attribute("service.name", "claude-code"), attribute("service.version", VERSION)] },
            "scopeLogs": [{ "scope": { "name": "com.anthropic.claude_code.events", "version": VERSION }, "logRecords": records }],
        }],
    })
}

/// The `user_prompt` of the OTel-only session's prompt at clock second `second`, sent with
/// `OTEL_LOG_USER_PROMPTS` on, with the keys Claude Code 2.1.312 adds.
fn otel_only_prompt(second: u32) -> Value {
    let prompt = "Summarize the diff.";
    json!({
        "timeUnixNano": ((START_UNIX_SECONDS + u64::from(second)) * 1_000_000_000).to_string(),
        "body": { "stringValue": "claude_code.user_prompt" },
        "attributes": [
            attribute("event.name", "user_prompt"),
            attribute("session.id", OTEL_ONLY_SESSION_ID),
            attribute("event.timestamp", &timestamp(second, 0)),
            attribute("event.sequence", "1"),
            attribute("prompt.id", "f1a7c000-0000-4000-8000-000000000002"),
            attribute("message.uuid", &uuid(900)),
            // JavaScript's `String.length`, in UTF-16 code units.
            attribute("prompt_length", &prompt.encode_utf16().count().to_string()),
            attribute("prompt", prompt),
            attribute("prompt_text", prompt),
        ],
    })
}

/// The `tool_result` of `call`'s subagent tool and its `PostToolUse` hooks' start and end
/// events, at `time_ns`.
fn tool_and_hook_events(call: &Call, time_ns: &str) -> [Value; 3] {
    let event = |name: &str, attributes: Vec<Value>| {
        json!({
            "timeUnixNano": time_ns,
            "body": { "stringValue": format!("claude_code.{name}") },
            "attributes": attributes,
        })
    };
    let prompt_id = call.prompt_id.as_str();
    let hook_run = [
        attribute("session.id", SESSION_ID),
        attribute("prompt.id", prompt_id),
        attribute("hook_event", "PostToolUse"),
        attribute("hook_name", "PostToolUse:Task"),
        attribute("num_hooks", "2"),
        attribute("managed_only", "false"),
        attribute("hook_source", "merged"),
        attribute("safe_mode", "false"),
    ];
    [
        event(
            "tool_result",
            vec![
                attribute("event.name", "tool_result"),
                attribute("session.id", SESSION_ID),
                attribute("prompt.id", prompt_id),
                attribute("tool_name", "Task"),
                attribute("tool_use_id", "toolu_fixture0001"),
                attribute("success", "true"),
                attribute("duration_ms", "4000"),
                attribute("tool_input_size_bytes", "96"),
                attribute("tool_result_size_bytes", "16"),
                attribute("decision_source", "config"),
                attribute("decision_type", "accept"),
                attribute("request_id", call.request_id.as_str()),
            ],
        ),
        event(
            "hook_execution_start",
            [
                attribute("event.name", "hook_execution_start"),
                attribute("event.sequence", "11"),
            ]
            .into_iter()
            .chain(hook_run.clone())
            .collect(),
        ),
        event(
            "hook_execution_complete",
            [
                attribute("event.name", "hook_execution_complete"),
                attribute("event.sequence", "12"),
            ]
            .into_iter()
            .chain(hook_run)
            .chain([
                attribute("num_success", "1"),
                attribute("num_blocking", "0"),
                attribute("num_non_blocking_error", "1"),
                attribute("num_cancelled", "0"),
                attribute("total_duration_ms", "352"),
            ])
            .collect(),
        ),
    ]
}

/// The hook payloads of the session, in order.
fn hooks(prompt_id: &str) -> Vec<HookPayload> {
    let transcript_path = format!("/config/claude/projects/{PROJECT}/{SESSION_ID}.jsonl");
    let agent_transcript_path =
        format!("/config/claude/projects/{PROJECT}/{SESSION_ID}/subagents/agent-{AGENT_ID}.jsonl");
    let payload = |event: &'static str, fields: Value| {
        let mut body = json!({
            "session_id": SESSION_ID,
            "transcript_path": transcript_path,
            "cwd": CWD,
            "permission_mode": "default",
            "hook_event_name": event,
        });
        merge(&mut body, fields);
        HookPayload {
            event,
            body: body.to_string(),
        }
    };
    let task_input = json!({ "description": "Find the helper", "prompt": "Find the helper.", "subagent_type": "Explore" });
    vec![
        payload(
            "SessionStart",
            json!({ "source": "startup", "model": MODEL }),
        ),
        payload(
            "UserPromptSubmit",
            json!({ "prompt_id": prompt_id, "prompt": "Rename the helper in lib.rs." }),
        ),
        payload(
            "PreToolUse",
            json!({ "prompt_id": prompt_id, "tool_name": "Task", "tool_input": task_input, "tool_use_id": "toolu_fixture0001" }),
        ),
        payload(
            "SubagentStart",
            json!({ "prompt_id": prompt_id, "agent_id": AGENT_ID, "agent_type": "Explore" }),
        ),
        payload(
            "SubagentStop",
            json!({ "prompt_id": prompt_id, "agent_id": AGENT_ID, "agent_transcript_path": agent_transcript_path, "agent_type": "Explore", "stop_hook_active": false }),
        ),
        payload(
            "PostToolUse",
            json!({ "prompt_id": prompt_id, "tool_name": "Task", "tool_input": task_input, "tool_response": { "status": "completed" }, "tool_use_id": "toolu_fixture0001" }),
        ),
        payload(
            "Stop",
            json!({ "prompt_id": prompt_id, "stop_hook_active": false }),
        ),
        payload(
            "Notification",
            json!({ "notification_type": "idle_prompt", "message": "Claude is waiting for your input" }),
        ),
        payload("SessionEnd", json!({ "reason": "prompt_input_exit" })),
    ]
}

/// The harness's transcript surface, which the agent keeps each file's context for.
pub fn transcript_surface() -> &'static JsonlTail {
    super::def()
        .surfaces
        .iter()
        .find_map(|surface| match surface {
            SurfaceSpec::JsonlTail(tail) => Some(tail),
            SurfaceSpec::Otlp(_) | SurfaceSpec::Hook(_) => None,
        })
        .expect("a transcript surface")
}

/// A transcript line as the agent forwards it: read from byte `offset` of its file, stamped with
/// the file's `context` after the agent updated it from this line, and carrying that context's
/// version.
pub fn transcript_record(line: &str, offset: u64, context: &FileContext) -> RawRecord {
    let mut record = log_record(
        crate::TRANSCRIPT,
        line,
        &[(envelope::OFFSET, &offset.to_string())],
        DateTime::UNIX_EPOCH,
    );
    record.resource = context
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_owned()))
        .collect();
    record.harness_version = context.harness_version().cloned();
    record
}

/// A log record on `stream` with `body`, `attributes` and `timestamp`, from [`VERSION`], in one
/// synthetic tenant and with no resource.
pub fn log_record(
    stream: &str,
    body: &str,
    attributes: &[(&str, &str)],
    timestamp: DateTime<Utc>,
) -> RawRecord {
    RawRecord {
        block: 1,
        offset: 0,
        tenant_id: "0b1d6f5e-3c2a-4f7b-9e8d-1a2b3c4d5e6f"
            .parse()
            .expect("a valid tenant"),
        stream: stream.parse().expect("a valid stream"),
        resource: BTreeMap::new(),
        host: None,
        harness_version: Some(VERSION.parse().expect("a valid version")),
        signal: RawSignal::Log(RawLog {
            timestamp,
            event_name: String::new(),
            body: body.to_owned(),
            attributes: attributes
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            trace_id: None,
            span_id: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn parsed(file: &TranscriptFile) -> Vec<Value> {
        file.lines
            .iter()
            .map(|line| serde_json::from_str(line).expect("JSON"))
            .collect()
    }

    /// Claude Code 2.1.312 and 2.1.325 stamp a queued prompt's `reminderId` only on a forwarded
    /// turn or a prompt from a peer or a coordinator, and a task's `usage` only on a task
    /// notification; the fixture holds each, so their declarations stay read.
    #[test]
    fn a_queued_prompt_carries_only_the_fields_its_sender_gets() {
        let queued: Vec<_> = parsed(&Fixture::new().main)
            .into_iter()
            .map(|line| line["attachment"].clone())
            .filter(|attachment| attachment["type"] == "queued_command")
            .collect();
        let stamped: Vec<_> = queued
            .iter()
            .filter(|attachment| attachment.get("reminderId").is_some())
            .collect();
        let with_usage: Vec<_> = queued
            .iter()
            .filter(|attachment| attachment.get("usage").is_some())
            .collect();
        assert!(!stamped.is_empty() && !with_usage.is_empty());
        for attachment in stamped {
            assert!(
                attachment.get("forwardedIntent").is_some()
                    || matches!(
                        attachment["origin"]["kind"].as_str(),
                        Some("peer" | "coordinator")
                    ),
                "{attachment}"
            );
        }
        for attachment in with_usage {
            assert_eq!(
                attachment["commandMode"], "task-notification",
                "{attachment}"
            );
        }
    }

    #[test]
    fn the_totals_count_each_calls_final_line_once() {
        let fixture = Fixture::new();
        assert_eq!(fixture.totals(), counted(10, 440, 13_000, 300, 9_450));
        // Each call's last line carries its final usage; earlier lines of it carry less output.
        let lines = fixture
            .transcripts()
            .into_iter()
            .flat_map(|file| &file.lines);
        let finals: BTreeSet<(String, Option<u64>)> = lines
            .filter_map(|line| {
                let line: Value = serde_json::from_str(line).expect("JSON");
                let output = line["message"]["usage"]["output_tokens"].as_u64()?;
                (output > 1).then(|| {
                    (
                        line["requestId"].as_str().expect("a request id").to_owned(),
                        Some(output),
                    )
                })
            })
            .collect();
        let expected: BTreeSet<(String, Option<u64>)> = fixture
            .calls
            .iter()
            .map(|call| (call.request_id.to_string(), call.tokens.output))
            .collect();
        assert_eq!(finals, expected);
    }

    #[test]
    fn every_uuid_reference_names_a_line_of_its_own_file() {
        let fixture = Fixture::new();
        let main = parsed(&fixture.main);
        for file in fixture.transcripts() {
            let lines = parsed(file);
            let is_fork = file == &fixture.fork;
            let own: BTreeSet<&str> = lines
                .iter()
                .filter_map(|line| line["uuid"].as_str())
                .collect();
            // A fork's copy keeps its line's other references, which can name lines it didn't
            // copy; its parent is always a line of its own file.
            let copied_from = if is_fork { &main[..] } else { &[] };
            let referable: BTreeSet<&str> = copied_from
                .iter()
                .filter_map(|line| line["uuid"].as_str())
                .chain(own.iter().copied())
                .collect();
            for line in &lines {
                if let Some(parent) = line["parentUuid"].as_str() {
                    assert!(
                        own.contains(parent),
                        "parentUuid {parent} in {}",
                        file.path.display()
                    );
                }
                for key in [
                    "sourceToolAssistantUUID",
                    "logicalParentUuid",
                    "leafUuid",
                    "parentLastUuid",
                    "messageId",
                ] {
                    if let Some(reference) = line[key].as_str() {
                        assert!(
                            referable.contains(reference),
                            "{key} {reference} in {}",
                            file.path.display()
                        );
                    }
                }
            }

            // A fork's copies are chained in file order, the first from no parent.
            if is_fork {
                let parents: Vec<&Value> = lines.iter().map(|line| &line["parentUuid"]).collect();
                let previous: Vec<&Value> = std::iter::once(&Value::Null)
                    .chain(lines.iter().map(|line| &line["uuid"]))
                    .take(lines.len())
                    .collect();
                assert_eq!(parents, previous);
            }

            // A tool result names the line holding its tool use.
            for line in &lines {
                let Some(source) = line["sourceToolAssistantUUID"].as_str() else {
                    continue;
                };
                let source = lines
                    .iter()
                    .find(|candidate| candidate["uuid"] == source)
                    .expect("the source line");
                assert_eq!(
                    source["message"]["content"][0]["id"],
                    line["message"]["content"][0]["tool_use_id"]
                );
            }
        }
    }

    #[test]
    fn the_clocks_run_forward_and_agree_across_surfaces() {
        let fixture = Fixture::new();
        let (main, subagent) = (&fixture.main, &fixture.subagent);
        let times = |lines: &[Value]| -> Vec<String> {
            lines
                .iter()
                .filter_map(|line| line["timestamp"].as_str())
                .map(str::to_owned)
                .collect()
        };
        let (main_lines, subagent_lines) = (parsed(main), parsed(subagent));
        for (file, lines) in [(main, &main_lines), (subagent, &subagent_lines)] {
            let file_times = times(lines);
            assert!(
                file_times.is_sorted(),
                "{}: {file_times:?}",
                file.path.display()
            );
        }

        // The subagent runs between the call that starts it and that call's result.
        let at = |predicate: &dyn Fn(&Value) -> bool| -> String {
            let line = main_lines
                .iter()
                .find(|line| predicate(line))
                .expect("the line");
            line["timestamp"].as_str().expect("a time").to_owned()
        };
        let started = at(&|line| line["message"]["content"][0]["name"] == "Task");
        let returned = at(&|line| line["sourceToolAssistantUUID"].is_string());
        let subagent_times = times(&subagent_lines);
        assert!(
            subagent_times.first() > Some(&started),
            "{subagent_times:?}"
        );
        assert!(
            subagent_times.last() < Some(&returned),
            "{subagent_times:?}"
        );

        // Each OTLP event is stamped with its call's final line's time.
        let records = fixture.otlp_logs["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
            .as_array()
            .expect("log records");
        let all_lines: Vec<&Value> = main_lines.iter().chain(&subagent_lines).collect();
        for (call, record) in fixture.calls.iter().zip(records) {
            let final_line = all_lines
                .iter()
                .rfind(|line| line["requestId"] == call.request_id.as_str())
                .expect("the call's final line");
            let line_ns =
                DateTime::parse_from_rfc3339(final_line["timestamp"].as_str().expect("a time"))
                    .expect("RFC 3339")
                    .timestamp_nanos_opt()
                    .expect("in range");
            assert_eq!(
                record["timeUnixNano"],
                line_ns.to_string(),
                "{}",
                call.request_id
            );
        }
    }

    /// The committed fixture files: the config folder, `otlp-logs.json` and `hooks/`.
    fn committed() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    fn write_all(dir: &Path) {
        let fixture = Fixture::new();
        fixture.write(&dir.join("config")).expect("writes");
        fixture.write_payloads(dir).expect("writes");
    }

    /// Every file under `dir`, relative to it, with its bytes, in path order.
    fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files = Vec::new();
        let mut folders = vec![dir.to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).expect("reads") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let bytes = std::fs::read(&path).expect("reads");
                    files.push((path.strip_prefix(dir).expect("under dir").to_owned(), bytes));
                }
            }
        }
        files.sort();
        files
    }

    #[test]
    fn the_committed_fixture_files_are_the_generators() {
        let generated = tempfile::tempdir().expect("tempdir");
        write_all(generated.path());
        assert!(
            files_under(generated.path()) == files_under(&committed()),
            "tests/fixtures is stale: run `cargo test -p scry-harness-claude-code -- --ignored regenerate`"
        );
    }

    #[test]
    #[ignore = "rewrites the committed fixture files"]
    fn regenerate_the_committed_fixture_files() {
        write_all(&committed());
    }
}
