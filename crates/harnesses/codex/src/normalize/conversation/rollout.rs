//! Rollout lines to sessions, turns and their ends with a failed turn's error, messages and
//! reasoning, calls, compactions and quota samples.

mod contextual;
mod git_remote;
pub(crate) mod live;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_pipeline::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawLog, RawRecord, RawSignal, RowContext,
    RuleName, SkipRule, SkippedRecord, envelope, message_template,
};
use scry_schema::{
    CompactionRow, ContentMessageRow, CoreRow, CoreTable, Entrypoint, ErrorClass, ErrorRow,
    EventId, FallibleRow, HarnessKind, HostPath, LlmCallRow, MessageRole, MessageRow, ModelId,
    NativeId, NormalizerId, QuotaSource, ReasoningEffort, Relation, ServiceTier, SessionId,
    SessionRow, StepStatus, TurnEndRow, TurnId, TurnRow, TurnStarter, USAGE_SOURCE_ATTRIBUTE,
    UncountedReason, UsageSource,
};
use serde::Deserialize;
use serde_json::Value;

use super::{
    KIND, QuotaReading, QuotaSnapshot, Usage, call_id, count, open_step, owner, session_id,
    speed_of, stamped, turn_id,
};
use crate::capture::{
    COMPACTION_RESPONSE_ID, Change, EFFORT, FORK_THREAD, HAS_USAGE_RECORDS, IN_FORWARDED_REVIEW,
    INHERITED_BY, INHERITED_TOKENS, MODEL, PREVIOUS_TOTAL, Reading, THREAD_SERVICE_TIER, TURN_ID,
    UNNAMED_CALL, USAGE_RECORDS, difference, ids, is_past_a_call, release_of, thread_of,
};
use crate::normalize::inventory::{self, COPIED_HISTORY};
use crate::normalize::{Identity, position};

/// Maps the rollout lines of the kinds this module reads; copied parent history is skipped, and a
/// line that doesn't parse is malformed.
pub(super) struct RolloutNormalizer(Identity);

impl RolloutNormalizer {
    pub(super) fn new() -> Self {
        Self(Identity::new(
            inventory::CONVERSATION_ROLLOUT,
            [Arc::clone(&inventory::ROLLOUT_KINDS)],
        ))
    }
}

/// What a rollout line carries beside its item, read without the item's content.
#[derive(Deserialize)]
struct Stamp {
    timestamp: DateTime<Utc>,
    /// Written only beside a response item, and only when it holds a fact
    /// (0.169.0: history/src/rollout_payload.rs:45-49).
    #[serde(default)]
    metadata: HarnessMetadata,
    #[serde(default)]
    payload: PayloadHead,
}

impl Stamp {
    /// Whether the line is a function call output Codex didn't inject, which the tools module
    /// accounts for: neither a client's context nor a chunk of an approved plan.
    fn is_tool_output(&self) -> bool {
        matches!(self.payload.kind, PayloadKind::FunctionCallOutput)
            && !self.metadata.additional_context_tool_output
            && !self.payload.is_plan_chunk()
    }
}

/// A line's item kind and what marks a chunk of an approved plan, read without the item.
#[derive(Default, Deserialize)]
struct PayloadHead {
    #[serde(rename = "type", default)]
    kind: PayloadKind,
    call_id: Option<serde::de::IgnoredAny>,
    // Any JSON, so a line whose payload names something else isn't lost for it.
    namespace: Option<serde_json::Value>,
    name: Option<serde_json::Value>,
}

impl PayloadHead {
    /// Whether the item is a chunk of an approved plan, which answers no call and names `agent`'s
    /// `proposed_plan` (0.169.0: core/src/session/approved_plan.rs:88-98).
    fn is_plan_chunk(&self) -> bool {
        self.call_id.is_none()
            && self.namespace.as_ref().and_then(serde_json::Value::as_str) == Some("agent")
            && self.name.as_ref().and_then(serde_json::Value::as_str) == Some("proposed_plan")
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PayloadKind {
    FunctionCallOutput,
    #[default]
    #[serde(other)]
    Other,
}

/// What Codex records about a response item for itself (`CodexHarnessMetadata`,
/// 0.169.0: history/src/lib.rs:65-161); only what marks a client's context is read.
#[derive(Default, Deserialize)]
struct HarnessMetadata {
    /// Whether the item is a client's untrusted context, written as a standalone function call
    /// output (0.169.0: core/src/state/additional_context.rs:98-103).
    #[serde(default)]
    additional_context_tool_output: bool,
}

scry_pipeline::read_kinds! {
    /// A rollout kind this normalizer maps: an [`Item`] variant, an event's and a response
    /// item's by its payload's `type`, named by the line's `type`, then its payload's for an
    /// event or response item.
    pub(crate) enum ReadKind {
        SessionMeta => "session_meta",
        TokenUsageRecord => "token_usage_record",
        Message => "response_item/message",
        AgentMessage => "response_item/agent_message",
        Reasoning => "response_item/reasoning",
        TaskStarted => "event_msg/task_started",
        TaskComplete => "event_msg/task_complete",
        TurnAborted => "event_msg/turn_aborted",
        TokenCount => "event_msg/token_count",
    }
}

/// A rollout line's item, of the kinds this module reads ([`ReadKind`]).
#[derive(Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
enum Item {
    SessionMeta(SessionMeta),
    EventMsg(Event),
    TokenUsageRecord(UsageRecord),
    ResponseItem(ResponseItem),
}

#[derive(Deserialize)]
struct SessionMeta {
    id: NativeId,
    /// The root of the thread's session tree; a thread that roots its own names itself.
    session_id: Option<NativeId>,
    parent_thread_id: Option<NativeId>,
    forked_from_id: Option<NativeId>,
    cwd: Option<HostPath>,
    originator: Option<Entrypoint>,
    /// A spawned subagent's role, which Codex also reads under its older name `agent_type`
    /// (protocol/src/protocol.rs:3318-3320).
    #[serde(alias = "agent_type")]
    agent_role: Option<Box<str>>,
    /// A front end's name (`cli`, `exec`), or `{"subagent": …}` for a child thread; open-ended.
    source: Option<Value>,
    git: Option<GitInfo>,
}

/// The repository state Codex read at the thread's start (`protocol/src/protocol.rs`
/// `GitInfo`).
#[derive(Default, Deserialize)]
struct GitInfo {
    commit_hash: Option<Box<str>>,
    branch: Option<Box<str>>,
    /// The remote without its credentials; older Codex wrote them into the rollout.
    #[serde(default, deserialize_with = "git_remote::deserialize")]
    repository_url: Option<Box<str>>,
}

impl SessionMeta {
    /// The thread's parent and how it relates to it (`AgentsView` #1656): a subagent's parent, a
    /// review or guardian child's among them, else the thread a fork copied.
    fn parent(&self) -> Option<(NativeId, Relation)> {
        if let Some(subagent) = self
            .source
            .as_ref()
            .and_then(|source| source.get("subagent"))
        {
            let spawned_by = subagent
                .pointer("/thread_spawn/parent_thread_id")
                .and_then(Value::as_str)
                .and_then(|id| id.parse().ok());
            if let Some(parent) = spawned_by.or_else(|| self.parent_thread_id.clone()) {
                return Some((parent, Relation::Subagent));
            }
        }
        self.forked_from_id
            .clone()
            .map(|fork_of| (fork_of, Relation::Fork))
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    TaskStarted {
        turn_id: NativeId,
        #[serde(default)]
        turn_attribution: Option<TurnAttribution>,
        model_context_window: Option<u64>,
    },
    TaskComplete {
        turn_id: NativeId,
        time_to_first_token_ms: Option<u64>,
        #[serde(default)]
        error: Option<TurnError>,
    },
    TurnAborted {
        /// Absent before Codex named a rollout's turns (0.99.0: protocol/src/protocol.rs).
        turn_id: Option<NativeId>,
        #[serde(default)]
        error: Option<TurnError>,
    },
    TokenCount {
        info: Option<TokenInfo>,
        rate_limits: Option<RateLimits>,
    },
}

/// The error a turn ended with (protocol/src/protocol.rs:2217-2226): its message, and Codex's
/// class for it, externally tagged in snake case (protocol/src/codex_error_info.rs:13-54): a
/// unit class as its name (`"server_overloaded"`), one with fields as a one-key object
/// (`{"http_connection_failed":{"http_status_code":502}}`).
#[derive(Deserialize)]
struct TurnError {
    message: String,
    #[serde(default)]
    codex_error_info: Option<Value>,
}

impl TurnError {
    /// What `codex_error_info` says of the error; empty when it says nothing scry reads.
    fn info(&self) -> ErrorInfo {
        match &self.codex_error_info {
            Some(Value::String(tag)) => ErrorInfo {
                class: tag.parse().ok(),
                http_status: None,
            },
            Some(Value::Object(info)) if info.len() == 1 => {
                info.iter()
                    .next()
                    .map_or_default(|(tag, fields)| ErrorInfo {
                        class: tag.parse().ok(),
                        http_status: fields
                            .get("http_status_code")
                            .and_then(Value::as_u64)
                            .and_then(|status| u16::try_from(status).ok()),
                    })
            }
            _ => ErrorInfo::default(),
        }
    }
}

/// A turn error's class, and the HTTP status a connection error carries.
#[derive(Default)]
struct ErrorInfo {
    class: Option<ErrorClass>,
    http_status: Option<u16>,
}

/// Who started a turn, as the client that started it says; absent on older records.
#[derive(Deserialize)]
struct TurnAttribution {
    #[serde(default)]
    turn_trigger: Option<TurnTrigger>,
    /// The turn this one was started on behalf of; Codex never keeps a blank one
    /// (`core/src/turn_metadata.rs:361-365`).
    #[serde(default)]
    parent_turn_id: Option<serde::de::IgnoredAny>,
}

impl TurnAttribution {
    /// The turn's starter: the harness for a turn started on behalf of another, which an
    /// agent's spawn or message (`core/src/tools/handlers/multi_agents/spawn.rs:131`,
    /// `send_input.rs:102`, `multi_agents_v2/message_tool.rs:73`, `core/src/thread_spawn.rs:152`)
    /// or a client's delegated work (`app-server-protocol/src/protocol/v2/turn.rs:183-189`)
    /// names, and which inherits that turn's trigger; else the one its trigger names.
    fn starter(self) -> Option<TurnStarter> {
        if self.parent_turn_id.is_some() {
            return Some(TurnStarter::Harness);
        }
        self.turn_trigger.and_then(TurnTrigger::starter)
    }
}

/// A turn's `turn_trigger`, a free string the client that starts the turn sets (0.179.0:
/// `protocol/src/turn_input.rs:148`); `Other` for one scry doesn't know.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TurnTrigger {
    User,
    Exec,
    Queue,
    Realtime,
    Goal,
    GuardianReview,
    MemoryConsolidation,
    DaemonRecovery,
    /// A schedule or an event, under any name Codex counts as automation (0.180.0:
    /// `ext/guardian-reviewer/src/reporting.rs:67-77`).
    #[serde(
        alias = "mcp_event",
        alias = "automation_cron_scheduled",
        alias = "automation_cron_run_now",
        alias = "automation_heartbeat_scheduled",
        alias = "automation_heartbeat_run_now"
    )]
    Automation,
    /// Another agent's message, which T3 Code delivers as a turn of its own.
    Agent,
    #[serde(other)]
    Other,
}

impl TurnTrigger {
    /// The starter it names: a person's input (a prompt, a `codex exec` prompt, a queued
    /// message) or not one (the realtime voice model's handoff, a goal, a review, memory upkeep, a
    /// recovery, an automation, another agent's message); none for a trigger scry doesn't name.
    const fn starter(self) -> Option<TurnStarter> {
        match self {
            Self::User | Self::Exec | Self::Queue => Some(TurnStarter::Person),
            Self::Realtime
            | Self::Goal
            | Self::GuardianReview
            | Self::MemoryConsolidation
            | Self::DaemonRecovery
            | Self::Automation
            | Self::Agent => Some(TurnStarter::Harness),
            Self::Other => None,
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct TokenInfo {
    /// The thread's running total: each response's usage added to the last.
    total_token_usage: Option<TotalUsage>,
    /// The last response's usage, or Codex's estimate of the context's tokens.
    last_token_usage: Option<TotalUsage>,
}

/// A usage object with its total, which Codex's estimates alone set with every bucket 0.
#[derive(Deserialize)]
pub(crate) struct TotalUsage {
    #[serde(flatten)]
    usage: Usage,
    #[serde(deserialize_with = "count")]
    total_tokens: u64,
}

impl TotalUsage {
    /// Codex's estimate of the tokens left after a compaction, when this is one.
    fn compaction_estimate(&self) -> Option<u64> {
        (self.usage.counts() == [0; 5] && self.total_tokens > 0).then_some(self.total_tokens)
    }

    /// The name scry gives the response this thread's total counts last, which has none of its own.
    /// A line that repeats the usage repeats the total too, so it keys the same call.
    pub(crate) fn response_name(&self) -> NativeId {
        let [input, cached, cache_write, output, reasoning] = self.usage.counts();
        let total = self.total_tokens;
        format!("token_count:{input}/{cached}/{cache_write}/{output}/{reasoning}/{total}")
            .parse()
            .expect("counts are a valid id")
    }
}

#[derive(Deserialize)]
struct RateLimits {
    limit_id: Option<NativeId>,
    primary: Option<RateLimitWindow>,
    secondary: Option<RateLimitWindow>,
    credits: Option<Credits>,
    plan_type: Option<Box<str>>,
}

#[derive(Deserialize)]
struct RateLimitWindow {
    used_percent: f64,
    window_minutes: Option<u64>,
    /// Seconds since the epoch.
    resets_at: Option<i64>,
}

#[derive(Deserialize)]
struct Credits {
    has_credits: bool,
}

#[derive(Deserialize)]
struct UsageRecord {
    thread_id: NativeId,
    turn_id: NativeId,
    response_id: NativeId,
    /// The model the request selected, which older records don't name.
    #[serde(default)]
    model: Option<String>,
    usage: Usage,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ResponseItem {
    Message(Message),
    AgentMessage {
        id: Option<NativeId>,
        content: Vec<Value>,
        #[serde(rename = "internal_chat_message_metadata_passthrough")]
        metadata: Option<MessageMetadata>,
    },
    Reasoning(Reasoning),
    FunctionCallOutput(ToolOutput),
}

#[derive(Deserialize)]
struct Message {
    /// Absent before Codex gave every item it records an id (0.130.0 never writes one, 0.142.0
    /// only behind a flag: protocol/src/models.rs).
    id: Option<NativeId>,
    role: MessageRole,
    content: Vec<Value>,
    #[serde(rename = "internal_chat_message_metadata_passthrough")]
    metadata: Option<MessageMetadata>,
}

/// The model's reasoning (protocol/src/models.rs:1095-1107, 2133-2144): its summary and the raw
/// reasoning text Codex keeps for a model that returns it are content, and its
/// `encrypted_content` is ciphertext.
#[derive(Deserialize)]
struct Reasoning {
    /// See [`Message::id`].
    id: Option<NativeId>,
    summary: Vec<Value>,
    content: Option<Vec<Value>>,
    #[serde(rename = "internal_chat_message_metadata_passthrough")]
    metadata: Option<MessageMetadata>,
}

impl From<Reasoning> for Message {
    /// The model's message reasoning is, as a Claude Code `thinking` block is, of its summary's
    /// blocks, then its raw text's.
    fn from(reasoning: Reasoning) -> Self {
        Self {
            id: reasoning.id,
            role: MessageRole::Assistant,
            content: reasoning
                .summary
                .into_iter()
                .chain(reasoning.content.into_iter().flatten())
                .collect(),
            metadata: reasoning.metadata,
        }
    }
}

impl ResponseItem {
    /// The message the item is, and whether Codex wrote it.
    fn into_message(self) -> (Message, bool) {
        match self {
            Self::Message(message) => {
                let is_injected = message.is_injected();
                (message, is_injected)
            }
            // Codex injects another agent's mail as assistant input. Encrypted mail still has
            // a readable header (0.177.3: protocol/src/protocol.rs:1034-1090).
            Self::AgentMessage {
                id,
                mut content,
                metadata,
            } => {
                content.retain(|block| block.get("encrypted_content").is_none());
                let message = Message {
                    id,
                    role: MessageRole::Assistant,
                    content,
                    metadata,
                };
                (message, true)
            }
            Self::Reasoning(reasoning) => (reasoning.into(), false),
            // Only an output Codex injected gets here ([`Stamp::is_tool_output`]), and it carries
            // no fragment marker.
            Self::FunctionCallOutput(output) => (output.into_message(), true),
        }
    }
}

impl Message {
    /// Whether Codex wrote the message: its instructions, in the developer role, or a user-role
    /// message in which Codex's own check finds an injected fragment.
    fn is_injected(&self) -> bool {
        match self.role {
            MessageRole::User => contextual::is_contextual_user_message(&self.content),
            MessageRole::Assistant => false,
            MessageRole::System | MessageRole::Developer => true,
        }
    }
}

/// A function call output, which this module reads only as a message Codex injected. One is a
/// client's untrusted context: Codex 0.165.0 wrote that as a user message
/// (`<external_KEY>…</external_KEY>`, `rollout/contextual.rs`), and 0.169.0 writes it as a
/// standalone output by default (0.169.0: context-fragments/src/additional_context.rs:34-46).
/// The other is a chunk of an approved plan Codex can't attach as a file: 0.165.0's TUI sent the
/// plan inside a user message (tui/src/chatwidget/plan_implementation.rs:57-63), and 0.169.0
/// injects it as standalone outputs (0.169.0: core/src/session/approved_plan.rs:88-98). The
/// tools module maps a call's.
#[derive(Deserialize)]
struct ToolOutput {
    /// Codex gives every item it records an id (0.169.0: core/src/session/mod.rs:592-601,
    /// 3975-3977).
    id: NativeId,
    /// Text, or an array of content items; an injected output is text (0.169.0:
    /// context-fragments/src/additional_context.rs:41; core/src/session/approved_plan.rs:89-94).
    output: Value,
    #[serde(rename = "internal_chat_message_metadata_passthrough")]
    metadata: Option<MessageMetadata>,
}

impl ToolOutput {
    /// The user message an injected output stands for, keyed on the output's id, with its text as
    /// an `input_text` block.
    fn into_message(self) -> Message {
        Message {
            id: Some(self.id),
            role: MessageRole::User,
            content: vec![serde_json::json!({ "type": "input_text", "text": self.output })],
            metadata: self.metadata,
        }
    }
}

/// What Codex 0.165.0 records about a message beside it, its turn among them.
#[derive(Deserialize)]
struct MessageMetadata {
    turn_id: Option<NativeId>,
}

impl Normalizer for RolloutNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        13
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let raw = record.raw();
        let RawSignal::Log(log) = &raw.signal else {
            return MapOutcome::Malformed;
        };
        let (stamp, item) = match parse_line(raw, &log.body) {
            Ok(parsed) => parsed,
            Err(outcome) => return outcome,
        };
        let line = Line {
            record,
            raw,
            timestamp: stamp.timestamp,
        };
        // The thread the line names, else its file's.
        let thread = ids(raw).session;
        let session = thread.as_ref().map(session_id);
        let rows = match (item, session) {
            (Item::SessionMeta(meta), _) => vec![line.session(meta)],
            (
                Item::EventMsg(Event::TaskStarted {
                    turn_id,
                    turn_attribution,
                    model_context_window,
                }),
                Some(session),
            ) => {
                let started_by = turn_attribution.and_then(TurnAttribution::starter);
                vec![line.turn(session, &turn_id, started_by, model_context_window)]
            }
            // A turn that completes with an error failed. One aborted with an error (Guardian's
            // stop after too many denials, core/src/session/extension_interruption.rs:98-123)
            // stays interrupted, as Codex keeps it.
            (
                Item::EventMsg(Event::TaskComplete {
                    turn_id,
                    time_to_first_token_ms,
                    error,
                }),
                Some(session),
            ) => {
                let status = if error.is_some() {
                    StepStatus::Error
                } else {
                    StepStatus::Ok
                };
                line.turn_end(session, &turn_id, status, time_to_first_token_ms, error)
            }
            (Item::EventMsg(Event::TurnAborted { turn_id, error }), Some(session)) => {
                let Some(turn_id) = turn_id else {
                    return MapOutcome::Skipped(UNNAMED_TURN);
                };
                line.turn_end(session, &turn_id, StepStatus::Cancelled, None, error)
            }
            (Item::ResponseItem(item), Some(session)) => {
                let (message, is_injected) = item.into_message();
                let Some(rows) = line.message(session, thread.as_ref(), message, is_injected)
                else {
                    return MapOutcome::Unmapped;
                };
                rows.into()
            }
            (Item::EventMsg(Event::TokenCount { info, rate_limits }), _) => {
                return line.token_count(thread, info, rate_limits);
            }
            // A set-back clock or a moved line can end a fork's copy early, but a copied record still
            // names the original, whose rollout may key the call on its total.
            (Item::TokenUsageRecord(record), _)
                if fork_thread(raw, log).is_some_and(|fork| fork != record.thread_id) =>
            {
                return MapOutcome::Skipped(COPIED_HISTORY);
            }
            (Item::TokenUsageRecord(record), _)
                if stamped(line.raw, &crate::capture::COUNTED_RESPONSE)
                    == Some(record.response_id.as_str()) =>
            {
                return MapOutcome::Skipped(REPEATED_USAGE);
            }
            (Item::TokenUsageRecord(record), _) => vec![line.counted_call(record.into())],
            // A line that names no thread, in a file whose name names none.
            (
                Item::EventMsg(
                    Event::TaskStarted { .. }
                    | Event::TaskComplete { .. }
                    | Event::TurnAborted { .. },
                )
                | Item::ResponseItem(_),
                None,
            ) => return MapOutcome::Unmapped,
        };
        MappedRows::new(rows).map_or(MapOutcome::Unmapped, MapOutcome::Mapped)
    }
}

/// Rollout line `body`'s stamp and item, or its outcome when this module maps nothing from it: a
/// parent's line its thread copied, an output the tools module accounts for, or a line that doesn't
/// parse.
fn parse_line(raw: &RawRecord, body: &str) -> Result<(Stamp, Item), MapOutcome> {
    // Copied parent history belongs to the parent's own rollout; the thread's own first
    // `session_meta` is the one line marked with its own id.
    let copied_by = stamped(raw, &INHERITED_BY);
    // A fork's copied history may hold lines its own Codex wrote differently, but the thread's
    // own `session_meta` is its own line.
    let unparsed = || match copied_by {
        Some(thread) if !is_meta_of(body, thread) => MapOutcome::Skipped(COPIED_HISTORY),
        _ => MapOutcome::Malformed,
    };
    let stamp = serde_json::from_str::<Stamp>(body).map_err(|_| unparsed())?;
    // A call's output can be large, so the outcome of one this module doesn't read is decided
    // without parsing it.
    if stamp.is_tool_output() {
        return Err(match (copied_by, ids(raw).session) {
            (Some(_), _) => MapOutcome::Skipped(COPIED_HISTORY),
            (None, None) => MapOutcome::Unmapped,
            (None, Some(_)) => MapOutcome::Skipped(TOOL_OUTPUT),
        });
    }
    let item = serde_json::from_str::<Item>(body).map_err(|_| unparsed())?;
    let is_own_meta =
        matches!(&item, Item::SessionMeta(meta) if Some(meta.id.as_str()) == copied_by);
    if copied_by.is_some() && !is_own_meta {
        return Err(MapOutcome::Skipped(COPIED_HISTORY));
    }
    Ok((stamp, item))
}

/// The thread of a rollout that can hold another's records: a fork's by its first line, or the one
/// in the file's name when no header is left to tell.
fn fork_thread(raw: &RawRecord, log: &RawLog) -> Option<NativeId> {
    match stamped(raw, &FORK_THREAD) {
        Some(fork) => fork.parse().ok(),
        None if raw.harness_version.is_none() => thread_of(log.attributes.get(envelope::FILE)?),
        None => None,
    }
}

/// Whether a line of a kind this module reads parses here.
pub(crate) fn is_readable(line: &[u8]) -> bool {
    let body = String::from_utf8_lossy(line);
    serde_json::from_str::<Stamp>(&body).is_ok() && serde_json::from_str::<Item>(&body).is_ok()
}

/// Whether `body` is the `session_meta` line of thread `thread`, read from its `type` and
/// `payload.id` alone, so a line whose other fields don't parse still tells.
fn is_meta_of(body: &str, thread: &str) -> bool {
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Kind {
        SessionMeta {
            payload: MetaId,
        },
        #[serde(other)]
        Other,
    }
    #[derive(Deserialize)]
    struct MetaId {
        id: String,
    }
    matches!(
        serde_json::from_str::<Kind>(body),
        Ok(Kind::SessionMeta { payload }) if payload.id == thread
    )
}

/// A `token_count` with no rate-limit window, no compaction estimate and no call of its own: its
/// usage is the `token_usage_record`'s beside it, which writes the call, another line's
/// ([`Line::counted_response`]), or none.
pub(super) const USAGE_IN_TOKEN_USAGE_RECORD: SkipRule = SkipRule {
    name: RuleName::new("usage_in_token_usage_record"),
    source: "protocol/src/protocol.rs:2494-2559",
    record: SkippedRecord::Copy,
};

/// A function call output Codex didn't inject, which the tools module accounts for (a call's it
/// maps, a standalone one it skips), so this module's outcome is not counted.
pub(super) const TOOL_OUTPUT: SkipRule = SkipRule {
    name: RuleName::new("tool_output"),
    source: "protocol/src/models.rs:1173-1191; \
             0.169.0: app-server/src/request_processors/turn_processor.rs:658-669",
    record: SkippedRecord::NothingToWrite,
};

/// A `token_count` that repeats the usage of an earlier one, which wrote the call: Codex writes one
/// for each new rate limit too (0.130.0: core/src/session/mod.rs:2899-2949).
pub(super) const REPEATED_USAGE: SkipRule = SkipRule {
    name: RuleName::new("repeated_usage"),
    source: "0.130.0: core/src/session/mod.rs:2899-2949",
    record: SkippedRecord::Copy,
};

/// The abort of a turn from before Codex named a rollout's turns, whose start it wrote no line for
/// either.
pub(super) const UNNAMED_TURN: SkipRule = SkipRule {
    name: RuleName::new("unnamed_turn"),
    source: "0.99.0: core/src/rollout/policy.rs",
    record: SkippedRecord::NothingToWrite,
};

/// The ids Codex gives the two messages every review leaves in the reviewed thread, the same in
/// each review (0.142.0: core/src/tasks/review.rs:220-221), so they name no message.
const REVIEW_MESSAGE_IDS: [&str; 2] = ["review_rollout_user", "review_rollout_assistant"];

/// The catch-all class Codex decodes an unknown `codex_error_info` as
/// (protocol/src/codex_error_info.rs:1-2).
const OTHER_CLASS: &str = "other";

/// One model response's usage, from the line that records it.
struct Response {
    id: EventId<LlmCallRow>,
    request_id: NativeId,
    session: SessionId,
    turn: Option<TurnId>,
    /// The model the line names; the turn's when none.
    model: Option<String>,
    usage: Usage,
}

impl From<UsageRecord> for Response {
    fn from(record: UsageRecord) -> Self {
        Self {
            id: call_id(&record.response_id),
            session: session_id(&record.thread_id),
            turn: Some(turn_id(&record.turn_id)),
            request_id: record.response_id,
            model: record.model,
            usage: record.usage,
        }
    }
}

/// Stored conversation rows use UTC. Call lists retain the interval for the selected zone.
#[derive(Clone, Copy)]
pub(crate) enum Calendar {
    Utc,
    AtQuery,
}

/// Usage that only a `token_count` holds.
impl TokenInfo {
    pub(crate) fn is_damaged(&self, raw: &RawRecord) -> bool {
        stamped(raw, &PREVIOUS_TOTAL).is_some()
            && self.total_token_usage.as_ref().is_some_and(|total| {
                crate::capture::inconsistent_total(total.usage.counts(), total.total_tokens)
            })
    }

    // The fork's baseline can repeat the parent's last response. Only the original
    // thread can name it, and only a usage record can give it a provider id.
    pub(crate) fn repeats(&self, baseline: &str) -> bool {
        self.total_token_usage
            .as_ref()
            .is_some_and(|total| total.total_tokens.to_string() == baseline)
    }

    pub(crate) fn copied_usage(self) -> Option<CountedUsage> {
        let last = self.last_token_usage?;
        let total = self.total_token_usage?;
        (last.usage.counts() != [0; 5]).then(|| CountedUsage {
            name: total.response_name(),
            usage: last.usage,
            source: UsageSource::Recorded,
        })
    }
    /// The usage this `token_count` counts: the last response's, and what its thread's running total
    /// holds beside it that no line records.
    ///
    /// None when the usage is an estimate or empty, when Codex also writes it as a
    /// `token_usage_record`, or when the call is another thread's: the parent's a fork starts from,
    /// or a reviewer's.
    pub(crate) fn counted_usage(
        self,
        raw: &RawRecord,
        timestamp: DateTime<Utc>,
        calendar: Calendar,
    ) -> Vec<CountedUsage> {
        let (Some(total), Some(last)) = (self.total_token_usage, self.last_token_usage) else {
            return Vec::new();
        };
        let is_another_threads = stamped(raw, &IN_FORWARDED_REVIEW).is_some()
            || stamped(raw, &INHERITED_TOKENS) == Some(&total.total_tokens.to_string());
        if is_another_threads {
            return Vec::new();
        }
        if let Some(previous) = stamped(raw, &PREVIOUS_TOTAL) {
            return Self::usage_since(raw, timestamp, previous, &total, &last, calendar);
        }
        let has_records = release_of(raw.harness_version.as_ref())
            .is_none_or(|release| release >= USAGE_RECORDS)
            || stamped(raw, &HAS_USAGE_RECORDS).is_some();
        if has_records || last.usage.counts() == [0; 5] {
            return Vec::new();
        }
        vec![CountedUsage {
            name: total.response_name(),
            usage: last.usage,
            source: UsageSource::Recorded,
        }]
    }

    /// The usage a rollout without `token_usage_record`s holds only in its running total: what
    /// `total` adds to the one `previous` names, split into the `last` response's, which Codex
    /// recorded, and the rest, which it didn't. A damaged total stands whole for its line, which
    /// the caller leaves out, and the next total makes up for it.
    fn usage_since(
        raw: &RawRecord,
        timestamp: DateTime<Utc>,
        previous: &str,
        total: &TotalUsage,
        last: &TotalUsage,
        calendar: Calendar,
    ) -> Vec<CountedUsage> {
        let Ok(previous) = previous.parse::<Reading>() else {
            // The first total of a fork that copied none, or of a file before the model's first output
            // in it, only says where its own count starts. It can repeat the parent's or an earlier
            // file's, whose last response that rollout counts.

            return Vec::new();
        };
        let rest_of = |counts, source: UsageSource| CountedUsage {
            name: format!("{}:{}", source.as_str(), total.response_name())
                .parse()
                .expect("counts are a valid id"),
            usage: Usage::of(counts),
            source,
        };
        let model = stamped(raw, &MODEL).unwrap_or_default();
        let is_one_model_and_day = !model.is_empty()
            && previous.read.as_ref().is_none_or(|(read, read_of)| {
                read_of == model
                    && (matches!(calendar, Calendar::AtQuery)
                        || read.date_naive() == timestamp.date_naive())
            });
        let counts = total.usage.counts();
        let (rise, source) = match previous.change_to(counts, Some(timestamp), model) {
            Change::Rise(rise) if is_one_model_and_day => (rise, UsageSource::WorkedOut),
            Change::Rise(rise) => (rise, UsageSource::Unexplained),
            Change::Restart => (counts, UsageSource::Unexplained),
            Change::Repeat => return Vec::new(),
            Change::Damage(rise) => return vec![rest_of(rise, UsageSource::WorkedOut)],
        };
        let last_counts = last.usage.counts();
        // A cache write is part of input, and reasoning of output. If the adjacent record confirms
        // this total and the last response lost only those fields, no other request can own them.
        if let Some([0, 0, _, 0, _]) = difference(rise, last_counts)
            && rise != last_counts
            && stamped(raw, &crate::capture::COUNTED_RESPONSE).is_some()
        {
            return vec![CountedUsage {
                name: total.response_name(),
                usage: Usage::of(rise),
                source: UsageSource::Recorded,
            }];
        }
        let recorded = || CountedUsage {
            name: total.response_name(),
            usage: last.usage,
            source: UsageSource::Recorded,
        };
        if is_past_a_call(last_counts, Some(model)) {
            // The next good reading can still account for the increase.
            return vec![recorded()];
        }
        let response = (last_counts != [0; 5])
            .then(|| difference(rise, last_counts))
            .flatten();
        let rest = response.unwrap_or(rise);
        response
            .map(|_| recorded())
            .into_iter()
            .chain((rest != [0; 5]).then(|| rest_of(rest, source)))
            .collect()
    }
}

/// A reading of the thread total, or the remainder beside it.
pub(crate) struct CountedUsage {
    /// What keys its row in its thread.
    pub(crate) name: NativeId,
    pub(crate) usage: Usage,
    pub(crate) source: UsageSource,
}

/// One rollout line being mapped.
struct Line<'r> {
    record: RowContext<'r>,
    raw: &'r RawRecord,
    timestamp: DateTime<Utc>,
}

impl Line<'_> {
    fn header(&self, event_id: EventId) -> scry_schema::RowHeader {
        self.record
            .header(event_id, self.timestamp, BTreeMap::new())
    }

    /// The turn the line falls in, from the latest `task_started` before it.
    fn stamped_turn(&self) -> Option<TurnId> {
        stamped(self.raw, &TURN_ID)
            .and_then(|turn| turn.parse::<NativeId>().ok())
            .map(|turn| turn_id(&turn))
    }

    fn session(&self, meta: SessionMeta) -> CoreRow {
        let parent = meta.parent();
        let root = meta.session_id.as_ref().filter(|root| **root != meta.id);
        let GitInfo {
            commit_hash,
            branch,
            repository_url,
        } = meta.git.unwrap_or_default();
        CoreRow::Session(Box::new(SessionRow {
            header: self.header(session_id(&meta.id).into()),
            harness: HarnessKind::Codex,
            entrypoint: meta.originator.clone(),
            cwd: meta.cwd.clone(),
            git_branch: branch,
            codex_git_commit: commit_hash,
            git_repository_url: repository_url,
            parent_session_id: parent.as_ref().map(|(parent, _)| session_id(parent)),
            root_session_id: root.map(session_id),
            relation: parent.map(|(_, relation)| relation),
            spawned_by: None,
            agent_type: meta.agent_role.and_then(|role| role.parse().ok()),
            native_id: meta.id,
        }))
    }

    fn turn(
        &self,
        session: SessionId,
        turn: &NativeId,
        started_by: Option<TurnStarter>,
        model_context_window: Option<u64>,
    ) -> CoreRow {
        CoreRow::Turn(Box::new(TurnRow {
            header: self.header(turn_id(turn).into()),
            step: open_step(session, None, self.timestamp),
            native_id: turn.clone(),
            started_by,
            codex_model_context_window: model_context_window,
        }))
    }

    /// A turn's end fact, under the turn's `event_id`, with `status`, and the turn's
    /// `core_error` row when it ended with an `error`; the rollout owns time to first token per
    /// turn.
    fn turn_end(
        &self,
        session: SessionId,
        turn: &NativeId,
        status: StepStatus,
        time_to_first_token_ms: Option<u64>,
        error: Option<TurnError>,
    ) -> Vec<CoreRow> {
        let end = CoreRow::TurnEnd(Box::new(TurnEndRow {
            header: self.header(turn_id(turn).into()),
            session_id: session,
            turn_id: Some(turn_id(turn)),
            end_time: self.timestamp,
            status,
            claude_code_fast_mode_state: None,
            codex_ttft_ms: time_to_first_token_ms,
        }));
        let failure = error.map(|error| self.turn_error(session, turn, status, &error));
        std::iter::once(end)
            .chain(failure.into_iter().flatten())
            .collect()
    }

    /// The `core_error` row of the error turn `turn` ended with, keyed on the turn: its class and
    /// HTTP status, and when the class is missing or the catch-all `other`, the template of its
    /// message. It carries a fingerprint only when the turn failed (`status` is `Error`).
    fn turn_error(
        &self,
        session: SessionId,
        turn: &NativeId,
        status: StepStatus,
        error: &TurnError,
    ) -> Vec<CoreRow> {
        let ErrorInfo { class, http_status } = error.info();
        let id = EventId::derive_in(CoreTable::Error, owner(), &[turn]);
        let is_catch_all = class
            .as_ref()
            .is_none_or(|class| class.as_str() == OTHER_CLASS);
        let row = ErrorRow {
            header: self.header(id),
            session_id: session,
            turn_id: Some(turn_id(turn)),
            llm_call_id: None,
            class,
            http_status,
            api_error_code: None,
            error_fingerprint: None,
            provider: None,
            is_retryable: None,
            requested_speed: None,
            is_cost_unknown: false,
            claude_code_agent_id: None,
            source_offset: self.raw.file_offset(),
        };
        let failure = match status {
            StepStatus::Error => FallibleRow::Error(row),
            StepStatus::Ok
            | StepStatus::Cancelled
            | StepStatus::Denied
            | StepStatus::Superseded
            | StepStatus::Unknown => FallibleRow::InterimError(row),
        };
        failure.rows(&KIND, || {
            is_catch_all
                .then(|| message_template(&error.message))
                .flatten()
        })
    }

    /// What a `token_count` of thread `thread` records: a compaction's estimate, a response's usage
    /// when no `token_usage_record` holds it, and rate limits.
    fn token_count(
        &self,
        thread: Option<NativeId>,
        info: Option<TokenInfo>,
        rate_limits: Option<RateLimits>,
    ) -> MapOutcome {
        let estimate = info
            .as_ref()
            .and_then(|info| info.last_token_usage.as_ref()?.compaction_estimate())
            .zip(stamped(self.raw, &COMPACTION_RESPONSE_ID));
        let damaged = info.as_ref().is_some_and(|i| i.is_damaged(self.raw));
        let usage = info
            .filter(|_| !damaged)
            .map_or_default(|info| info.counted_usage(self.raw, self.timestamp, Calendar::Utc));
        let is_call = damaged || !usage.is_empty();
        // An estimate counts no response, so a line records one or the other.
        let recorded = match (&thread, estimate) {
            (None, None) if !is_call => Vec::new(),
            (None, _) => return MapOutcome::Unmapped,
            (Some(thread), _) if damaged => vec![self.record.uncounted(
                Some(session_id(thread)),
                inventory::rollout_kind(self.raw),
                None,
                UncountedReason::ImplausibleTokens,
            )],
            (Some(thread), Some((estimate, call))) => self
                .compaction(thread, call, estimate)
                .into_iter()
                .collect(),
            (Some(thread), None) => usage
                .into_iter()
                .map(|counted| self.counted(thread, counted))
                .collect(),
        };
        let samples = rate_limits.map(|limits| self.quota_samples(thread, limits));
        let rows = recorded
            .into_iter()
            .chain(samples.into_iter().flatten())
            .collect();
        match MappedRows::new(rows) {
            Some(rows) if is_call => MapOutcome::Mapped(rows.copy_of(REPEATED_USAGE)),
            Some(rows) => MapOutcome::Mapped(rows),
            None => MapOutcome::Skipped(USAGE_IN_TOKEN_USAGE_RECORD),
        }
    }

    /// The row of `counted`, usage of thread `thread` that only a `token_count` holds.
    fn counted(&self, thread: &NativeId, counted: CountedUsage) -> CoreRow {
        let CountedUsage {
            name,
            usage,
            source,
        } = counted;
        let recorded_id = stamped(self.raw, &crate::capture::COUNTED_RESPONSE)
            .filter(|_| source == UsageSource::Recorded)
            .and_then(|id| id.parse().ok());
        let response = Response {
            id: EventId::derive(owner(), &[thread, &name]),
            request_id: recorded_id.unwrap_or(name),
            session: session_id(thread),
            turn: self.stamped_turn(),
            model: None,
            usage,
        };
        let mut row = self.counted_call(response);
        if let CoreRow::LlmCall(row) = &mut row
            && source != UsageSource::Recorded
        {
            row.header.attributes.insert(
                USAGE_SOURCE_ATTRIBUTE.to_owned(),
                source.as_str().to_owned(),
            );
            if source == UsageSource::Unexplained {
                // Its tokens may be another turn's, on another model and day.
                row.step.turn_id = None;
                row.requested_model = None;
                row.reasoning_effort = None;
            }
        }
        row
    }

    /// The row of `response`, or of why it isn't counted when its model can't have its counts.
    fn counted_call(&self, response: Response) -> CoreRow {
        let model = response
            .model
            .as_deref()
            .or_else(|| stamped(self.raw, &MODEL));
        if response.usage.is_implausible(model) {
            let kind = inventory::rollout_kind(self.raw);
            return self.record.uncounted(
                Some(response.session),
                kind,
                Some(response.id),
                UncountedReason::ImplausibleTokens,
            );
        }
        CoreRow::LlmCall(Box::new(self.call(response)))
    }

    /// One call, keyed on what names its response. The line is written when the call ends, so it
    /// carries the end and the status, and the call's start is unknown to it.
    fn call(&self, response: Response) -> LlmCallRow {
        let tier = stamped(self.raw, &THREAD_SERVICE_TIER);
        LlmCallRow {
            header: self.header(response.id.into()),
            step: scry_schema::StepHeader {
                end_time: Some(self.timestamp),
                status: StepStatus::Ok,
                ..open_step(response.session, response.turn, self.timestamp)
            },
            request_id: response.request_id,
            claude_code_api_request_id: None,
            claude_code_agent_id: None,
            claude_code_agent_name: None,
            source_offset: self.raw.file_offset(),
            requested_model: response
                .model
                .as_deref()
                .or_else(|| stamped(self.raw, &MODEL))
                .and_then(|model| model.parse::<ModelId>().ok()),
            served_model: None,
            reasoning_effort: stamped(self.raw, &EFFORT)
                .and_then(|effort| effort.parse::<ReasoningEffort>().ok()),
            tokens: response.usage.buckets(),
            output_reasoning: response.usage.reasoning_output_tokens,
            service_tier: tier.and_then(|tier| tier.parse::<ServiceTier>().ok()),
            claude_code_inference_geo: None,
            speed: None,
            requested_speed: tier.and_then(speed_of),
        }
    }

    /// The compaction of thread `thread` whose estimate this `token_count` carries, with Codex's
    /// estimate of the tokens left after it: keyed on its `call`, or on this line when the version
    /// names none.
    fn compaction(&self, thread: &NativeId, call: &str, estimate: u64) -> Option<CoreRow> {
        let call: Option<NativeId> = (call != UNNAMED_CALL).then(|| call.parse().ok()).flatten();
        let key = match &call {
            Some(call) => vec![call.clone()],
            None => vec![thread.clone(), position(self.raw)?],
        };
        let key: Vec<&NativeId> = key.iter().collect();
        let id = EventId::derive_in(CoreTable::Compaction, owner(), &key);
        Some(CoreRow::Compaction(Box::new(CompactionRow {
            header: self.header(id),
            step: scry_schema::StepHeader {
                end_time: Some(self.timestamp),
                status: StepStatus::Ok,
                ..open_step(session_id(thread), self.stamped_turn(), self.timestamp)
            },
            trigger: None,
            llm_call_id: call.as_ref().map(call_id),
            // The compaction call's input; its own row holds it.
            tokens_before: None,
            tokens_after: None,
            tokens_after_estimated: (!is_past_a_call([estimate; 5], stamped(self.raw, &MODEL)))
                .then_some(estimate),
        })))
    }

    /// One sample per window the snapshot reports: Codex read the snapshot with the call that
    /// line follows.
    fn quota_samples(&self, thread: Option<NativeId>, limits: RateLimits) -> Vec<CoreRow> {
        let reading = |window: RateLimitWindow| QuotaReading {
            minutes: window.window_minutes,
            used_basis_points: basis_points(window.used_percent),
            resets_at_seconds: window.resets_at,
        };
        QuotaSnapshot {
            source: QuotaSource::Rollout,
            fetched_at: self.timestamp,
            thread,
            account: None,
            limit_id: limits.limit_id,
            primary: limits.primary.map(reading),
            secondary: limits.secondary.map(reading),
            is_ordinary_usage_allowed: None,
            has_credits: limits.credits.map(|credits| credits.has_credits),
            plan_type: limits.plan_type,
        }
        .samples(self.record)
    }

    /// A message and its content, marked `is_injected` when Codex wrote it: keyed on its own id,
    /// or on its line in thread `thread` when it has none.
    fn message(
        &self,
        session: SessionId,
        thread: Option<&NativeId>,
        message: Message,
        is_injected: bool,
    ) -> Option<[CoreRow; 2]> {
        let Message {
            id,
            role,
            content,
            metadata,
        } = message;
        // A message names its own turn (0.162.1 and 0.165.0 do); one that doesn't takes the
        // started turn's.
        let turn = metadata
            .and_then(|metadata| metadata.turn_id)
            .map(|turn| turn_id(&turn))
            .or_else(|| self.stamped_turn());
        let key = |parts: &[&NativeId]| EventId::derive_in(CoreTable::Message, owner(), parts);
        let (event_id, native_id) = match id {
            Some(id) if !REVIEW_MESSAGE_IDS.contains(&id.as_str()) => (key(&[&id]), id),
            _ => {
                let position = position(self.raw)?;
                (key(&[thread?, &position]), position)
            }
        };
        let text = content
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        Some([
            CoreRow::Message(Box::new(MessageRow {
                header: self.header(event_id),
                session_id: session,
                turn_id: turn,
                native_id,
                parent_event_id: None,
                role,
                is_injected: Some(is_injected),
                claude_code_is_sidechain: None,
                claude_code_is_api_error: None,
                claude_code_agent_id: None,
                source_offset: self.raw.file_offset(),
                llm_call_id: None,
                withheld: None,
            })),
            CoreRow::ContentMessages(Box::new(ContentMessageRow {
                header: self.header(event_id),
                session_id: session,
                blocks: Value::from(content).to_string().into(),
                text: text.into(),
                secrets: Box::default(),
            })),
        ])
    }
}

/// A used percentage as basis points; a value no window can hold is unknown.
fn basis_points(used_percent: f64) -> Option<u32> {
    let points = (used_percent * 100.0).round();
    (0.0..=f64::from(u32::MAX)).contains(&points).then(|| {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "checked to be within u32's range"
        )]
        let points = points as u32;
        points
    })
}
