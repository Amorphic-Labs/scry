//! Capture: the harness's declaration, per-file context, native ids, custom sources,
//! detection and telemetry plan.

mod detect;
#[cfg(any(test, feature = "test-util"))]
pub mod fixture;
mod plan;
mod quota;

use std::borrow::Cow;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use scry_pipeline::{
    FileContext, HarnessDef, HookSurface, JsonlTail, NativeIds, OtlpSurface, RawLog, RawRecord,
    RawSignal, RootSpec, Roots, Source, SurfaceSpec, VersionRanges, envelope,
};
use scry_schema::{AttributeKey, ExtId, HarnessKind, HarnessVersion, NativeId, StreamName};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

pub(crate) use detect::detect;
pub(crate) use plan::{
    HOOK_EVENTS, LOG_USER_PROMPTS, is_scry_hook, shell_path, shell_word, telemetry_plan,
};

use crate::normalize::ForkedFrom;
use crate::{HOOK, OTEL, QUOTA, TRANSCRIPT};

/// The `service.name` Claude Code's OTel export carries.
const SERVICE_NAME: &str = "claude-code";

/// The variable that moves Claude Code's whole config folder, `.claude.json` included.
const CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";

/// The newest Claude Code version scry was tested with, which the fixtures name.
const TESTED_VERSION: &str = "2.1.358";

/// The config folder: `CLAUDE_CONFIG_DIR`, else `~/.claude`. Transcripts live under it.
pub(crate) fn config_dir() -> RootSpec {
    RootSpec {
        env: CONFIG_DIR_ENV.into(),
        default: PathBuf::from(".claude"),
    }
}

/// The folder holding `.claude.json`: `CLAUDE_CONFIG_DIR`, else the home folder itself.
pub(crate) fn global_config_dir() -> RootSpec {
    RootSpec {
        env: CONFIG_DIR_ENV.into(),
        default: PathBuf::new(),
    }
}

fn stream(name: &str) -> StreamName {
    name.parse().expect("a valid stream name")
}

static DEF: LazyLock<HarnessDef> = LazyLock::new(|| HarnessDef {
    kind: HarnessKind::ClaudeCode,
    surfaces: Box::new([
        SurfaceSpec::JsonlTail(JsonlTail {
            stream: stream(TRANSCRIPT),
            root: config_dir(),
            pattern: "projects/*/*.jsonl".into(),
        }),
        // Subagent transcripts sit two folders deeper, under their session's folder.
        SurfaceSpec::JsonlTail(JsonlTail {
            stream: stream(TRANSCRIPT),
            root: config_dir(),
            pattern: "projects/*/*/subagents/*.jsonl".into(),
        }),
        // A Workflow run's sit two deeper again, beside the run's `journal.jsonl`, which only
        // repeats their results.
        SurfaceSpec::JsonlTail(JsonlTail {
            stream: stream(TRANSCRIPT),
            root: config_dir(),
            pattern: "projects/*/*/subagents/workflows/*/agent-*.jsonl".into(),
        }),
        SurfaceSpec::Otlp(OtlpSurface {
            stream: stream(OTEL),
            service_names: Box::new([SERVICE_NAME.into()]),
        }),
        SurfaceSpec::Hook(HookSurface {
            stream: stream(HOOK),
        }),
    ]),
    binaries: Box::new(["claude".into()]),
    versions: VersionRanges::single(Box::new([]))
        .tested([TESTED_VERSION.parse().expect("a valid version")]),
});

pub(crate) fn def() -> &'static HarnessDef {
    &DEF
}

/// The file's latest `promptId`, stamped on the line that names it and every later one: the
/// turn of a line that names none. Claude Code writes `promptId` on `user` lines only, so an
/// `assistant` line takes its prompt's id from here.
pub(crate) static PROMPT_ID: LazyLock<AttributeKey> = LazyLock::new(|| {
    "claude-code.prompt_id"
        .parse()
        .expect("a valid attribute key")
});

/// When a headless run first queued its prompt, stamped until the first conversation line written
/// after it ([`HEADLESS_FORK_COPY`]).
static QUEUED_AT: LazyLock<AttributeKey> = LazyLock::new(|| {
    "claude-code.queued_at"
        .parse()
        .expect("a valid attribute key")
});

/// Stamped on the lines a headless fork copied from its original. `claude -p --resume <id>
/// --fork-session`, and the Agent SDK's `forkSession`, copy lines under their own uuids and times
/// with no `forkedFrom` (measured on 2.1.346 and 2.1.358). The run queues its prompt before it
/// writes them, so a conversation line dated before that is a copy, and so is every line up to the
/// first one dated after it. An attachment can't open the copies: a session's own `SessionStart`
/// hooks end before its prompt is queued. A reply of the run's own ends the copies too, since a clock
/// set back after the prompt was queued dates the run's own lines before it: the first that names no
/// requester once one of them named its own ([`NAMES_REQUESTER`]), or in a version that names them
/// ([`LineContext::is_own_answer`]).
pub(crate) static HEADLESS_FORK_COPY: LazyLock<AttributeKey> = LazyLock::new(|| {
    "claude-code.fork_copy"
        .parse()
        .expect("a valid attribute key")
});

/// What [`HEADLESS_FORK_COPY`] says once a copied reply named the session that asked for it. From
/// 2.1.332 every copied reply does and a session's own never do, so a later reply that names none
/// is the fork's own even when a damaged file misstates when its prompt was queued.
const NAMES_REQUESTER: &str = "names_requester";

/// When the first answer a fork copied from another session was written, stamped from that answer on:
/// a running total of the file that started before it goes on from the other session's.
///
/// Only a copy that names the session it was asked in tells, as every one does since 2.1.332.
pub(crate) static COPIED_ANSWER_AT: LazyLock<AttributeKey> = LazyLock::new(|| {
    "claude-code.copied_answer_at"
        .parse()
        .expect("a valid attribute key")
});

/// The first total after a resume can include work done before this file began.
pub(crate) static RESUMED: LazyLock<AttributeKey> =
    LazyLock::new(|| "claude-code.resumed".parse().expect("a valid key"));

/// A text field that is ignored, rather than failing the line, when it doesn't parse as `T`
/// (empty, or of another type): harness records are read leniently.
pub(crate) fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: std::str::FromStr,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value
        .as_ref()
        .and_then(Value::as_str)
        .and_then(|text| text.parse().ok()))
}

/// What a line says about its file's later lines: the `version` that wrote it, which every
/// line Claude Code writes in a session carries (a resumed session's later lines can name a
/// newer one), the `promptId` of its prompt, and whether a headless fork copied it.
#[derive(Deserialize)]
struct LineContext<'a> {
    #[serde(default, deserialize_with = "lenient")]
    uuid: Option<NativeId>,
    #[serde(rename = "forkedFrom", borrow)]
    forked_from: Option<&'a serde_json::value::RawValue>,
    #[serde(default, rename = "apiBlockIndex")]
    block: Option<u32>,
    #[serde(borrow)]
    message: Option<&'a serde_json::value::RawValue>,
    #[serde(default, rename = "type", deserialize_with = "lenient")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    subtype: Option<String>,
    /// As written, which sorts by time: Claude Code writes every one with `toISOString`.
    #[serde(default, deserialize_with = "lenient")]
    timestamp: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    version: Option<HarnessVersion>,
    #[serde(default, rename = "promptId", deserialize_with = "lenient")]
    prompt_id: Option<NativeId>,
    #[serde(default, rename = "requestId", deserialize_with = "lenient")]
    request_id: Option<NativeId>,
    #[serde(default, rename = "requestSessionId", deserialize_with = "lenient")]
    request_session_id: Option<NativeId>,
    #[serde(default, rename = "sessionId", deserialize_with = "lenient")]
    session_id: Option<NativeId>,
}

/// The key chosen for the first block of a reply. Later blocks can omit either id and
/// still carry the final usage.
pub(crate) static REPLY_KEY: LazyLock<AttributeKey> =
    LazyLock::new(|| "claude-code.reply_key".parse().expect("a valid key"));
pub(crate) static MESSAGE_ID: LazyLock<AttributeKey> =
    LazyLock::new(|| "claude-code.message_id".parse().expect("a valid key"));

/// The first block's original line when the reply started without a request id.
pub(crate) static REPLY_LINE: LazyLock<AttributeKey> =
    LazyLock::new(|| "claude-code.reply_line".parse().expect("a valid key"));

/// A gateway may use the same request id for successive, distinct messages.
pub(crate) static REUSED_REQUEST: LazyLock<AttributeKey> =
    LazyLock::new(|| "claude-code.reused_request".parse().expect("a valid key"));

#[derive(Deserialize)]
struct Reply {
    #[serde(default, deserialize_with = "lenient")]
    id: Option<NativeId>,
}

impl LineContext<'_> {
    fn mark_reply(&self, ctx: &mut FileContext) {
        if self.kind.as_deref() == Some("user") {
            ctx.remove(&REPLY_LINE);
        }
        if self.kind.as_deref() != Some("assistant") {
            return;
        }
        let message = self
            .message
            .and_then(|text| serde_json::from_str::<Reply>(text.get()).ok())
            .and_then(|reply| reply.id);
        let previous = ctx.get(&MESSAGE_ID);
        let key = ctx.get(&REPLY_KEY);
        let prior_request = ctx
            .get(&REUSED_REQUEST)
            .or(key.filter(|id| Some(*id) != previous));
        let request = self.request_id.as_ref().map(NativeId::as_str);
        let same = previous
            .zip(message.as_ref())
            .map(|(old, new)| old == new.as_str());
        let continues = match same {
            Some(true) => request
                .zip(prior_request)
                .is_none_or(|(new, old)| new == old),
            Some(false) => false,
            None => self.block.is_some_and(|index| index > 0),
        };
        let new_reply = !continues || key.is_none();
        // Each block has its own uuid. A gateway can reuse the message id
        // on another request, so keep the first line as well as the message.
        let needs_line = request.is_none()
            && (new_reply || (prior_request.is_none() && ctx.get(&REPLY_LINE).is_none()));
        if new_reply {
            let reused = same == Some(false) && request.is_some() && request == prior_request;
            ctx.remove(&REUSED_REQUEST);
            if let Some(request) = request.filter(|_| reused) {
                ctx.set(REUSED_REQUEST.clone(), request.to_owned());
            }
            ctx.remove(&REPLY_KEY);
            ctx.remove(&MESSAGE_ID);
            ctx.remove(&REPLY_LINE);
            let first = self
                .uuid
                .as_ref()
                .filter(|_| self.block.unwrap_or_default() == 0);
            let key = self
                .request_id
                .as_ref()
                .filter(|_| !reused)
                .or(message.as_ref())
                .or(first);
            if let Some(key) = key {
                ctx.set(REPLY_KEY.clone(), key.to_string());
            }
        }
        if needs_line
            && let Some(line) = self
                .forked_from
                .and_then(|raw| serde_json::from_str::<ForkedFrom>(raw.get()).ok())
                .and_then(|source| source.message_uuid)
                .as_ref()
                .or(self.uuid.as_ref())
        {
            ctx.set(REPLY_LINE.clone(), line.to_string());
        }
        if let Some(message) = message {
            ctx.set(MESSAGE_ID.clone(), message.to_string());
        }
    }

    /// Whether it is an answer this session asked for: from 2.1.346 on, the copy of another's names
    /// that session as `requestSessionId`.
    fn is_own_answer(&self) -> bool {
        let names_askers = self.version.as_ref().is_some_and(|version| {
            let parts: Vec<u32> = version
                .as_str()
                .split('.')
                .map_while(|part| part.parse().ok())
                .collect();
            parts.as_slice() >= [2, 1, 346].as_slice()
        });
        names_askers && self.request_id.is_some() && self.request_session_id.is_none()
    }
}

pub(crate) fn file_context(_surface: &JsonlTail, line: &[u8], ctx: &mut FileContext) {
    update_context(line, ctx);
}

pub(crate) fn update_context(line: &[u8], ctx: &mut FileContext) {
    // Two lines that run together can name a field twice. Their other fields still make rows, which
    // would go to the reply before them without a context of their own. A `Value` keeps the last.
    let mut last_named = String::new();
    let line = serde_json::from_slice::<LineContext>(line).or_else(|_| {
        last_named = serde_json::from_slice::<Value>(line)?.to_string();
        serde_json::from_str(&last_named)
    });
    let Ok(line) = line else {
        ctx.remember_time(None, &crate::calls::PRECEDING_TIME);
        return;
    };
    ctx.remember_time(
        line.timestamp.as_deref().and_then(|t| t.parse().ok()),
        &crate::calls::PRECEDING_TIME,
    );
    mark_fork_copy(&line, ctx);
    if line.kind.as_deref() == Some("system") && line.subtype.as_deref() == Some("resume") {
        ctx.set(RESUMED.clone(), "pending".to_owned());
    } else if ctx.get(&RESUMED) == Some("baseline") {
        ctx.remove(&RESUMED);
    } else if line.kind.as_deref() == Some("cost-state") && ctx.get(&RESUMED).is_some() {
        ctx.set(RESUMED.clone(), "baseline".to_owned());
    }
    line.mark_reply(ctx);
    let requester = line.request_session_id.as_ref();
    let session = line.session_id.as_ref();
    if copied_request(line.kind.as_deref(), session, requester, false).is_some()
        && ctx.get(&COPIED_ANSWER_AT).is_none()
        && let Some(timestamp) = &line.timestamp
    {
        ctx.set(COPIED_ANSWER_AT.clone(), timestamp.clone());
    }
    if let Some(version) = line.version
        && ctx.harness_version() != Some(&version)
    {
        ctx.set_harness_version(version);
    }
    if let Some(prompt) = line.prompt_id
        && ctx.get(&PROMPT_ID) != Some(prompt.as_str())
    {
        ctx.set(PROMPT_ID.clone(), prompt.to_string());
    }
}

/// Keeps [`QUEUED_AT`] and [`HEADLESS_FORK_COPY`] for `line`.
fn mark_fork_copy(line: &LineContext<'_>, ctx: &mut FileContext) {
    // A damaged time would sort anywhere.
    let Some(timestamp) = &line.timestamp else {
        return;
    };
    if timestamp.parse::<DateTime<Utc>>().is_err() {
        return;
    }
    match (line.kind.as_deref(), ctx.get(&QUEUED_AT)) {
        // Only a new file's run can fork: a resumed session's file names a version by then.
        (Some("queue-operation"), None) if ctx.harness_version().is_none() => {
            ctx.set(QUEUED_AT.clone(), timestamp.clone());
        }
        (Some(kind @ ("user" | "assistant" | "system")), Some(queued_at)) => {
            let is_reply = kind == "assistant";
            let names_requester = is_reply && line.request_session_id.is_some();
            let did_name = ctx.get(&HEADLESS_FORK_COPY) == Some(NAMES_REQUESTER);
            let is_own_reply = is_reply && did_name && !names_requester || line.is_own_answer();
            if timestamp.as_str() < queued_at && !is_own_reply {
                let value = if did_name || names_requester {
                    NAMES_REQUESTER
                } else {
                    "true"
                };
                ctx.set(HEADLESS_FORK_COPY.clone(), value.to_owned());
            } else {
                ctx.remove(&QUEUED_AT);
                ctx.remove(&HEADLESS_FORK_COPY);
            }
        }
        _ => {}
    }
}

pub(crate) fn ids(raw: &RawRecord) -> NativeIds {
    let stream = raw.stream.as_str();
    match &raw.signal {
        RawSignal::Log(log) if stream == TRANSCRIPT => transcript_ids(log, &raw.resource),
        RawSignal::Log(log) if stream == HOOK => hook_ids(&log.body),
        RawSignal::Log(log) if stream == OTEL => otel_ids(&log.attributes, "agent_id"),
        RawSignal::Span(span) if stream == OTEL => {
            otel_ids(&span.attributes, "gen_ai.conversation.id")
        }
        // A point names only its process's session, which counts a subagent's points too.
        RawSignal::Metric(metric) if stream == OTEL => NativeIds {
            session: metric
                .attributes
                .get("session.id")
                .and_then(|id| id.parse().ok()),
            ..NativeIds::default()
        },
        RawSignal::Log(_) | RawSignal::Span(_) | RawSignal::Metric(_) => NativeIds::default(),
    }
}

/// A text field of `object` as a native id; `None` when missing, empty or not text.
fn id_in(object: &Map<String, Value>, key: &str) -> Option<NativeId> {
    object.get(key)?.as_str()?.parse().ok()
}

/// The subagent a transcript line belongs to, whose own session it is, below the session the
/// line's `sessionId` names: its `agentId`, unless `isSidechain` is `false`. A main session's
/// line can name an agent it started, and a subagent's `api-request` line carries no
/// `isSidechain`.
pub(crate) fn line_agent(
    agent_id: Option<&NativeId>,
    is_sidechain: Option<bool>,
) -> Option<&NativeId> {
    agent_id.filter(|_| is_sidechain != Some(false))
}

/// The id of the Workflow run a transcript line's agent is in, from the folder its file sits in;
/// nothing in the line names it.
pub(crate) fn workflow_run_id(raw: &RawRecord) -> Option<NativeId> {
    let RawSignal::Log(log) = &raw.signal else {
        return None;
    };
    let run = Path::new(log.attributes.get(envelope::FILE)?).parent()?;
    if !run.parent()?.ends_with("subagents/workflows") {
        return None;
    }
    run.file_name()?.to_str()?.parse().ok()
}

/// A transcript line's ids. A subagent's line names its own session as `agentId` and its
/// parent's as `sessionId`, and a line that names neither, such as one cut short, is in the sessions
/// its file names; a line's message is its `uuid`.
fn transcript_ids(
    log: &RawLog,
    resource: &std::collections::BTreeMap<String, String>,
) -> NativeIds {
    let line = serde_json::from_str::<Map<String, Value>>(&log.body).unwrap_or_default();
    let agent = id_in(&line, "agentId");
    let is_sidechain = line.get("isSidechain").and_then(Value::as_bool);
    let session = id_in(&line, "sessionId");
    let (session, parent_session) = if let Some(agent) = line_agent(agent.as_ref(), is_sidechain) {
        (Some(agent.clone()), session)
    } else if session.is_none() {
        let file = log.attributes.get(envelope::FILE);
        file.map_or((None, None), |path| sessions_of(Path::new(path)))
    } else {
        // A session replay reads only records indexed under that session.
        let requester = id_in(&line, "requestSessionId");
        let owner = copied_request(
            line.get("type").and_then(Value::as_str),
            session.as_ref(),
            requester.as_ref(),
            line.get("forkedFrom").is_some_and(Value::is_object)
                || resource.contains_key(HEADLESS_FORK_COPY.as_str()),
        );
        (owner.cloned().or(session), None)
    };
    NativeIds {
        session,
        parent_session,
        turn: line_prompt(id_in(&line, "promptId").as_ref(), resource).map(Cow::into_owned),
        message: id_in(&line, "uuid"),
        call: id_in(&line, "requestId"),
        tool_call: None,
    }
}

/// The owner of an answer copied without a fork marker. Only main-chain assistant lines carry
/// this evidence. The similarly named `session_id` can refer to a session left by `/clear`.
pub(crate) fn copied_request<'a>(
    kind: Option<&str>,
    session: Option<&NativeId>,
    requester: Option<&'a NativeId>,
    is_marked: bool,
) -> Option<&'a NativeId> {
    if kind != Some("assistant") || is_marked {
        return None;
    }
    let session = session?;
    requester.filter(|id| *id != session)
}

/// The session whose transcript `path` is, and a subagent's parent: `<session>.jsonl`, or
/// `agent-<id>.jsonl` somewhere below `<session>/subagents`.
pub(crate) fn sessions_of(path: &Path) -> (Option<NativeId>, Option<NativeId>) {
    let id = |name: Option<&OsStr>| name?.to_str()?.parse().ok();
    let file = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
    let plain = file.strip_suffix(".zst").unwrap_or(file);
    let name = plain.strip_suffix(".jsonl").unwrap_or(plain);
    let Some(agent) = name.strip_prefix("agent-") else {
        return (name.parse().ok(), None);
    };
    let parent = path
        .ancestors()
        .find(|folder| folder.ends_with("subagents"))
        .and_then(Path::parent)
        .and_then(Path::file_name);
    (agent.parse().ok(), id(parent))
}

/// The prompt whose turn a transcript line is in: its own `promptId`, else the file's latest,
/// from the context the agent stamped on the record.
pub(crate) fn line_prompt<'l>(
    own: Option<&'l NativeId>,
    resource: &std::collections::BTreeMap<String, String>,
) -> Option<Cow<'l, NativeId>> {
    own.map(Cow::Borrowed).or_else(|| {
        resource
            .get(PROMPT_ID.as_str())?
            .parse()
            .ok()
            .map(Cow::Owned)
    })
}

/// Whether a forked session copied the transcript line of `raw` from its original's file, whose own
/// line writes its rows: `forked_from` names the original, or the agent marked the line
/// ([`HEADLESS_FORK_COPY`]).
pub(crate) fn is_fork_copy(raw: &RawRecord, forked_from: Option<&ForkedFrom>) -> bool {
    forked_from.is_some_and(ForkedFrom::names_the_original)
        || raw.resource.contains_key(HEADLESS_FORK_COPY.as_str())
}

/// A hook payload's ids. Inside a subagent, `agent_id` names the subagent's session and
/// `session_id` its parent's, as on transcript lines.
pub(crate) fn hook_ids(body: &str) -> NativeIds {
    let payload = serde_json::from_str::<Map<String, Value>>(body).unwrap_or_default();
    let (session, parent_session) = match id_in(&payload, "agent_id") {
        Some(agent) => (Some(agent), id_in(&payload, "session_id")),
        None => (id_in(&payload, "session_id"), None),
    };
    NativeIds {
        session,
        parent_session,
        turn: id_in(&payload, "prompt_id"),
        message: None,
        call: None,
        tool_call: id_in(&payload, "tool_use_id"),
    }
}

/// An OTel log event's or span's ids, from its attributes. Inside a subagent, `agent_attribute`
/// names the subagent's session and `session.id` its parent's, as on transcript lines: an event's
/// `agent_id`, which the main session's events lack, and a span's `gen_ai.conversation.id`, which
/// names the main session there and a teammate's span lacks (Claude Code 2.1.312).
fn otel_ids(
    attributes: &std::collections::BTreeMap<String, String>,
    agent_attribute: &str,
) -> NativeIds {
    let id = |key: &str| attributes.get(key)?.parse::<NativeId>().ok();
    let root = id("session.id");
    let agent = id(agent_attribute).filter(|agent| root.as_ref() != Some(agent));
    let (session, parent_session) = match agent {
        Some(agent) => (Some(agent), root),
        None => (root, None),
    };
    NativeIds {
        session,
        parent_session,
        turn: id("prompt.id"),
        message: id("message.uuid"),
        call: id("request_id"),
        tool_call: id("tool_use_id"),
    }
}

/// The quota source, which reads what Claude Code caches and, only when `can_check_quota`, starts
/// `claude` to refresh it.
pub(crate) fn sources(roots: &Roots, can_check_quota: bool) -> Vec<Box<dyn Source>> {
    let QuotaFiles {
        cache,
        moved_config,
    } = QuotaFiles::new(roots);
    vec![Box::new(quota::UsageCacheSource::new(
        stream(QUOTA),
        cache,
        can_check_quota.then(|| quota::UsageRequest::new(usage_binary(), moved_config)),
    ))]
}

/// The binary the usage request starts, by name, so the agent's `PATH` finds it: the def's
/// first.
fn usage_binary() -> PathBuf {
    let name = def().binaries.first().expect("the def names a binary");
    PathBuf::from(&**name)
}

/// Where the quota source reads, on one site.
#[derive(Debug, PartialEq, Eq)]
struct QuotaFiles {
    /// `.claude.json`.
    cache: PathBuf,
    /// The config folder, when the site moved it (`CLAUDE_CONFIG_DIR` or a worktree), for the
    /// usage request to name, so it never reads the default login's.
    moved_config: Option<PathBuf>,
}

impl QuotaFiles {
    fn new(roots: &Roots) -> Self {
        let owner = ExtId::from(&HarnessKind::ClaudeCode);
        let config = roots.resolve(&owner, &config_dir());
        let global = roots.resolve(&owner, &global_config_dir());
        // The two resolve alike only when the site moved the folder.
        Self {
            cache: global.join(".claude.json"),
            moved_config: (config == global).then_some(config),
        }
    }
}

/// Writes `script` to `path` as an executable file, for the tests' fake binaries.
#[cfg(test)]
fn write_executable(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(path, script).expect("writes");
    let mut permissions = std::fs::metadata(path).expect("exists").permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions).expect("makes it executable");
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use scry_pipeline::RawSpan;

    use super::*;
    use crate::capture::fixture::transcript_surface;
    use crate::normalize::conversation::records::{metric, native};

    #[test]
    fn each_line_naming_a_version_sets_the_files_version() {
        let mut ctx = FileContext::default();
        let mut seen = Vec::new();
        for line in [
            r#"{"type":"queue-operation","sessionId":"s-1"}"#,
            r#"{"type":"user","version":"2.1.296"}"#,
            r#"{"type":"last-prompt"}"#,
            r#"{"type":"assistant","version":"2.1.312"}"#,
            "not json",
            r#"{"type":"user","version":""}"#,
            r#"{"type":"user","version":7}"#,
        ] {
            file_context(transcript_surface(), line.as_bytes(), &mut ctx);
            seen.push(
                ctx.harness_version()
                    .map(HarnessVersion::as_str)
                    .map(str::to_owned),
            );
        }
        let expected = [None, Some("2.1.296"), Some("2.1.296"), Some("2.1.312")]
            .into_iter()
            .chain([Some("2.1.312"); 3])
            .map(|version| version.map(str::to_owned));
        assert_eq!(seen, expected.collect::<Vec<_>>());
    }

    #[test]
    fn a_line_that_names_a_field_twice_is_not_the_reply_before_it() {
        let mut ctx = FileContext::default();
        for line in [
            r#"{"type":"assistant","requestId":"req_1","message":{"id":"msg_1"},"version":"2.1.346"}"#,
            r#"{"type":"assistant","requestId":"req_2","message":{"id":"msg_2"},"version":"2   fc53","version":"2.1.346"}"#,
        ] {
            file_context(transcript_surface(), line.as_bytes(), &mut ctx);
        }
        assert_eq!(ctx.get(&REPLY_KEY), Some("req_2"));
        assert_eq!(ctx.get(&MESSAGE_ID), Some("msg_2"));
    }

    fn log(stream: &str, body: &str, attributes: &[(&str, &str)]) -> RawRecord {
        fixture::log_record(stream, body, attributes, DateTime::UNIX_EPOCH)
    }

    fn span(stream: &str, attributes: &[(&str, &str)]) -> RawRecord {
        let mut span = log(stream, "", &[]);
        span.signal = RawSignal::Span(Box::new(RawSpan {
            start: DateTime::UNIX_EPOCH,
            duration_ns: 1,
            trace_id: "0af7651916cd43dd8448eb211c80319c"
                .parse()
                .expect("a valid trace id"),
            span_id: "b7ad6b7169203331".parse().expect("a valid span id"),
            parent_span_id: None,
            name: "claude_code.llm_request".to_owned(),
            status_code: String::new(),
            attributes: attributes
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            events: Box::new([]),
        }));
        span
    }

    #[test]
    fn a_main_transcript_line_names_its_session_turn_message_and_call() {
        // The message is the line's `uuid`; the API's `message.id` belongs to the call. An
        // assistant line names no `promptId`: its turn is the file's latest prompt.
        let line = r#"{"type":"assistant","uuid":"u-2","sessionId":"s-1","requestId":"req_1","isSidechain":false,"agentId":"a-1","message":{"id":"msg_1"}}"#;
        let mut answer = log(TRANSCRIPT, line, &[]);
        assert_eq!(ids(&answer).turn, None, "before any prompt");
        answer
            .resource
            .insert(PROMPT_ID.to_string(), "p-1".to_owned());
        assert_eq!(
            ids(&answer),
            NativeIds {
                session: Some(native("s-1")),
                parent_session: None,
                turn: Some(native("p-1")),
                message: Some(native("u-2")),
                call: Some(native("req_1")),
                tool_call: None,
            }
        );
        let prompt = r#"{"type":"user","uuid":"u-1","sessionId":"s-1","promptId":"p-2","message":{"role":"user","content":"Hi."}}"#;
        let mut asked = log(TRANSCRIPT, prompt, &[]);
        asked
            .resource
            .insert(PROMPT_ID.to_string(), "p-1".to_owned());
        let asked = ids(&asked);
        assert_eq!(
            (asked.message, asked.turn),
            (Some(native("u-1")), Some(native("p-2"))),
            "a line's own promptId comes first"
        );
    }

    #[test]
    fn each_line_naming_a_prompt_sets_the_files_prompt_for_the_lines_after_it() {
        let mut ctx = FileContext::default();
        let mut seen = Vec::new();
        for line in [
            r#"{"type":"queue-operation","sessionId":"s-1"}"#,
            r#"{"type":"user","version":"2.1.312","promptId":"p-1"}"#,
            r#"{"type":"assistant","version":"2.1.312"}"#,
            r#"{"type":"user","promptId":7,"version":"2.1.313"}"#,
            r#"{"type":"user","promptId":""}"#,
            r#"{"type":"user","promptId":"p-2"}"#,
        ] {
            file_context(transcript_surface(), line.as_bytes(), &mut ctx);
            seen.push(ctx.get(&PROMPT_ID).map(str::to_owned));
        }
        let expected = [
            None,
            Some("p-1"),
            Some("p-1"),
            Some("p-1"),
            Some("p-1"),
            Some("p-2"),
        ];
        assert_eq!(seen, expected.map(|prompt| prompt.map(str::to_owned)));
        // A `promptId` of another type leaves the line's version readable.
        assert_eq!(
            ctx.harness_version().map(HarnessVersion::as_str),
            Some("2.1.313")
        );
    }

    /// The lines `file_context` marks as a headless fork's copies, by `uuid`. Each is a type, a
    /// uuid and the second it was written at.
    fn marked_copies(lines: &[(&str, &str, u32)]) -> Vec<String> {
        let mut ctx = FileContext::default();
        lines
            .iter()
            .filter_map(|&(kind, uuid, second)| {
                let mut line = serde_json::json!({ "type": kind, "uuid": uuid, "timestamp": format!("2026-12-24T05:27:{second:02}.225Z") });
                if kind != "queue-operation" {
                    line["version"] = "2.1.358".into();
                }
                file_context(transcript_surface(), line.to_string().as_bytes(), &mut ctx);
                ctx.get(&HEADLESS_FORK_COPY).map(|_| uuid.to_owned())
            })
            .collect()
    }

    #[test]
    fn a_headless_forks_copies_are_marked_up_to_its_own_prompt() {
        let copies = marked_copies(&[
            ("queue-operation", "q-1", 40),
            ("queue-operation", "q-2", 41),
            ("system", "c-1", 10),
            ("user", "u-1", 9),
            ("attachment", "a-1", 9),
            ("assistant", "u-2", 12),
            ("user", "u-3", 41),
            ("attachment", "a-2", 39),
            ("assistant", "u-4", 43),
            // The session is resumed, and its file's lines are its own.
            ("queue-operation", "q-3", 50),
            ("user", "u-5", 49),
        ]);
        assert_eq!(copies, ["c-1", "u-1", "a-1", "u-2"]);
    }

    #[test]
    fn a_forks_own_reply_ends_its_copies_when_the_queued_prompts_time_is_damaged() {
        let fork = |queued_at: &str, own: &str| -> Vec<bool> {
            let at = |second: u32| format!("2026-12-24T05:27:{second:02}.225Z");
            let mut ctx = FileContext::default();
            [
                serde_json::json!({ "type": "queue-operation", "timestamp": queued_at }),
                serde_json::json!({ "type": "user", "timestamp": at(1), "version": "2.1.358" }),
                serde_json::json!({ "type": "assistant", "timestamp": at(2), "requestSessionId": "s-1" }),
                serde_json::json!({ "type": "user", "timestamp": at(41) }),
                serde_json::json!({ "type": own, "timestamp": at(42) }),
                serde_json::json!({ "type": "user", "timestamp": at(43) }),
            ]
            .iter()
            .map(|line| {
                file_context(transcript_surface(), line.to_string().as_bytes(), &mut ctx);
                ctx.get(&HEADLESS_FORK_COPY).is_some()
            })
            .collect()
        };
        let too_late = "2026-12-24T09:27:40.225Z";
        assert_eq!(
            fork(too_late, "assistant"),
            [false, true, true, true, false, false]
        );
        // Only a reply tells whose it is.
        assert_eq!(
            fork(too_late, "system"),
            [false, true, true, true, true, true]
        );
        // A time that isn't one dates nothing.
        assert_eq!(fork("2026-12-24T0Q:27:40.225Z", "assistant"), [false; 6]);
    }

    #[test]
    fn a_runs_own_answer_is_no_copy_when_the_clock_was_set_back_after_its_prompt() {
        let mut ctx = FileContext::default();
        let mut is_copy = |line: &str| {
            file_context(transcript_surface(), line.as_bytes(), &mut ctx);
            ctx.get(&HEADLESS_FORK_COPY).is_some()
        };
        is_copy(r#"{"type":"queue-operation","timestamp":"2026-12-24T05:27:40.225Z"}"#);
        let answer = |second: u32, asker: &str| {
            format!(
                r#"{{"type":"assistant","version":"2.1.358","requestId":"req_1","timestamp":"2026-12-24T05:27:{second:02}.225Z"{asker}}}"#
            )
        };
        assert!(is_copy(&answer(10, r#","requestSessionId":"s-0""#)));
        assert!(!is_copy(&answer(11, "")), "the run's own");
        assert!(!is_copy(
            r#"{"type":"user","version":"2.1.358","timestamp":"2026-12-24T05:27:12.225Z"}"#
        ));
    }

    #[test]
    fn a_headless_runs_own_lines_are_marked_as_no_copies() {
        let copies = marked_copies(&[
            ("queue-operation", "q-1", 40),
            // A `SessionStart` hook that ended before the prompt was queued.
            ("attachment", "a-1", 39),
            ("user", "u-1", 40),
            ("assistant", "u-2", 42),
        ]);
        assert!(copies.is_empty(), "{copies:?}");
    }

    #[test]
    fn a_main_session_hook_names_its_session_with_no_parent() {
        let payload = r#"{"hook_event_name":"SessionStart","session_id":"s-1","source":"startup"}"#;
        assert_eq!(
            ids(&log(HOOK, payload, &[])),
            NativeIds {
                session: Some(native("s-1")),
                parent_session: None,
                turn: None,
                message: None,
                call: None,
                tool_call: None,
            }
        );
    }

    #[test]
    fn a_subagent_line_and_hook_name_the_subagent_as_session_under_its_parent() {
        let line = r#"{"type":"user","sessionId":"s-1","agentId":"a-1","isSidechain":true}"#;
        let from_line = ids(&log(TRANSCRIPT, line, &[]));
        assert_eq!(
            (from_line.session, from_line.parent_session),
            (Some(native("a-1")), Some(native("s-1")))
        );
        // A subagent's `api-request` line names its agent and carries no `isSidechain`.
        let attempt = r#"{"type":"api-request","id":"apireq_1","sessionId":"s-1","agentId":"a-1"}"#;
        let from_attempt = ids(&log(TRANSCRIPT, attempt, &[]));
        assert_eq!(
            (from_attempt.session, from_attempt.parent_session),
            (Some(native("a-1")), Some(native("s-1")))
        );

        let payload = r#"{"hook_event_name":"PreToolUse","session_id":"s-1","agent_id":"a-1","prompt_id":"p-1","tool_use_id":"toolu_1"}"#;
        assert_eq!(
            ids(&log(HOOK, payload, &[])),
            NativeIds {
                session: Some(native("a-1")),
                parent_session: Some(native("s-1")),
                turn: Some(native("p-1")),
                message: None,
                call: None,
                tool_call: Some(native("toolu_1")),
            }
        );
    }

    #[test]
    fn a_transcript_lines_agent_id_names_its_session_unless_it_is_no_sidechain() {
        // (`agentId`, `isSidechain`) and the (session, parent) the line names.
        let cases = [
            (Some("a-1"), Some(true), ("a-1", Some("s-1"))),
            (Some("a-1"), None, ("a-1", Some("s-1"))),
            (Some("a-1"), Some(false), ("s-1", None)),
            (None, Some(true), ("s-1", None)),
            (None, None, ("s-1", None)),
        ];
        for (agent, is_sidechain, (session, parent)) in cases {
            let mut line = serde_json::json!({ "type": "assistant", "sessionId": "s-1" });
            if let Some(agent) = agent {
                line["agentId"] = agent.into();
            }
            if let Some(is_sidechain) = is_sidechain {
                line["isSidechain"] = is_sidechain.into();
            }
            let named = ids(&log(TRANSCRIPT, &line.to_string(), &[]));
            assert_eq!(
                (named.session, named.parent_session),
                (Some(native(session)), parent.map(native)),
                "{agent:?} {is_sidechain:?}"
            );
        }
    }

    #[test]
    fn a_line_that_names_no_session_is_in_its_files() {
        let cut = r#"{"type":"assistant","sessionId":"s-1","message":{"role":"assi"#;
        let blob = r#"{"type":"api-request-blob"}"#;
        let named = r#"{"type":"user","sessionId":"s-2"}"#;
        for (body, path, (session, parent)) in [
            (cut, "/h/projects/p/s-1.jsonl", ("s-1", None)),
            (cut, "/h/projects/p/s-1.jsonl.zst", ("s-1", None)),
            (
                cut,
                "/h/projects/p/s-1/subagents/agent-a1.jsonl.zst",
                ("a1", Some("s-1")),
            ),
            (blob, "/h/projects/p/s-1.jsonl", ("s-1", None)),
            (named, "/h/projects/p/s-1.jsonl", ("s-2", None)),
            (
                cut,
                "/h/projects/p/s-1/subagents/agent-a1.jsonl",
                ("a1", Some("s-1")),
            ),
            (
                cut,
                "/h/projects/p/s-1/subagents/workflows/w-1/agent-a1.jsonl",
                ("a1", Some("s-1")),
            ),
        ] {
            let named = ids(&log(TRANSCRIPT, body, &[(envelope::FILE, path)]));
            assert_eq!(
                (named.session, named.parent_session),
                (Some(native(session)), parent.map(native)),
                "{path}: {body}"
            );
        }
    }

    #[test]
    fn otel_ids_come_from_attributes_and_other_streams_carry_none() {
        let attributes = [
            ("session.id", "s-1"),
            ("prompt.id", "p-1"),
            ("message.uuid", "u-1"),
            ("request_id", "req_1"),
            ("tool_use_id", ""),
        ];
        assert_eq!(
            ids(&log(OTEL, "", &attributes)),
            NativeIds {
                session: Some(native("s-1")),
                parent_session: None,
                turn: Some(native("p-1")),
                message: Some(native("u-1")),
                call: Some(native("req_1")),
                tool_call: None,
            }
        );
        let span_attributes = [
            ("session.id", "s-1"),
            ("prompt.id", "p-1"),
            ("request_id", "req_1"),
        ];
        assert_eq!(
            ids(&span(OTEL, &span_attributes)),
            NativeIds {
                session: Some(native("s-1")),
                parent_session: None,
                turn: Some(native("p-1")),
                message: None,
                call: Some(native("req_1")),
                tool_call: None,
            }
        );
        let mut point = metric("tokens", 1.0, &attributes);
        assert_eq!(ids(&point).session, Some(native("s-1")));
        point.stream = stream(QUOTA);
        assert_eq!(ids(&point), NativeIds::default());
        // Only the OTel stream's attributes name ids.
        let body = r#"{"sessionId":"s-1"}"#;
        assert_eq!(ids(&log(QUOTA, body, &attributes)), NativeIds::default());
        assert_eq!(
            ids(&span(TRANSCRIPT, &span_attributes)),
            NativeIds::default()
        );
        assert_eq!(ids(&log(TRANSCRIPT, "not json", &[])), NativeIds::default());
    }

    #[test]
    fn an_otel_record_inside_a_subagent_is_in_the_subagents_session_below_its_root() {
        // (agent attribute, its value, (session, parent session)) per signal: an event names
        // its agent as `agent_id` and a span as `gen_ai.conversation.id`, which on the main
        // session names `session.id` again.
        let cases = [
            (None, (Some("s-1"), None)),
            (Some("a-1"), (Some("a-1"), Some("s-1"))),
            (Some("s-1"), (Some("s-1"), None)),
        ];
        for (signal, agent_attribute, other_attribute) in [
            ("log", "agent_id", "gen_ai.conversation.id"),
            ("span", "gen_ai.conversation.id", "agent_id"),
        ] {
            for (agent, (session, parent)) in cases {
                let mut attributes = vec![("session.id", "s-1"), (other_attribute, "x-1")];
                attributes.extend(agent.map(|agent| (agent_attribute, agent)));
                let named = if signal == "log" {
                    ids(&log(OTEL, "", &attributes))
                } else {
                    ids(&span(OTEL, &attributes))
                };
                assert_eq!(
                    (named.session, named.parent_session),
                    (session.map(native), parent.map(native)),
                    "{signal} {agent:?}"
                );
            }
        }
    }

    #[test]
    fn the_harness_runs_one_quota_source_that_starts_claude_by_name() {
        let roots = Roots::new(PathBuf::from("/srv/person"), |_| None, None);
        let sources = sources(&roots, false);
        let streams: Vec<_> = sources
            .iter()
            .flat_map(|source| source.descriptor().streams.iter())
            .map(StreamName::as_str)
            .collect();
        assert_eq!(streams, [QUOTA]);
        assert_eq!(usage_binary(), PathBuf::from("claude"));
    }

    #[test]
    fn hooks_land_on_the_claude_code_hook_stream() {
        let hook_streams: Vec<_> = def()
            .surfaces
            .iter()
            .filter_map(|surface| match surface {
                SurfaceSpec::Hook(hook) => Some(hook.stream.as_str()),
                SurfaceSpec::JsonlTail(_) | SurfaceSpec::Otlp(_) => None,
            })
            .collect();
        assert_eq!(hook_streams, [format!("{}.hook", HarnessKind::ClaudeCode)]);
    }

    #[test]
    fn the_usage_request_names_the_config_folder_only_when_the_site_moved_it() {
        let files = |env: fn(&str) -> Option<std::ffi::OsString>, worktree: Option<PathBuf>| {
            QuotaFiles::new(&Roots::new(PathBuf::from("/srv/person"), env, worktree))
        };
        let expected = |cache: &str, moved_config: Option<&str>| QuotaFiles {
            cache: PathBuf::from(cache),
            moved_config: moved_config.map(PathBuf::from),
        };
        assert_eq!(
            files(|_| None, None),
            expected("/srv/person/.claude.json", None)
        );
        assert_eq!(
            files(|_| Some("/cfg".into()), None),
            expected("/cfg/.claude.json", Some("/cfg"))
        );
        assert_eq!(
            files(|_| None, Some(PathBuf::from("/wt/roots"))),
            expected(
                "/wt/roots/claude-code/.claude.json",
                Some("/wt/roots/claude-code")
            )
        );
    }
}
