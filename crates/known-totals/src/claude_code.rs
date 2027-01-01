//! Claude Code's transcripts, with the fields 2.1.358 writes on each line.

use std::path::Path;

use serde_json::{Value, json};

use crate::{
    Call, DAY_MS, HOUR_MS, History, Model, Random, Request, Tokens, Trouble, Written,
    absurd_counts, decimal, timestamp, whole,
};

const PROJECT: &str = "projects/-work-demo";
/// The release whose lines hold a reply's final counts only once it has ended.
const PLACEHOLDER_VERSION: &str = "2.1.296";
const VERSION: &str = "2.1.346";
const NEWER_VERSION: &str = "2.1.358";

/// Stands for half an emoji until a line is written, since a Rust string can't hold one.
const HALF_EMOJI: &str = "<half-an-emoji>";

pub(crate) fn write(history: &mut History, random: &mut Random, troubles: &[Trouble]) {
    let has = |trouble| troubles.contains(&trouble);
    let start_ms = random.start_ms();
    let version = if has(Trouble::PlaceholderOutput) {
        PLACEHOLDER_VERSION
    } else {
        VERSION
    };
    let mut session = Transcript::new(random, version, start_ms);
    if has(Trouble::ClockStepInHeadlessRun) {
        session.queue_prompt();
        session.clock_ms -= 2 * HOUR_MS;
    }
    if has(Trouble::InteractiveForkWithoutRequester) {
        session.bookkeeping("last-prompt", json!({"lastPrompt": "Rename the helper."}));
    }
    let written = if has(Trouble::DecimalCounts) {
        decimal
    } else {
        whole
    };
    session.turn(random, Model::Opus, written);

    // The subagent works inside the turn that started it, in a file under its session's folder.
    let subagent = has(Trouble::Subagent).then(|| {
        let mut subagent = session.subagent(random);
        subagent.turn(random, Model::Haiku, written);
        session.clock_ms = subagent.clock_ms;
        subagent
    });
    let forking_subagent = has(Trouble::ForkedSubagent).then(|| {
        let mut subagent = session.subagent(random);
        subagent.turn(random, Model::Haiku, written);
        let (mut fork, tool) = subagent.fork_itself(random, written);
        fork.turn(random, Model::Haiku, written);
        subagent.clock_ms = fork.clock_ms;
        subagent.tool_result(random, &tool);
        session.clock_ms = subagent.clock_ms;
        [subagent, fork]
    });
    if has(Trouble::ClockStep) {
        session.clock_ms -= 2 * HOUR_MS;
        session.turn(random, Model::Opus, written);
    }
    if has(Trouble::ModelChange) {
        session.turn(random, Model::Haiku, written);
    }
    if has(Trouble::Advisor) {
        let reply = Reply::advised(random, Model::Haiku, Model::Opus);
        session.reply(random, &reply, written, None);
    }
    if has(Trouble::InterruptedReply) {
        session.interrupted_reply(random);
    }
    if has(Trouble::AbsurdCounts) {
        session.absurd_replies(random);
    }
    if has(Trouble::MissingRequestId) {
        session.reply_without_request_id(random);
    }
    if has(Trouble::Resume) {
        session.clock_ms += DAY_MS;
        session.version = NEWER_VERSION;
        session.turn(random, Model::Opus, written);
    }
    if has(Trouble::HalfAnEmoji) {
        session.one_line_reply(random, written);
        session.end_text_in_half_an_emoji();
    }

    // A fork copies the conversation so far, then goes on alone.
    let fork = has(Trouble::Fork).then(|| session.fork(random));
    let headless_fork = has(Trouble::HeadlessFork).then(|| session.headless_fork(random));
    let unmarked_fork = has(Trouble::UnmarkedFork).then(|| {
        let mut fork = session.headless_fork(random);
        fork.lines.remove(0);
        fork
    });
    let interactive =
        has(Trouble::InteractiveForkWithoutRequester).then(|| session.interactive_fork(random));
    let mut forks = [fork, headless_fork, unmarked_fork, interactive];
    for fork in forks.iter_mut().flatten() {
        fork.turn(random, Model::Opus, written);
    }

    if has(Trouble::MissingFinalNewline) {
        session.one_line_reply(random, written);
        session.is_cut = true;
    }
    if has(Trouble::CutLastLine) {
        session.cut_reply(random);
    }
    let subagents = subagent
        .into_iter()
        .chain(forking_subagent.into_iter().flatten());
    for transcript in std::iter::once(session)
        .chain(subagents)
        .chain(forks.into_iter().flatten())
    {
        transcript.finish(history);
    }
}

/// One session's or subagent's file while it grows.
struct Transcript {
    session: String,
    /// The subagent the file belongs to, whose lines name it beside the session that started it.
    agent: Option<String>,
    version: &'static str,
    clock_ms: i64,
    /// The last conversation line's `uuid`, which the next one names as its parent.
    parent: Value,
    prompt: String,
    lines: Vec<Value>,
    calls: Vec<Call>,
    /// The bytes of a line that was never finished.
    unfinished: Option<Vec<u8>>,
    /// Whether the file ends without a newline.
    is_cut: bool,
}

impl Transcript {
    fn new(random: &mut Random, version: &'static str, clock_ms: i64) -> Self {
        let session = random.uuid(clock_ms);
        let mut transcript = Self {
            session,
            agent: None,
            version,
            clock_ms,
            parent: Value::Null,
            prompt: String::new(),
            lines: Vec::new(),
            calls: Vec::new(),
            unfinished: None,
            is_cut: false,
        };
        transcript.bookkeeping("mode", json!({ "mode": "default" }));
        transcript
    }

    /// The empty file of a subagent this one starts now.
    fn subagent(&self, random: &mut Random) -> Self {
        self.beside(Some(format!("a{:016x}", random.next())))
    }

    /// An empty file whose clock and version are this one's: its session's subagent `agent`'s.
    fn beside(&self, agent: Option<String>) -> Self {
        Self {
            session: self.session.clone(),
            agent,
            version: self.version,
            clock_ms: self.clock_ms,
            parent: Value::Null,
            prompt: self.prompt.clone(),
            lines: Vec::new(),
            calls: Vec::new(),
            unfinished: None,
            is_cut: false,
        }
    }

    /// A line of a type that carries only its session and its own `fields`.
    fn bookkeeping(&mut self, kind: &str, fields: Value) {
        let line = json!({ "type": kind, "sessionId": self.session });
        self.lines.push(merged(line, fields));
    }

    /// The line a headless run opens its file with: the prompt it was given.
    fn queue_prompt(&mut self) {
        let fields = json!({
            "operation": "enqueue", "timestamp": timestamp(self.clock_ms), "content": "Go on.",
        });
        self.bookkeeping("queue-operation", fields);
    }

    /// A conversation line, a few seconds after the one before it.
    fn conversation(&mut self, random: &mut Random, kind: &str, fields: Value) {
        self.clock_ms += random.pause_ms();
        let uuid = random.uuid(self.clock_ms);
        let mut line = json!({
            "parentUuid": self.parent,
            "isSidechain": self.agent.is_some(),
            "userType": "external",
            "cwd": "/work/demo",
            "sessionId": self.session,
            "version": self.version,
            "gitBranch": "main",
            "entrypoint": "cli",
            "type": kind,
            "uuid": uuid,
            "timestamp": timestamp(self.clock_ms),
        });
        if let Some(agent) = &self.agent {
            line["agentId"] = json!(agent);
        }
        self.parent = json!(uuid);
        self.lines.push(merged(line, fields));
    }

    /// A prompt and one to three replies, each but the last asking for a tool whose result follows.
    fn turn(&mut self, random: &mut Random, model: Model, written: Written) {
        self.prompt = random.uuid(self.clock_ms);
        let prompt = json!({
            "promptId": self.prompt,
            "turnOrigin": "human",
            "promptSource": "typed",
            "permissionMode": "default",
            "message": { "role": "user", "content": "Rename the helper. \u{1f980}" },
        });
        self.conversation(random, "user", prompt);
        let replies = random.within(1..4);
        for reply in 1..=replies {
            let call = Reply::new(random, model);
            let tool = (reply < replies).then(|| format!("toolu_{:020x}", random.next()));
            self.reply(random, &call, written, tool.as_deref());
            if let Some(tool) = tool {
                self.tool_result(random, &tool);
            }
        }
    }

    fn tool_result(&mut self, random: &mut Random, tool: &str) {
        let result = json!({
            "promptId": self.prompt,
            "message": { "role": "user", "content": [{
                "type": "tool_result", "tool_use_id": tool, "content": "lib.rs",
            }] },
            "toolUseResult": { "stdout": "lib.rs", "stderr": "", "interrupted": false },
        });
        self.conversation(random, "user", result);
    }

    /// One reply: a line per content block, each with the reply's ids, final counts and stop reason,
    /// or with a placeholder while the reply streamed.
    fn reply(&mut self, random: &mut Random, reply: &Reply, written: Written, tool: Option<&str>) {
        let last = match tool {
            Some(id) => json!({
                "type": "tool_use", "id": id, "name": "Bash", "input": { "command": "ls" },
            }),
            None => json!({ "type": "text", "text": "Renamed." }),
        };
        let blocks = [
            json!({ "type": "thinking", "thinking": "Find it first.", "signature": "c3ludGhldGlj" }),
            json!({ "type": "text", "text": "Looking." }),
        ];
        let stop_reason = if tool.is_some() {
            json!("tool_use")
        } else {
            json!("end_turn")
        };
        let usage = reply.usage(written);
        let streamed = random.index(blocks.len() + 1);
        for block in &blocks[..streamed] {
            let line = if self.version == PLACEHOLDER_VERSION {
                reply.unfinished_line(block, written)
            } else {
                reply.line(block, &stop_reason, &usage)
            };
            self.conversation(random, "assistant", line);
        }
        let line = reply.line(&last, &stop_reason, &usage);
        self.conversation(random, "assistant", line);
        self.count(reply, reply.request.clone());
    }

    /// A reply of one line, which holds its only counts.
    fn one_line_reply(&mut self, random: &mut Random, written: Written) {
        let reply = Reply::new(random, Model::Opus);
        let line = reply.text_line(&reply.usage(written));
        self.conversation(random, "assistant", line);
        self.count(&reply, reply.request.clone());
    }

    /// A reply of one or two lines that was stopped before it ended, and the line that says so.
    fn interrupted_reply(&mut self, random: &mut Random) {
        let mut reply = Reply::new(random, Model::Opus);
        (reply.requests[0].tokens.output, reply.reasoning) = (0, 0);
        let block = json!({ "type": "thinking", "thinking": "Find it first.", "signature": "c3ludGhldGlj" });
        for _ in 0..=random.below(2) {
            self.conversation(random, "assistant", reply.unfinished_line(&block, whole));
        }
        self.count(&reply, reply.request.clone());
        let marker = json!({ "message": {
            "role": "user", "content": [{ "type": "text", "text": "[Request interrupted by user]" }],
        } });
        self.conversation(random, "user", marker);
    }

    /// Counts `reply`, named `id`, which the last line written completes.
    fn count(&mut self, reply: &Reply, id: String) {
        self.calls.push(Call {
            session: self.agent.clone().unwrap_or_else(|| self.session.clone()),
            id,
            file: 0,
            line: self.lines.len(),
            at_ms: self.clock_ms,
            requests: reply.requests.clone(),
            reasoning: reply.reasoning,
        });
    }

    /// One reply for each absurd count, in one of its counts; none of them counts.
    fn absurd_replies(&mut self, random: &mut Random) {
        for absurd in absurd_counts() {
            let reply = Reply::new(random, Model::Opus);
            let mut usage = reply.usage(whole);
            let count =
                ["input_tokens", "cache_read_input_tokens", "output_tokens"][random.index(3)];
            usage[count] = absurd.clone();
            usage["iterations"][0][count] = absurd;
            self.conversation(random, "assistant", reply.text_line(&usage));
        }
    }

    fn reply_without_request_id(&mut self, random: &mut Random) {
        let reply = Reply::new(random, Model::Opus);
        let mut line = reply.text_line(&reply.usage(whole));
        line.as_object_mut()
            .expect("a line is an object")
            .remove("requestId");
        self.conversation(random, "assistant", line);
        self.count(&reply, reply.message.clone());
    }

    /// The first part of a reply's line, which the process ended in the middle of.
    fn cut_reply(&mut self, random: &mut Random) {
        let reply = Reply::new(random, Model::Opus);
        let line = reply.text_line(&reply.usage(whole));
        self.conversation(random, "assistant", line);
        let line = self.lines.pop().expect("just written");
        let mut line = written_line(&line);
        line.truncate(1 + random.index(line.len() - 1));
        self.unfinished = Some(line);
        self.is_cut = true;
    }

    fn end_text_in_half_an_emoji(&mut self) {
        let last = self.lines.last_mut().expect("a reply's line");
        last["message"]["content"][0]["text"] = json!(format!("Renamed {HALF_EMOJI}"));
    }

    /// A fork as `/branch` writes it: copies that keep their uuid and time and name the line they
    /// copy.
    fn fork(&self, random: &mut Random) -> Self {
        let mut fork = self.forked(random);
        for line in self.copied_lines() {
            let from = json!({ "sessionId": self.session, "messageUuid": line["uuid"] });
            let own = json!({ "sessionId": fork.session, "forkedFrom": from });
            fork.lines.push(merged(line.clone(), own));
        }
        fork
    }

    /// A fork as a headless run writes it: its queued prompt first, then copies that don't name the
    /// line they copy, of which a reply names the session that asked for it.
    fn headless_fork(&self, random: &mut Random) -> Self {
        let mut fork = self.forked(random);
        fork.queue_prompt();
        for line in self.copied_lines() {
            let mut own = json!({ "sessionId": fork.session });
            if line["type"] == "assistant" {
                own["requestSessionId"] = json!(self.session);
            }
            fork.lines.push(merged(line.clone(), own));
        }
        fork
    }

    /// Older interactive forks copy replies without the requesting session or the prompt marker.
    fn interactive_fork(&self, random: &mut Random) -> Self {
        let mut fork = self.forked(random);
        for line in self.copied_lines() {
            let own = json!({ "sessionId": fork.session });
            fork.lines.push(merged(line.clone(), own));
        }
        fork
    }

    /// A new session's empty file, an hour after this one's last line.
    fn forked(&self, random: &mut Random) -> Self {
        let clock_ms = self.clock_ms + HOUR_MS;
        Self {
            session: random.uuid(clock_ms),
            clock_ms,
            ..self.beside(None)
        }
    }

    /// A fork of this subagent that it starts with a reply of its own, and the id of that reply's
    /// tool call. The fork's file copies every line before the reply under the fork's own id, then
    /// the reply as one unfinished line, and the line after says that the fork has started.
    fn fork_itself(&mut self, random: &mut Random, written: Written) -> (Self, String) {
        let mut fork = self.subagent(random);
        let own = json!({ "agentId": fork.agent });
        let copies = self.copied_lines().cloned();
        fork.lines = copies.map(|line| merged(line, own.clone())).collect();
        fork.parent = self.parent.clone();

        let reply = Reply::new(random, Model::Haiku);
        let tool = format!("toolu_{:020x}", random.next());
        self.reply(random, &reply, written, Some(&tool));
        let block = json!({
            "type": "tool_use", "id": tool, "name": "Agent",
            "input": { "subagent_type": "fork", "description": "Look", "prompt": "Look too." },
        });
        self.lines.last_mut().expect("a reply's line")["message"]["content"] = json!([block]);
        fork.clock_ms = self.clock_ms;
        fork.conversation(random, "assistant", reply.unfinished_line(&block, written));
        let started = json!({ "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": tool, "content": [
                { "type": "text", "text": "Fork started — that fork is you." },
            ] },
            { "type": "text", "text": "Look too." },
        ] } });
        fork.conversation(random, "user", started);
        (fork, tool)
    }

    fn copied_lines(&self) -> impl Iterator<Item = &Value> {
        self.lines.iter().filter(|line| line["uuid"].is_string())
    }

    fn finish(self, history: &mut History) {
        let project = Path::new(PROJECT);
        let path = match &self.agent {
            Some(agent) => project
                .join(&self.session)
                .join(format!("subagents/agent-{agent}.jsonl")),
            None => project.join(format!("{}.jsonl", self.session)),
        };
        let lines: Vec<Vec<u8>> = self
            .lines
            .iter()
            .map(written_line)
            .chain(self.unfinished)
            .collect();
        history.push_file(path, &lines, self.is_cut, self.calls);
    }
}

/// `line` as it is written to the file.
fn written_line(line: &Value) -> Vec<u8> {
    let text = line.to_string().replace(HALF_EMOJI, r"\ud83e");
    text.into_bytes()
}

/// `line` with `fields` over any it has.
fn merged(mut line: Value, fields: Value) -> Value {
    if let (Value::Object(line), Value::Object(fields)) = (&mut line, fields) {
        line.extend(fields);
    }
    line
}

/// One reply's ids and final counts.
struct Reply {
    request: String,
    message: String,
    /// Its model's requests, and an advisor's between two of them.
    requests: Vec<Request>,
    reasoning: u64,
}

impl Reply {
    fn new(random: &mut Random, model: Model) -> Self {
        let tokens = random_tokens(random);
        Self {
            request: format!("req_{:020x}", random.next()),
            message: format!("msg_{:020x}", random.next()),
            requests: vec![Request { model, tokens }],
            reasoning: random.below(tokens.output),
        }
    }

    /// A reply of `model` that asked `advisor` and then went on.
    fn advised(random: &mut Random, model: Model, advisor: Model) -> Self {
        let mut reply = Self::new(random, model);
        for model in [advisor, model] {
            let tokens = random_tokens(random);
            reply.requests.push(Request { model, tokens });
        }
        reply
    }

    fn model(&self) -> Model {
        self.requests[0].model
    }

    /// `message.usage` once the reply has ended: what its model's requests add up to, then each
    /// request.
    fn usage(&self, written: Written) -> Value {
        let model = self.model();
        let own = self
            .requests
            .iter()
            .filter(|request| request.model == model);
        let mut sum = counts(&own.map(|request| request.tokens).sum(), written);
        // Claude Code splits only the first request's cache writes here.
        sum["cache_creation"] = counts(&self.requests[0].tokens, written)["cache_creation"].take();
        let requests = self.requests.iter().map(|request| {
            let asked = if request.model == model {
                json!({ "type": "message" })
            } else {
                json!({ "type": "advisor_message", "model": request.model.as_str() })
            };
            merged(counts(&request.tokens, written), asked)
        });
        let rest = json!({
            "output_tokens_details": { "thinking_tokens": written(self.reasoning) },
            "server_tool_use": { "web_search_requests": 0, "web_fetch_requests": 0 },
            "service_tier": "standard",
            "inference_geo": "global",
            "iterations": requests.collect::<Vec<_>>(),
            "speed": "standard",
            "fallback_credit": null,
        });
        merged(sum, rest)
    }

    /// A line written while the reply still streamed, with its first request's input side and a
    /// placeholder for its output.
    fn unfinished_line(&self, block: &Value, written: Written) -> Value {
        let tokens = Tokens {
            output: 8,
            ..self.requests[0].tokens
        };
        let rest = json!({
            "service_tier": "standard", "inference_geo": "global", "speed": "standard",
        });
        let usage = merged(counts(&tokens, written), rest);
        self.line(block, &Value::Null, &usage)
    }

    /// The one line of a reply that is only a text.
    fn text_line(&self, usage: &Value) -> Value {
        let text = json!({ "type": "text", "text": "Renamed." });
        self.line(&text, &json!("end_turn"), usage)
    }

    /// An `assistant` line's own fields, with one content block.
    fn line(&self, block: &Value, stop_reason: &Value, usage: &Value) -> Value {
        json!({
            "requestId": self.request,
            "requestedModel": self.model().as_str(),
            "effort": "high",
            "apiBlockIndex": 0,
            "message": {
                "id": self.message,
                "type": "message",
                "role": "assistant",
                "model": self.model().as_str(),
                "content": [block],
                "container": null,
                "stop_reason": stop_reason,
                "stop_sequence": null,
                "stop_details": null,
                "usage": usage,
            },
        })
    }
}

fn random_tokens(random: &mut Random) -> Tokens {
    Tokens {
        input_uncached: random.within(1..2_000),
        // Most requests stay under the prompt size from which Haiku costs more, and some don't.
        cache_read: if random.below(4) == 0 {
            random.within(100_000..180_000)
        } else {
            random.within(0..60_000)
        },
        cache_write_5m: random.within(0..3_000),
        cache_write_1h: random.within(0..9_000),
        output: random.within(20..4_000),
    }
}

/// `tokens` as a `usage` and each of its requests write them.
fn counts(tokens: &Tokens, written: Written) -> Value {
    let Tokens {
        input_uncached,
        cache_read,
        cache_write_5m,
        cache_write_1h,
        output,
    } = *tokens;
    json!({
        "input_tokens": written(input_uncached),
        "cache_read_input_tokens": written(cache_read),
        "cache_creation_input_tokens": written(cache_write_5m + cache_write_1h),
        "cache_creation": {
            "ephemeral_5m_input_tokens": written(cache_write_5m),
            "ephemeral_1h_input_tokens": written(cache_write_1h),
        },
        "output_tokens": written(output),
    })
}
