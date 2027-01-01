//! Codex's rollouts, as 0.180.0 writes them, and as 0.130.0 did when a reply's usage stood only in
//! the running totals.

use std::ops::AddAssign;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::{
    Call, DAY_MS, HOUR_MS, History, Model, Random, Request, SECOND_MS, Tokens, Trouble, Written,
    absurd_counts, decimal, timestamp, whole,
};

const VERSION: &str = "0.180.0";
/// The release of [`Trouble::OlderRelease`].
const OLDER_VERSION: &str = "0.130.0";

pub(crate) fn write(history: &mut History, random: &mut Random, troubles: &[Trouble]) {
    let has = |trouble| troubles.contains(&trouble);
    let is_current = !has(Trouble::OlderRelease);
    let format = Format {
        version: if is_current { VERSION } else { OLDER_VERSION },
        has_records: is_current && !has(Trouble::MissingUsageRecords),
        // A numbered thread's fork has no copies to tell apart.
        is_numbered: is_current && !has(Trouble::ForkWithoutFirstLine) && random.below(2) == 0,
        written: if has(Trouble::DecimalCounts) {
            decimal
        } else {
            whole
        },
    };
    let start_ms = random.start_ms();
    let mut thread = Rollout::new(random, format, start_ms);
    thread.open(&json!("cli"), json!({}));
    thread.apply_settings();
    thread.turn(random, Model::Sol);

    let subagent = has(Trouble::Subagent).then(|| {
        let mut subagent = thread.subagent(random, Vec::new());
        subagent.turn(random, Model::Terra);
        thread.clock_ms = subagent.clock_ms;
        subagent
    });
    let forked_subagent = has(Trouble::ForkedSubagent).then(|| {
        let mut subagent = thread.subagent(random, thread.inherited_lines());
        subagent.turn(random, Model::Terra);
        thread.clock_ms = subagent.clock_ms;
        subagent
    });
    if has(Trouble::ClockStep) {
        thread.clock_ms -= 2 * HOUR_MS;
        thread.turn(random, Model::Sol);
    }
    if has(Trouble::ModelChange) {
        thread.turn(random, Model::Terra);
    }
    if has(Trouble::AbsurdCounts) {
        thread.absurd_replies(random);
    }
    if has(Trouble::HalfAnEmoji) {
        thread.stop_inside_an_emoji();
    }
    if has(Trouble::Resume) || has(Trouble::HalfAnEmoji) {
        thread.clock_ms += DAY_MS;
        thread.apply_settings();
        thread.turn(random, Model::Sol);
    }
    // A fork is made the next day, when one of the models costs less, so a copy taken for its own
    // shows in the cost; or soon after the clock was set back, when a turn it copies is newer.
    let after_ms = if has(Trouble::ClockStep) {
        HOUR_MS
    } else {
        DAY_MS
    };
    let fork = has(Trouble::Fork).then(|| {
        let mut fork = thread.fork(random, after_ms);
        fork.apply_settings();
        fork.turn(random, Model::Sol);
        fork
    });
    let unmarked_fork = has(Trouble::UnmarkedFork).then(|| {
        let mut fork = thread.fork(random, after_ms);
        // It has no settings, and its first turn no start.
        let turn_start = fork.lines.len();
        fork.turn(random, Model::Sol);
        fork.lose(turn_start);
        fork
    });
    let nameless_fork = has(Trouble::ForkWithoutFirstLine).then(|| {
        let mut fork = thread.fork(random, after_ms);
        fork.apply_settings();
        fork.turn(random, Model::Sol);
        fork.lose(0);
        fork
    });

    if has(Trouble::CutLastLine) {
        thread.cut_reply(random);
    }
    if has(Trouble::MissingFinalNewline) {
        thread.end_at_the_last_reply();
    }
    let forks = [fork, unmarked_fork, nameless_fork];
    for rollout in [Some(thread), subagent, forked_subagent]
        .into_iter()
        .chain(forks)
        .flatten()
    {
        rollout.finish(history);
    }
}

/// How a history's rollouts are written.
#[derive(Clone, Copy)]
struct Format {
    version: &'static str,
    /// Whether each reply has a `token_usage_record` before the running total after it.
    has_records: bool,
    /// Whether the threads number their lines. Codex calls them paginated, and a fork of one that
    /// does copies nothing.
    is_numbered: bool,
    written: Written,
}

impl Format {
    /// Whether it gives its items ids and writes a thread's settings.
    fn is_current(self) -> bool {
        self.version == VERSION
    }
}

/// Codex's own counts, whose input holds the cached tokens and whose output holds the reasoning.
#[derive(Clone, Copy, Default)]
struct Usage {
    input: u64,
    cached: u64,
    cache_write: u64,
    output: u64,
    reasoning: u64,
}

impl AddAssign for Usage {
    fn add_assign(&mut self, other: Self) {
        self.input += other.input;
        self.cached += other.cached;
        self.cache_write += other.cache_write;
        self.output += other.output;
        self.reasoning += other.reasoning;
    }
}

impl Usage {
    fn new(random: &mut Random) -> Self {
        let (cached, cache_write) = (random.within(0..120_000), random.within(0..9_000));
        let output = random.within(20..4_000);
        Self {
            input: cached + cache_write + random.within(1..2_000),
            cached,
            cache_write,
            output,
            reasoning: random.below(output),
        }
    }

    fn tokens(self) -> Tokens {
        Tokens {
            input_uncached: self.input - self.cached - self.cache_write,
            cache_read: self.cached,
            cache_write_5m: self.cache_write,
            cache_write_1h: 0,
            output: self.output,
        }
    }

    fn json(self, written: Written) -> Value {
        json!({
            "input_tokens": written(self.input),
            "cached_input_tokens": written(self.cached),
            "cache_write_input_tokens": written(self.cache_write),
            "output_tokens": written(self.output),
            "reasoning_output_tokens": written(self.reasoning),
            "total_tokens": written(self.input + self.output),
        })
    }
}

/// One rollout line before it is numbered.
#[derive(Clone)]
struct Line {
    at_ms: i64,
    kind: &'static str,
    payload: Value,
}

/// One thread's file while it grows.
struct Rollout {
    id: String,
    /// The thread at the root of its session tree.
    root: String,
    format: Format,
    clock_ms: i64,
    /// The first line's number, where lines are numbered.
    first_ordinal: usize,
    lines: Vec<Line>,
    calls: Vec<Call>,
    /// The thread's running total.
    total: Usage,
    /// The last reply's usage, which a running total repeats.
    last: Usage,
    /// The index of the line that stops inside an emoji, which the next one follows on the same
    /// line.
    torn: Option<usize>,
    /// Whether the file's last line is the first part of a line that was never finished.
    is_unfinished: bool,
    /// Whether the file ends without a newline.
    is_cut: bool,
}

impl Rollout {
    fn new(random: &mut Random, format: Format, clock_ms: i64) -> Self {
        let id = random.uuid(clock_ms);
        Self {
            root: id.clone(),
            id,
            format,
            clock_ms,
            first_ordinal: 0,
            lines: Vec::new(),
            calls: Vec::new(),
            total: Usage::default(),
            last: Usage::default(),
            torn: None,
            is_unfinished: false,
            is_cut: false,
        }
    }

    fn line(&mut self, kind: &'static str, payload: Value) {
        self.lines.push(Line {
            at_ms: self.clock_ms,
            kind,
            payload,
        });
    }

    fn event(&mut self, payload: Value) {
        self.line("event_msg", payload);
    }

    /// A response item, with the id a current release gives it.
    fn item(&mut self, random: &mut Random, mut payload: Value) {
        if self.format.is_current() {
            payload["id"] = json!(format!("item_{:020x}", random.next()));
        }
        self.line("response_item", payload);
    }

    /// The thread's first line, started from `source`, with `fields` beside the ones every thread
    /// has.
    fn open(&mut self, source: &Value, fields: Value) {
        let mut meta = json!({
            "id": self.id,
            "timestamp": timestamp(self.clock_ms),
            "cwd": "/work/demo",
            "originator": "codex-tui",
            "cli_version": self.format.version,
            "source": source,
            "model_provider": "openai",
        });
        if self.format.is_current() {
            meta["session_id"] = json!(self.root);
            meta["history_mode"] = json!(if self.format.is_numbered {
                "paginated"
            } else {
                "legacy"
            });
        }
        if let (Value::Object(meta), Value::Object(fields)) = (&mut meta, fields) {
            meta.extend(fields);
        }
        self.line("session_meta", meta);
    }

    /// The thread's settings, which a current release writes when a thread starts, forks or
    /// resumes.
    fn apply_settings(&mut self) {
        if self.format.is_current() {
            let settings = json!({
                "type": "thread_settings_applied",
                "thread_id": self.id,
                "thread_settings": {
                    "model": Model::Sol.as_str(), "model_provider_id": "openai",
                    "approval_policy": "never", "approvals_reviewer": "user", "cwd": "/work/demo",
                },
            });
            self.event(settings);
        }
    }

    /// A prompt and one to three replies, each but the last asking for a tool whose output follows.
    fn turn(&mut self, random: &mut Random, model: Model) {
        self.clock_ms += random.pause_ms();
        let turn = random.uuid(self.clock_ms);
        self.event(json!({
            "type": "task_started", "turn_id": turn, "root_turn_id": turn,
            "started_at": self.clock_ms / SECOND_MS, "model_context_window": 272_000,
            "collaboration_mode_kind": "default",
        }));
        self.line(
            "turn_context",
            json!({
                "turn_id": turn, "root_turn_id": turn, "cwd": "/work/demo",
                "model": model.as_str(), "approval_policy": "never",
                "sandbox_policy": { "type": "read-only" }, "effort": "low", "summary": "auto",
            }),
        );
        self.item(
            random,
            json!({
                "type": "message", "role": "user",
                "content": [{ "type": "input_text", "text": "Rename the helper. \u{1f980}" }],
            }),
        );

        // A new rate limit repeats the running total before the turn's first reply adds to it.
        if self.total.input > 0 {
            self.token_count(self.last);
        }
        let mut turn_total = Usage::default();
        let replies = random.within(1..4);
        for reply in 1..=replies {
            self.clock_ms += random.pause_ms();
            self.item(
                random,
                json!({
                    "type": "reasoning", "encrypted_content": "c3ludGhldGlj",
                    "summary": [{ "type": "summary_text", "text": "Find it first." }],
                }),
            );
            let tool = (reply < replies).then(|| format!("call_{:020x}", random.next()));
            let answer = match &tool {
                Some(id) => json!({
                    "type": "function_call", "name": "exec_command", "call_id": id,
                    "arguments": "{\"cmd\":\"ls\"}",
                }),
                None => json!({
                    "type": "message", "role": "assistant",
                    "content": [{ "type": "output_text", "text": "Renamed." }],
                }),
            };
            self.item(random, answer);
            let usage = Usage::new(random);
            self.reply(random, &turn, &mut turn_total, usage);
            self.count(model, usage);
            if random.below(2) == 0 {
                self.token_count(usage);
            }
            if let Some(id) = tool {
                let output =
                    json!({ "type": "function_call_output", "call_id": id, "output": "lib.rs" });
                self.item(random, output);
            }
        }
        self.event(json!({
            "type": "task_complete", "turn_id": turn, "root_turn_id": turn,
            "completed_at": self.clock_ms / SECOND_MS, "time_to_first_token_ms": 400,
            "last_agent_message": "Renamed.",
        }));
    }

    /// The lines that hold one reply's `usage`.
    fn reply(&mut self, random: &mut Random, turn: &str, turn_total: &mut Usage, usage: Usage) {
        self.total += usage;
        *turn_total += usage;
        self.last = usage;
        if self.format.has_records {
            self.line(
                "token_usage_record",
                json!({
                    "thread_id": self.id, "session_id": self.root,
                    "turn_id": turn, "root_turn_id": turn,
                    "response_id": format!("resp_{:020x}", random.next()),
                    "usage": usage.json(self.format.written),
                    "turn_token_usage": turn_total.json(self.format.written),
                    "thread_token_usage": self.total.json(self.format.written),
                }),
            );
        }
        self.token_count(usage);
    }

    /// The running total, with the `last` reply's usage and the account's rate limit.
    fn token_count(&mut self, last: Usage) {
        let info = json!({
            "total_token_usage": self.total.json(self.format.written),
            "last_token_usage": last.json(self.format.written),
            "model_context_window": 272_000,
        });
        self.event(json!({
            "type": "token_count",
            "info": info,
            "rate_limits": {
                "limit_id": "codex", "limit_name": null,
                "primary": { "used_percent": 2.0, "window_minutes": 300, "resets_at": 1_787_227_200 },
                "secondary": null, "credits": null, "plan_type": "plus",
                "rate_limit_reached_type": null,
            },
        }));
    }

    /// Counts the reply of `usage`, which the last line written completes: its record when the
    /// release writes one, else its running total.
    fn count(&mut self, model: Model, usage: Usage) {
        let (line, id) = if self.format.has_records {
            let record = &self.lines[self.lines.len() - 2].payload;
            let id = record["response_id"].as_str().expect("a record's id");
            (self.lines.len() - 1, id.to_owned())
        } else {
            let total = self.total.input + self.total.output;
            (self.lines.len(), total.to_string())
        };
        self.calls.push(Call {
            session: self.id.clone(),
            id,
            file: 0,
            line,
            at_ms: self.clock_ms,
            requests: vec![Request {
                model,
                tokens: usage.tokens(),
            }],
            reasoning: usage.reasoning,
        });
    }

    /// One reply for each absurd count, in one of its counts; none of them counts, and the running
    /// total, which a reader could take them from, leaves them out.
    fn absurd_replies(&mut self, random: &mut Random) {
        for absurd in absurd_counts() {
            self.clock_ms += random.pause_ms();
            let turn = random.uuid(self.clock_ms);
            let usage = Usage::new(random);
            let (total, last) = (self.total, self.last);
            self.reply(random, &turn, &mut Usage::default(), usage);
            // A later repeat of the total names the reply it ends with.
            (self.total, self.last) = (total, last);
            let count = ["input_tokens", "cached_input_tokens", "output_tokens"][random.index(3)];
            let written = self.lines.len() - 2;
            self.lines[written].payload["usage"][count] = absurd.clone();
            self.lines[written + 1].payload["info"]["last_token_usage"][count] = absurd;
            self.lines[written + 1].payload["info"]["total_token_usage"] =
                total.json(self.format.written);
        }
    }

    /// The first part of a message's line, which the process ended inside an emoji of.
    fn stop_inside_an_emoji(&mut self) {
        self.torn = Some(self.lines.len());
        self.line(
            "response_item",
            json!({
                "type": "message", "role": "assistant", "id": "item_torn",
                "content": [{ "type": "output_text", "text": "Renamed \u{1f980}" }],
            }),
        );
    }

    /// The first part of the line that holds a reply's usage.
    fn cut_reply(&mut self, random: &mut Random) {
        self.clock_ms += random.pause_ms();
        let turn = random.uuid(self.clock_ms);
        let usage = Usage::new(random);
        self.reply(random, &turn, &mut Usage::default(), usage);
        if self.format.has_records {
            self.lines.pop();
        }
        self.is_unfinished = true;
        self.is_cut = true;
    }

    /// Ends the file with the line that completes its last reply, without a newline, as when the
    /// process ended while the next line was due.
    fn end_at_the_last_reply(&mut self) {
        if !self.is_cut {
            let last = self.calls.last().expect("a thread's replies");
            self.lines.truncate(last.line);
            self.is_cut = true;
        }
    }

    /// A subagent this thread starts now, whose file goes on from `copies` of its lines.
    fn subagent(&self, random: &mut Random, copies: Vec<Line>) -> Self {
        let mut subagent = Self::new(random, self.format, self.clock_ms);
        subagent.root.clone_from(&self.root);
        let source = json!({ "subagent": { "thread_spawn": {
            "parent_thread_id": self.id, "depth": 1, "agent_path": "/root/helper",
            "agent_nickname": null, "agent_role": null,
        } } });
        let mut fields = json!({ "parent_thread_id": self.id });
        if !copies.is_empty() {
            fields["forked_from_id"] = json!(self.id);
            if self.format.is_numbered {
                fields["subagent_history_start_ordinal"] = json!(1 + copies.len());
            } else {
                // Codex takes the thread's running total from the copied lines.
                (subagent.total, subagent.last) = (self.total, self.last);
            }
        }
        subagent.open(&source, fields);
        subagent.copy(copies);
        subagent.apply_settings();
        subagent
    }

    /// The lines a subagent that goes on from this thread's conversation copies. None says what one
    /// reply used, and a numbered thread's say nothing of its running total either.
    fn inherited_lines(&self) -> Vec<Line> {
        let is_inherited = |line: &&Line| match line.kind {
            "token_usage_record" => false,
            "turn_context" => self.format.is_current(),
            "event_msg" if self.format.is_numbered => {
                line.payload["type"] != "token_count"
                    && line.payload["type"] != "thread_settings_applied"
            }
            _ => true,
        };
        self.copied_lines().filter(is_inherited).cloned().collect()
    }

    /// A fork made `after_ms` later: its own first line, and a copy of every line of this thread's,
    /// or where it left the thread when that is numbered. Its running total goes on from this
    /// thread's.
    fn fork(&self, random: &mut Random, after_ms: i64) -> Self {
        let mut fork = Self::new(random, self.format, self.clock_ms + after_ms);
        (fork.total, fork.last) = (self.total, self.last);
        let mut fields = json!({ "forked_from_id": self.id });
        if self.format.is_numbered {
            fork.first_ordinal = self.first_ordinal + self.lines.len();
            fields["history_base"] = json!({
                "thread_id": self.id, "end_ordinal_exclusive": fork.first_ordinal,
            });
            fork.open(&json!("cli"), fields);
        } else {
            fork.open(&json!("cli"), fields);
            fork.copy(self.copied_lines().cloned());
        }
        fork
    }

    /// Adds `lines` of another thread, written anew now.
    fn copy(&mut self, lines: impl IntoIterator<Item = Line>) {
        let at_ms = self.clock_ms;
        let copies = lines.into_iter().map(|line| Line { at_ms, ..line });
        self.lines.extend(copies);
    }

    /// Takes out the line at `index`, which comes before every call.
    fn lose(&mut self, index: usize) {
        self.lines.remove(index);
        for call in &mut self.calls {
            call.line -= 1;
        }
    }

    /// The lines a copy can hold: all but a torn one and the one that follows on its line.
    fn copied_lines(&self) -> impl Iterator<Item = &Line> {
        let is_torn = |index| {
            self.torn
                .is_some_and(|torn| (torn..=torn + 1).contains(&index))
        };
        self.lines
            .iter()
            .enumerate()
            .filter(move |(index, _)| !is_torn(*index))
            .map(|(_, line)| line)
    }

    fn finish(mut self, history: &mut History) {
        let started = &self.lines[0];
        let (day, time) = timestamp(started.at_ms).split_once('T').map_or_else(
            || unreachable!("a time has both"),
            |(day, time)| (day.to_owned(), time[..8].replace(':', "-")),
        );
        let path = PathBuf::from("sessions")
            .join(day.replace('-', "/"))
            .join(format!("rollout-{day}T{time}-{}.jsonl", self.id));

        let mut lines: Vec<Vec<u8>> = Vec::with_capacity(self.lines.len());
        for (index, line) in self.lines.iter().enumerate() {
            let ordinal = self.first_ordinal + index;
            let text = written_line(line, self.format.is_numbered.then_some(ordinal));
            match self.torn {
                // The bytes up to the emoji's second, with no newline after them.
                Some(torn) if index == torn => {
                    let emoji = text.find('\u{1f980}').expect("the torn line's emoji");
                    lines.push(text.as_bytes()[..emoji + 2].to_vec());
                }
                Some(torn) if index == torn + 1 => {
                    lines
                        .last_mut()
                        .expect("the torn line")
                        .extend(text.into_bytes());
                }
                _ => lines.push(text.into_bytes()),
            }
        }
        if let Some(torn) = self.torn {
            for call in self.calls.iter_mut().filter(|call| call.line > torn) {
                call.line -= 1;
            }
        }
        if self.is_unfinished {
            let last = lines.last_mut().expect("the unfinished line");
            last.truncate(last.len() * 2 / 3);
        }
        history.push_file(path, &lines, self.is_cut, self.calls);
    }
}

/// `line` with its keys in the order Codex writes them.
fn written_line(line: &Line, ordinal: Option<usize>) -> String {
    let Line {
        at_ms,
        kind,
        payload,
    } = line;
    let ordinal = ordinal.map_or_else(String::new, |ordinal| format!(r#""ordinal":{ordinal},"#));
    format!(
        r#"{{"timestamp":"{}",{ordinal}"type":"{kind}","payload":{payload}}}"#,
        timestamp(*at_ms)
    )
}
