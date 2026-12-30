//! Rollout lines to tool calls: a model-level call (`call_…`) from its `response_item`, its end
//! from its output and its outcome from its `item_completed` or Legacy end line, an inner command
//! (`exec-…`), its end and the outcome its end lacks from its `item_completed`, each with a
//! failure's message template, the `core_tool_call_shell` stages of either's bash command line,
//! and a rollback as a session event.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use scry_pipeline::RawRecord;
use scry_pipeline::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawSignal, RowContext, RuleName, SkipRule,
    SkippedRecord, message_template, shell_row,
};
use scry_schema::{
    AgentType, ArgumentsDigest, CodexToolCallItemRow, ContentToolIoRow, ContentToolResultRow,
    CoreRow, CoreTable, EventId, FallibleRow, NativeId, NormalizerId, Owner, RowHeader,
    SessionEventRow, SessionId, StepStatus, ToolCallEndRow, ToolCallRow, ToolKind, ToolName,
    TurnId,
};
use serde::Deserialize;
use serde::de::IntoDeserializer;

use super::category::{category, item_category, runs_bash};
use super::{CODEX, ToolOrigin, is_inner_command, session, step, tool_call, turn};
use crate::capture::{self, INHERITED_BY, ItemKind, TURN_ID};
use crate::normalize::inventory::{self, CHILD_OWNS_LINK, COPIED_HISTORY};
use crate::normalize::{Identity, position};

/// The files an `apply_patch` call names, as a JSON array (`AgentsView` #1901).
const PATCH_PATHS: &str = "codex.patch_paths";

scry_pipeline::read_kinds! {
    /// A rollout kind this normalizer maps: an [`Item`] or [`Event`] variant, or a turn item
    /// whose call it reads, named by the line's `type`, then its payload's, then a completed
    /// item's.
    pub(crate) enum ReadKind {
        FunctionCall => "response_item/function_call",
        CustomToolCall => "response_item/custom_tool_call",
        FunctionCallOutput => "response_item/function_call_output",
        CustomToolCallOutput => "response_item/custom_tool_call_output",
        ThreadRolledBack => "event_msg/thread_rolled_back",
        CommandExecution => "event_msg/item_completed/CommandExecution",
        FileChange => "event_msg/item_completed/FileChange",
        McpToolCall => "event_msg/item_completed/McpToolCall",
        DynamicToolCall => "event_msg/item_completed/DynamicToolCall",
        CollabAgentToolCall => "event_msg/item_completed/CollabAgentToolCall",
        ImageView => "event_msg/item_completed/ImageView",
        Extension => "event_msg/item_completed/Extension",
        McpToolCallEnd => "event_msg/mcp_tool_call_end",
        PatchApplyEnd => "event_msg/patch_apply_end",
        SubAgentActivity => "event_msg/item_completed/SubAgentActivity",
        SubAgentActivityEvent => "event_msg/sub_agent_activity",
    }
}

// Internally tagged, as the kinds this module reads are ([`ReadKind`]). `timestamp` is when
// Codex wrote the line: a wrapped line's log time is when the agent read it.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Line {
    ResponseItem {
        timestamp: Option<DateTime<Utc>>,
        payload: Item,
    },
    EventMsg {
        timestamp: Option<DateTime<Utc>>,
        /// A paginated thread's line number.
        ordinal: Option<u64>,
        payload: Event,
    },
}

/// The response items that name tools.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Item {
    FunctionCall(Call),
    CustomToolCall(Call),
    FunctionCallOutput(Output),
    CustomToolCallOutput(Output),
}

/// A model-level tool call.
#[derive(Deserialize)]
#[expect(clippy::struct_field_names, reason = "Codex names the fields")]
struct Call {
    call_id: NativeId,
    name: ToolName,
    namespace: Option<String>,
    /// A function call's JSON arguments, or a custom tool call's free-text `input`.
    #[serde(alias = "input")]
    arguments: String,
    internal_chat_message_metadata_passthrough: Option<Passthrough>,
}

/// `exec_command`'s arguments; only its command line is read.
#[derive(Deserialize)]
struct ExecCommandArgs {
    cmd: String,
}

/// `spawn_agent`'s arguments: the subagent type it asks for, which it leaves out or blank for
/// the default (`core/src/tools/handlers/multi_agents/spawn.rs:220-223`,
/// `multi_agents_v2/spawn.rs:202-206`), and whether it forks the parent's whole history.
#[derive(Deserialize)]
struct SpawnAgentArgs {
    agent_type: Option<String>,
    /// Multi-agent v2's task name, which its schema requires and v1's lacks
    /// (`core/src/tools/handlers/multi_agents_spec.rs:133-157`).
    task_name: Option<serde::de::IgnoredAny>,
    /// v1's fork flag, false when left out (`multi_agents/spawn.rs:226-227`).
    #[serde(default)]
    fork_context: bool,
    /// v2's inherited history, `all` when left out or blank (`multi_agents_v2/spawn.rs:221-233`).
    fork_turns: Option<String>,
}

impl SpawnAgentArgs {
    /// The type the subagent runs as: the one asked for, trimmed, else Codex's `default` role,
    /// which it applies to every spawn but a full-history fork (`core/src/agent/role.rs:33,55`,
    /// `core/src/agent/child_config.rs:71-74`); none for a typeless fork, which runs with the
    /// parent's configuration and no role.
    fn run_agent_type(self) -> Option<AgentType> {
        // Codex trims the type and spawns the default for a blank one
        // (`multi_agents/spawn.rs:66-70`, `multi_agents_v2/spawn.rs:118-122`).
        if let Some(asked) = self
            .agent_type
            .as_deref()
            .map(str::trim)
            .filter(|asked| !asked.is_empty())
        {
            return asked.parse().ok();
        }
        let is_fork = match self.task_name {
            Some(_) => !self
                .fork_turns
                .as_deref()
                .is_some_and(|turns| turns.trim().eq_ignore_ascii_case("none")),
            None => self.fork_context,
        };
        (!is_fork).then(|| DEFAULT_ROLE.parse().expect("a valid agent type"))
    }
}

/// The role Codex runs a subagent that names none as (`core/src/agent/role.rs:33`).
const DEFAULT_ROLE: &str = "default";

/// A model-level call's output, which ends it.
#[derive(Deserialize)]
#[expect(clippy::struct_field_names, reason = "Codex names the fields")]
struct Output {
    /// Absent on a standalone function call output, which answers no call
    /// (0.169.0: protocol/src/models.rs:1221-1223); a custom tool's output always names its call
    /// (protocol/src/models.rs:1217-1221).
    call_id: Option<NativeId>,
    /// Text, or an array of content items.
    output: serde_json::Value,
    internal_chat_message_metadata_passthrough: Option<Passthrough>,
}

#[derive(Deserialize)]
struct Passthrough {
    turn_id: Option<NativeId>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    ItemCompleted(Box<Completed>),
    ThreadRolledBack { num_turns: u32 },
    McpToolCallEnd(Box<McpEnd>),
    PatchApplyEnd(PatchEnd),
    SubAgentActivity(Box<ActivityEvent>),
}

/// A Legacy thread's subagent activity, which it keeps instead of the item; its `event_id` is
/// the item's `id` (protocol/src/legacy_events.rs:436-447; rollout/src/policy.rs:156-158).
#[derive(Deserialize)]
struct ActivityEvent {
    event_id: NativeId,
    agent_thread_id: NativeId,
    kind: ActivityKind,
    occurred_at_ms: Option<i64>,
}

/// What a subagent activity records (protocol/src/protocol.rs:4536-4541); only a start names the
/// call that spawned it.
#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ActivityKind {
    Started,
    #[serde(other)]
    Other,
}

impl FromStr for ActivityKind {
    type Err = serde::de::value::Error;

    /// Never fails: a kind other than a start is `Other`.
    fn from_str(kind: &str) -> Result<Self, Self::Err> {
        Self::deserialize(kind.into_deserializer())
    }
}

/// A Legacy thread's MCP call end, which it keeps instead of the call's item
/// (protocol/src/protocol.rs:2853-2888; rollout/src/policy.rs:143-155).
#[derive(Deserialize)]
struct McpEnd {
    call_id: NativeId,
    /// Empty in older rollouts.
    #[serde(default)]
    turn_id: String,
    #[serde(flatten)]
    attribution: McpAttribution,
    duration: Option<Duration>,
    result: McpEndResult,
}

/// A Legacy MCP end's result, as serde writes a `Result`.
#[derive(Deserialize)]
enum McpEndResult {
    Ok(CallToolResult),
    Err(String),
}

/// A Legacy thread's patch end, which it keeps instead of the call's item
/// (protocol/src/protocol.rs:3887-3913).
#[derive(Deserialize)]
struct PatchEnd {
    call_id: NativeId,
    /// Empty in older rollouts.
    #[serde(default)]
    turn_id: String,
    /// Absent before Codex wrote it beside `success`.
    status: Option<ItemStatus>,
    /// Whether the patch applied, all that older rollouts say (`rust-v0.100.0`
    /// protocol/src/protocol.rs:2222-2238).
    success: Option<bool>,
}

/// Who an MCP call reached, which a Legacy end spells in `snake_case` and an item in `camelCase`
/// (protocol/src/items.rs:454-497).
#[derive(Default, Deserialize)]
struct McpAttribution {
    #[serde(alias = "connectorId")]
    connector_id: Option<Box<str>>,
    /// A command item's plugin too.
    #[serde(alias = "pluginId")]
    plugin_id: Option<Box<str>>,
    #[serde(alias = "appName")]
    app_name: Option<Box<str>>,
    #[serde(alias = "actionName")]
    action_name: Option<Box<str>>,
    #[serde(alias = "linkId")]
    link_id: Option<Box<str>>,
    #[serde(alias = "readOnlyHint")]
    read_only_hint: Option<bool>,
}

/// An MCP server's `CallToolResult`; only whether it reports an error is read
/// (protocol/src/mcp.rs:349-362).
#[derive(Deserialize)]
struct CallToolResult {
    #[serde(rename = "isError")]
    is_error: Option<bool>,
}

#[derive(Deserialize)]
#[expect(clippy::struct_field_names, reason = "Codex names the fields")]
struct Completed {
    turn_id: NativeId,
    item: TurnItem,
    started_at_ms: Option<i64>,
    completed_at_ms: Option<i64>,
}

impl Completed {
    /// How long the item's work took: its own `duration`, else from its start to its completion.
    fn duration(&self) -> Option<Duration> {
        let start = self.started_at_ms.and_then(codex_time);
        let end = self.completed_at_ms.and_then(codex_time);
        self.item.duration.or_else(|| (end? - start?).to_std().ok())
    }
}

/// A turn item, which Codex tags with its `TurnItem` variant's name. A tool item's `id` is its
/// call's.
#[derive(Deserialize)]
struct TurnItem {
    #[serde(rename = "type")]
    kind: ItemKind,
    id: Option<NativeId>,
    status: Option<ItemStatus>,
    /// An MCP tool call's server.
    server: Option<String>,
    arguments: Option<serde_json::Value>,
    /// An MCP, dynamic or agent tool call's tool.
    tool: Option<String>,
    namespace: Option<String>,
    /// An extension item's kind (`web.search`), which names its tool, or a subagent activity's
    /// (`started`).
    #[serde(rename = "kind")]
    extension_kind: Option<String>,
    /// The subagent thread a `SubAgentActivity` item is about, which no other item carries
    /// (protocol/src/items.rs:368-377).
    agent_thread_id: Option<NativeId>,
    /// A command's argv: Codex runs a model's command line as `[shell, "-lc", line]`.
    command: Option<Vec<String>>,
    /// A command's exit code.
    exit_code: Option<i32>,
    /// An MCP call's `{message}` or a dynamic call's text (protocol/src/items.rs:299-319,
    /// 457-513).
    error: Option<serde_json::Value>,
    /// How long an MCP, dynamic or command call's work took.
    duration: Option<Duration>,
    #[serde(flatten)]
    attribution: McpAttribution,
    /// The threads an agent call addressed: a `spawn_agent`'s is the one it started.
    receiver_thread_ids: Option<Vec<NativeId>>,
    /// A command's output (protocol/src/items.rs:279-281).
    aggregated_output: Option<String>,
    /// A patch's output (protocol/src/items.rs:427-432).
    stdout: Option<String>,
    stderr: Option<String>,
    /// A dynamic call's output (protocol/src/items.rs:307-309).
    content_items: Option<serde_json::Value>,
    /// An MCP call's result (protocol/src/items.rs:488-490), or an image generation's image
    /// (ext/items/src/lib.rs:21-25).
    result: Option<serde_json::Value>,
    /// A web search's results (ext/items/src/web_search.rs:17-22).
    results: Option<serde_json::Value>,
}

impl TurnItem {
    /// Whether its kind records a call's outcome, which its `core_codex_tool_call_item` row holds:
    /// a command's, patch's, MCP, dynamic or agent call's.
    const fn has_outcome(&self) -> bool {
        match self.kind {
            ItemKind::CommandExecution
            | ItemKind::FileChange
            | ItemKind::McpToolCall
            | ItemKind::DynamicToolCall
            | ItemKind::CollabAgentToolCall => true,
            ItemKind::WebSearch
            | ItemKind::ImageView
            | ItemKind::ImageGeneration
            | ItemKind::Extension
            | ItemKind::SubAgentActivity
            | ItemKind::Other => false,
        }
    }

    /// The tool its call ran: the one it names, else its kind's; none for a kind with no tool of
    /// its own.
    fn tool_name(&self) -> Option<&str> {
        if let Some(tool) = self.tool.as_deref().or(self.extension_kind.as_deref()) {
            return Some(tool);
        }
        match self.kind {
            ItemKind::CommandExecution => Some("exec_command"),
            ItemKind::FileChange => Some("apply_patch"),
            ItemKind::ImageView => Some("view_image"),
            ItemKind::McpToolCall
            | ItemKind::DynamicToolCall
            | ItemKind::CollabAgentToolCall
            | ItemKind::WebSearch
            | ItemKind::ImageGeneration
            | ItemKind::Extension
            | ItemKind::SubAgentActivity
            | ItemKind::Other => None,
        }
    }

    /// The byte length of the output its kind records, else of its error, as text when it is a
    /// string and as JSON otherwise; none for an item that records none, such as an `ImageView`,
    /// which holds only its path (protocol/src/items.rs:395-402).
    fn result_size_bytes(&self) -> Option<u64> {
        let text_len = |value: &serde_json::Value| {
            value
                .as_str()
                .map_or_else(|| value.to_string().len(), str::len)
        };
        // An output's length, else its error's.
        let output_len =
            |output: Option<&serde_json::Value>| output.or(self.error.as_ref()).map(text_len);
        let bytes = match self.kind {
            ItemKind::CommandExecution => self.aggregated_output.as_deref().map(str::len),
            ItemKind::FileChange => self.patch_output_len(),
            ItemKind::McpToolCall | ItemKind::ImageGeneration => output_len(self.result.as_ref()),
            ItemKind::DynamicToolCall => output_len(self.content_items.as_ref()),
            ItemKind::WebSearch => output_len(self.results.as_ref()),
            ItemKind::CollabAgentToolCall | ItemKind::ImageView | ItemKind::SubAgentActivity => {
                None
            }
            // An extension's or a later kind's fields aren't fixed, so it takes the first output
            // it records: an extension `web.search` item records `results`.
            ItemKind::Extension | ItemKind::Other => self
                .aggregated_output
                .as_deref()
                .map(str::len)
                .or_else(|| self.patch_output_len())
                .or_else(|| {
                    let output = self.result.as_ref().or(self.content_items.as_ref());
                    output_len(output.or(self.results.as_ref()))
                }),
        };
        u64::try_from(bytes?).ok()
    }

    /// A patch's `stdout` plus `stderr`, when it records either.
    fn patch_output_len(&self) -> Option<usize> {
        match (&self.stdout, &self.stderr) {
            (None, None) => None,
            (stdout, stderr) => {
                Some(stdout.as_deref().map_or(0, str::len) + stderr.as_deref().map_or(0, str::len))
            }
        }
    }

    /// The session a `spawn_agent` call started: the one thread it names
    /// (`core/src/tools/handlers/multi_agents/spawn.rs:185`).
    fn spawned_session_id(&self) -> Option<SessionId> {
        match (self.tool.as_deref(), self.receiver_thread_ids.as_deref()) {
            (Some("spawn_agent"), Some([receiver])) => Some(session(receiver)),
            _ => None,
        }
    }
}

/// A model-level call's item: one that records its outcome writes its `core_codex_tool_call_item`
/// row; any other repeats its response item, so it is skipped.
fn model_level_item(
    record: RowContext<'_>,
    written: Option<DateTime<Utc>>,
    id: &NativeId,
    completed: Completed,
) -> MapOutcome {
    if !completed.item.has_outcome() {
        return if completed.item.extension_kind.as_deref() == Some(SLEEP) {
            MapOutcome::Skipped(REPEATED_SLEEP_CALL)
        } else {
            MapOutcome::Skipped(REPEATED_CALL_ITEM)
        };
    }
    let Some(written) = written else {
        return MapOutcome::Malformed;
    };
    let Some(thread) = capture::ids(record.raw()).session else {
        return MapOutcome::Unmapped;
    };
    let duration = completed.duration();
    let end_time = completed
        .completed_at_ms
        .and_then(codex_time)
        .unwrap_or(written);
    let header = record.header(tool_call(id), end_time, BTreeMap::new());
    let turn_id = Some(turn(&completed.turn_id));
    let item = completed.item;
    // An MCP item's status already says whether its result's `isError` failed it
    // (core/src/mcp_tool_call.rs:1063-1072), so the result isn't read.
    let status = item
        .status
        .map_or(StepStatus::Unknown, ItemStatus::step_status);
    let facet = CodexToolCallItemRow {
        exit_code: item.exit_code,
        spawned_session_id: item.spawned_session_id(),
        ..facet_row(
            header,
            session(&thread),
            turn_id,
            Some(status),
            duration,
            item.attribution,
        )
    };
    mapped(facet_rows(
        facet,
        item.error.as_ref().and_then(error_message),
    ))
}

/// A subagent's start: the `core_codex_tool_call_item` row of the call that spawned it, `call`,
/// naming the session it started, `child`. A multi-agent v2 `spawn_agent` call writes it with
/// the call's id and the child's thread (core/src/tools/handlers/multi_agents_v2/spawn.rs:162-172),
/// while its output names only the task (`{"task_name":…}`), so it is the one record that ties the
/// call to its child. Any later activity is the child's, whose `session_meta` names its parent,
/// and a start whose call a code-mode cell ran has no call row to name its child on.
fn sub_agent_activity(
    record: RowContext<'_>,
    call: &NativeId,
    turn_id: Option<TurnId>,
    end_time: DateTime<Utc>,
    kind: ActivityKind,
    child: &NativeId,
) -> MapOutcome {
    if kind != ActivityKind::Started {
        return MapOutcome::Skipped(CHILD_OWNS_LINK);
    }
    if is_inner_command(call) {
        return MapOutcome::Skipped(INNER_SPAWN_UNLINKED);
    }
    let Some(thread) = capture::ids(record.raw()).session else {
        return MapOutcome::Unmapped;
    };
    let header = record.header(tool_call(call), end_time, BTreeMap::new());
    let facet = CodexToolCallItemRow {
        spawned_session_id: Some(session(child)),
        ..facet_row(
            header,
            session(&thread),
            turn_id,
            None,
            None,
            McpAttribution::default(),
        )
    };
    mapped(vec![CoreRow::CodexToolCallItem(Box::new(facet))])
}

/// A Legacy thread's MCP end line's `core_codex_tool_call_item` row: such a thread keeps no tool
/// items (rollout/src/policy.rs:235-250), so the line alone holds the outcome.
fn mcp_end(record: RowContext<'_>, written: DateTime<Utc>, end: McpEnd) -> MapOutcome {
    let Some(thread) = capture::ids(record.raw()).session else {
        return MapOutcome::Unmapped;
    };
    // The line has no status, so its result's `isError` says whether the call failed.
    let (status, error) = match end.result {
        McpEndResult::Ok(CallToolResult {
            is_error: Some(true),
        }) => (StepStatus::Error, None),
        McpEndResult::Ok(_) => (StepStatus::Ok, None),
        McpEndResult::Err(message) => (StepStatus::Error, Some(message)),
    };
    let header = record.header(tool_call(&end.call_id), written, BTreeMap::new());
    let turn_id = turn_of(end.turn_id.parse().ok(), record.raw());
    let facet = facet_row(
        header,
        session(&thread),
        turn_id,
        Some(status),
        end.duration,
        end.attribution,
    );
    mapped(facet_rows(facet, error.as_deref()))
}

/// A Legacy thread's patch end line's `core_codex_tool_call_item` row, as [`mcp_end`]'s; a line
/// with neither a status nor `success` is malformed.
fn patch_end(record: RowContext<'_>, written: DateTime<Utc>, end: &PatchEnd) -> MapOutcome {
    let status = match (end.status, end.success) {
        (Some(status), _) => status.step_status(),
        (None, Some(true)) => StepStatus::Ok,
        (None, Some(false)) => StepStatus::Error,
        (None, None) => return MapOutcome::Malformed,
    };
    let Some(thread) = capture::ids(record.raw()).session else {
        return MapOutcome::Unmapped;
    };
    let header = record.header(tool_call(&end.call_id), written, BTreeMap::new());
    let turn_id = turn_of(end.turn_id.parse().ok(), record.raw());
    let facet = facet_row(
        header,
        session(&thread),
        turn_id,
        Some(status),
        None,
        McpAttribution::default(),
    );
    mapped(facet_rows(facet, None))
}

/// The `core_codex_tool_call_item` row of a call that ended at its header's `ts` with `status`,
/// taking `duration` and reaching `attribution`, with none of the facts only some lines hold.
fn facet_row(
    header: RowHeader,
    session_id: SessionId,
    turn_id: Option<TurnId>,
    status: Option<StepStatus>,
    duration: Option<Duration>,
    attribution: McpAttribution,
) -> CodexToolCallItemRow {
    let McpAttribution {
        connector_id,
        plugin_id,
        app_name,
        action_name,
        link_id,
        read_only_hint,
    } = attribution;
    CodexToolCallItemRow {
        end_time: header.ts,
        header,
        session_id,
        turn_id,
        status,
        exit_code: None,
        duration_ms: duration_ms(duration),
        error_fingerprint: None,
        connector_id,
        plugin_id,
        app_name,
        action_name,
        link_id,
        read_only_hint,
        spawned_session_id: None,
        result_size_bytes: None,
    }
}

/// `facet`'s row, with a fingerprint and the template of `error`'s message when it failed.
fn facet_rows(facet: CodexToolCallItemRow, error: Option<&str>) -> Vec<CoreRow> {
    FallibleRow::CodexToolCallItem(facet).rows(&CODEX, || error.and_then(message_template))
}

/// `duration` in whole milliseconds; none for a zero, which Codex writes for an error or a
/// decline (core/src/tools/events.rs:538-557).
fn duration_ms(duration: Option<Duration>) -> Option<u64> {
    u64::try_from(duration.filter(|duration| !duration.is_zero())?.as_millis()).ok()
}

/// An instant Codex writes in milliseconds, which writes 0 for one it doesn't know.
fn codex_time(ms: i64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ms).filter(|_| ms > 0)
}

/// The message of an MCP or dynamic call's `error`.
fn error_message(error: &serde_json::Value) -> Option<&str> {
    error.as_str().or_else(|| error.get("message")?.as_str())
}

/// A tool item's status (protocol/src/items.rs:206-213, 290-296, 321-365, 499-506).
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ItemStatus {
    /// An MCP call spells it `inProgress`.
    #[serde(alias = "inProgress")]
    InProgress,
    Completed,
    Failed,
    Declined,
    /// An agent call's.
    Interrupted,
    #[serde(other)]
    Other,
}

impl ItemStatus {
    /// The step status it records.
    const fn step_status(self) -> StepStatus {
        match self {
            Self::Completed => StepStatus::Ok,
            Self::Failed => StepStatus::Error,
            Self::Declined => StepStatus::Denied,
            Self::Interrupted => StepStatus::Cancelled,
            Self::InProgress | Self::Other => StepStatus::Unknown,
        }
    }
}

/// Maps rollout tool calls to `core_tool_call`, `core_content_tool_io` and, for a bash command
/// line, `core_tool_call_shell` rows, their outputs to `core_tool_call_end` and
/// `core_content_tool_results` rows, their items and Legacy end lines to
/// `core_codex_tool_call_item` rows, inner commands to child `core_tool_call`,
/// `core_tool_call_end`, `core_tool_call_shell` and `core_codex_tool_call_item` rows, with
/// `core_content_tool_io` and `core_content_tool_results` for inner MCP arguments and results
/// when present, and rollbacks to `core_session_event` rows.
pub(super) struct RolloutNormalizer(Identity);

impl RolloutNormalizer {
    pub(super) fn new() -> Self {
        Self(Identity::new(
            inventory::TOOLS_ROLLOUT,
            [Arc::clone(&inventory::ROLLOUT_KINDS)],
        ))
    }
}

impl Normalizer for RolloutNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        15
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let raw = record.raw();
        let RawSignal::Log(log) = &raw.signal else {
            return MapOutcome::Malformed;
        };
        if raw.resource.contains_key(INHERITED_BY.as_str()) {
            return MapOutcome::Skipped(COPIED_HISTORY);
        }
        let Ok(line) = serde_json::from_str::<Line>(&log.body) else {
            return MapOutcome::Malformed;
        };
        // Each line that maps looks up its thread, which parses the line again, so a skipped
        // line never does.
        match line {
            Line::ResponseItem {
                timestamp: Some(written),
                payload: Item::FunctionCall(call) | Item::CustomToolCall(call),
            } => model_call(record, written, call),
            Line::ResponseItem {
                payload: Item::FunctionCallOutput(Output { call_id: None, .. }),
                ..
            } => MapOutcome::Skipped(STANDALONE_OUTPUT),
            Line::ResponseItem {
                timestamp: Some(written),
                payload:
                    Item::FunctionCallOutput(Output {
                        call_id: Some(call_id),
                        output,
                        internal_chat_message_metadata_passthrough: passthrough,
                    })
                    | Item::CustomToolCallOutput(Output {
                        call_id: Some(call_id),
                        output,
                        internal_chat_message_metadata_passthrough: passthrough,
                    }),
            } => call_end(record, written, &call_id, output, passthrough),
            Line::EventMsg {
                timestamp,
                payload: Event::ItemCompleted(completed),
                ..
            } => item_completed(record, timestamp, *completed),
            Line::EventMsg {
                timestamp: Some(written),
                payload: Event::McpToolCallEnd(end),
                ..
            } => mcp_end(record, written, *end),
            Line::EventMsg {
                timestamp: Some(written),
                payload: Event::PatchApplyEnd(end),
                ..
            } => patch_end(record, written, &end),
            Line::EventMsg {
                timestamp: Some(written),
                ordinal,
                payload: Event::ThreadRolledBack { num_turns },
            } => rollback(record, written, ordinal, num_turns),
            Line::EventMsg {
                timestamp: Some(written),
                payload: Event::SubAgentActivity(event),
                ..
            } => {
                let turn_id = turn_of(None, record.raw());
                let end_time = event.occurred_at_ms.and_then(codex_time).unwrap_or(written);
                sub_agent_activity(
                    record,
                    &event.event_id,
                    turn_id,
                    end_time,
                    event.kind,
                    &event.agent_thread_id,
                )
            }
            // Codex writes every rollout line with its time, and a custom tool's output with its
            // call (protocol/src/models.rs:1217-1221), so a line without them is broken.
            Line::ResponseItem {
                timestamp: None, ..
            }
            | Line::ResponseItem {
                payload: Item::CustomToolCallOutput(Output { call_id: None, .. }),
                ..
            }
            | Line::EventMsg {
                timestamp: None,
                payload:
                    Event::ThreadRolledBack { .. }
                    | Event::McpToolCallEnd(_)
                    | Event::PatchApplyEnd(_)
                    | Event::SubAgentActivity(_),
                ..
            } => MapOutcome::Malformed,
        }
    }
}

/// A model-level call's turn item, which repeats its response item (protocol/src/items.rs:395-403;
/// core/src/event_mapping.rs:243-270).
const REPEATED_CALL_ITEM: SkipRule = SkipRule {
    name: RuleName::new("repeated_call_item"),
    source: "core/src/tools/events.rs:560-604",
    record: SkippedRecord::Copy,
};

/// A function call output that answers no call: a client's tool output that starts a turn, a
/// client's untrusted context, which Codex 0.169.0 writes as one by default, or a chunk of an
/// approved plan Codex injects when it can't attach the plan's file. The conversation module writes
/// the last two as injected user messages.
const STANDALONE_OUTPUT: SkipRule = SkipRule {
    name: RuleName::new("standalone_output"),
    source: "0.169.0: app-server/src/request_processors/turn_processor.rs:658-669; \
             context-fragments/src/additional_context.rs:34-46; \
             core/src/state/additional_context.rs:98-103; core/src/session/approved_plan.rs:88-98",
    record: SkippedRecord::NothingToWrite,
};

/// The extension kind of a `clock.sleep` call's item.
const SLEEP: &str = "clock.sleep";

/// A sleep's turn item, which a Legacy rollout keeps for its history view: its id is the
/// `clock.sleep` call's and its duration the call's argument, so the call's response items
/// already record it.
const REPEATED_SLEEP_CALL: SkipRule = SkipRule {
    name: RuleName::new("repeated_sleep_call"),
    source: "core/src/tools/handlers/sleep.rs:103-106; rollout/src/policy.rs:237-243",
    record: SkippedRecord::Copy,
};

/// An inner command a permission decision declined, whose item records no outcome: its rows are
/// the decision's (`tools::otel`), since the command never ran.
const DECLINED_BY_DECISION: SkipRule = SkipRule {
    name: RuleName::new("declined_by_decision"),
    source: "otel/src/events/session_telemetry.rs:1196-1224",
    record: SkippedRecord::Copy,
};

/// A subagent's start whose `spawn_agent` call a code-mode cell ran (`exec-…`): a multi-agent v2
/// spawn writes its item only to analytics, so no row holds that call and the spawn stays
/// unlinked, while the child's `session_meta` still names its parent.
const INNER_SPAWN_UNLINKED: SkipRule = SkipRule {
    name: RuleName::new("inner_spawn_unlinked"),
    source: "core/src/tools/code_mode/delegate.rs:323; \
             core/src/tools/handlers/multi_agents_v2/spawn.rs:69-87",
    record: SkippedRecord::NothingToWrite,
};

/// A line's own turn `own`, else the latest started one.
fn turn_of(own: Option<NativeId>, raw: &RawRecord) -> Option<TurnId> {
    own.or_else(|| raw.resource.get(TURN_ID.as_str())?.parse().ok())
        .map(|id| turn(&id))
}

fn mapped(rows: Vec<CoreRow>) -> MapOutcome {
    MapOutcome::Mapped(MappedRows::new(rows).expect("a tool line maps to a row"))
}

/// A model-level call's `core_tool_call` row, its arguments, and an `exec_command` call's
/// `core_tool_call_shell` row.
fn model_call(record: RowContext<'_>, written: DateTime<Utc>, call: Call) -> MapOutcome {
    let Some(thread) = capture::ids(record.raw()).session else {
        return MapOutcome::Unmapped;
    };
    let turn_id = turn_of(
        call.internal_chat_message_metadata_passthrough
            .and_then(|passthrough| passthrough.turn_id),
        record.raw(),
    );
    let step = step(
        session(&thread),
        turn_id,
        written,
        None,
        StepStatus::Unknown,
    );
    let ToolOrigin {
        kind,
        server,
        namespace,
    } = ToolOrigin::new(call.namespace.as_deref(), call.name.as_str());
    let category = category(call.namespace.as_deref(), call.name.as_str(), kind);
    let requested_agent_type = (kind == ToolKind::Subagent)
        .then(|| serde_json::from_str::<SpawnAgentArgs>(&call.arguments).ok())
        .flatten()
        .and_then(SpawnAgentArgs::run_agent_type);
    let id = tool_call(&call.call_id);
    let shell = runs_bash(call.namespace.as_deref(), call.name.as_str())
        .then(|| serde_json::from_str::<ExecCommandArgs>(&call.arguments).ok())
        .flatten()
        .map(|args| {
            let header = record.header(id, step.start_time, BTreeMap::new());
            CoreRow::ToolCallShell(Box::new(shell_row(header, step.session_id, &args.cmd)))
        });
    let mut attributes = BTreeMap::new();
    if call.name.as_str() == "apply_patch" {
        let paths = patch_paths(&call.arguments);
        if !paths.is_empty() {
            attributes.insert(
                PATCH_PATHS.to_owned(),
                serde_json::to_string(&paths).expect("strings serialize"),
            );
        }
    }
    let arguments_size_bytes = Some(call.arguments.len() as u64);
    let arguments_digest = Some(ArgumentsDigest::of(&call.arguments));
    let content = ContentToolIoRow {
        header: record.header(id, step.start_time, BTreeMap::new()),
        session_id: step.session_id,
        arguments: call.arguments.into(),
        secrets: Box::default(),
    };
    let mut rows = vec![
        CoreRow::ToolCall(Box::new(ToolCallRow {
            header: record.header(id, step.start_time, attributes),
            step,
            native_id: call.call_id,
            name: call.name,
            kind,
            category,
            server,
            codex_namespace: namespace,
            skill_name: None,
            requested_agent_type,
            arguments_size_bytes,
            arguments_digest,
        })),
        CoreRow::ContentToolIo(Box::new(content)),
    ];
    rows.extend(shell);
    mapped(rows)
}

/// The command line of a command's argv `[shell, "-c" | "-lc", line]`, as Codex runs every
/// command a model writes (`core/src/tools/handlers/unified_exec.rs`); `None` for another argv.
fn command_line(argv: &[String]) -> Option<&str> {
    match argv {
        [_, flag, line] if matches!(flag.as_str(), "-c" | "-lc") => Some(line),
        _ => None,
    }
}

/// Call `call_id`'s `core_tool_call_end` row and its result `output`, under the call's
/// `event_id`. The rollout drops the output's `success`, so the end's status is unknown.
fn call_end(
    record: RowContext<'_>,
    end_time: DateTime<Utc>,
    call_id: &NativeId,
    output: serde_json::Value,
    passthrough: Option<Passthrough>,
) -> MapOutcome {
    let Some(thread) = capture::ids(record.raw()).session else {
        return MapOutcome::Unmapped;
    };
    let session_id = session(&thread);
    let turn_id = turn_of(
        passthrough.and_then(|passthrough| passthrough.turn_id),
        record.raw(),
    );
    let id = tool_call(call_id);
    let result: Box<str> = match output {
        serde_json::Value::String(text) => text.into(),
        items => items.to_string().into(),
    };
    mapped(vec![
        CoreRow::ToolCallEnd(Box::new(ToolCallEndRow {
            header: record.header(id, end_time, BTreeMap::new()),
            session_id,
            turn_id,
            end_time,
            status: StepStatus::Unknown,
            result_size_bytes: u64::try_from(result.len()).ok(),
            spawned_session_id: None,
            spawned_agent_type: None,
            exit_code: None,
            error_fingerprint: None,
        })),
        CoreRow::ContentToolResults(Box::new(ContentToolResultRow {
            header: record.header(id, end_time, BTreeMap::new()),
            session_id,
            result,
            secrets: Box::default(),
        })),
    ])
}

/// A completed item's rows: an inner command's (`exec-…`) or a model-level call's.
fn item_completed(
    record: RowContext<'_>,
    written: Option<DateTime<Utc>>,
    mut completed: Completed,
) -> MapOutcome {
    let Some(id) = completed.item.id.take() else {
        return MapOutcome::Malformed;
    };
    if matches!(completed.item.kind, ItemKind::SubAgentActivity) {
        let (Some(written), Some(child)) = (written, completed.item.agent_thread_id.take()) else {
            return MapOutcome::Malformed;
        };
        let end_time = completed
            .completed_at_ms
            .and_then(codex_time)
            .unwrap_or(written);
        let kind = completed
            .item
            .extension_kind
            .as_deref()
            .and_then(|kind| kind.parse().ok())
            .unwrap_or(ActivityKind::Other);
        let turn_id = Some(turn(&completed.turn_id));
        return sub_agent_activity(record, &id, turn_id, end_time, kind, &child);
    }
    if is_inner_command(&id) {
        inner_command(record, written, id, completed)
    } else {
        model_level_item(record, written, &id, completed)
    }
}

/// An inner command's child `core_tool_call` row, its `core_tool_call_end` row with a failure's
/// template, when its argv runs a bash command line its `core_tool_call_shell` row and, when its
/// item records its outcome or an output, its `core_codex_tool_call_item` row. MCP arguments
/// and results, when present, add `core_content_tool_io` and `core_content_tool_results`.
/// A link supplies the parent call. A declined command's call and end come from its OTel
/// decision, so it writes only its item row.
fn inner_command(
    record: RowContext<'_>,
    written: Option<DateTime<Utc>>,
    id: NativeId,
    completed: Completed,
) -> MapOutcome {
    let Some(written) = written else {
        return MapOutcome::Malformed;
    };
    let Some(thread) = capture::ids(record.raw()).session else {
        return MapOutcome::Unmapped;
    };
    let duration = completed.duration();
    let end = completed.completed_at_ms.and_then(codex_time);
    // Codex writes the line after the command completed, so a missing start is the completion.
    let start = completed
        .started_at_ms
        .and_then(codex_time)
        .or(end)
        .unwrap_or(written);
    let event_id = tool_call(&id);
    let session_id = session(&thread);
    let turn_id = Some(turn(&completed.turn_id));
    let end_time = end.unwrap_or(written);
    let mut item = completed.item;
    let spawned_session_id = item.spawned_session_id();

    // The end holds the status and exit code, so the item row holds the rest, and the spawned
    // session too: the item row's turn and child prove the launch (`turn_cost_associations`).
    // The output went to the cell, not the model, so its size stays off the end, which tool
    // context shares by.
    let result_size_bytes = item.result_size_bytes();
    let facet = (item.has_outcome() || result_size_bytes.is_some()).then(|| {
        let header = record.header(event_id, end_time, BTreeMap::new());
        let attribution = std::mem::take(&mut item.attribution);
        CodexToolCallItemRow {
            spawned_session_id,
            result_size_bytes,
            ..facet_row(header, session_id, turn_id, None, duration, attribution)
        }
    });
    let status = match item.status {
        Some(ItemStatus::Declined) => {
            return facet.map_or(MapOutcome::Skipped(DECLINED_BY_DECISION), |facet| {
                mapped(facet_rows(facet, None))
            });
        }
        status => status.map_or(StepStatus::Unknown, ItemStatus::step_status),
    };

    let Some(name) = item.tool_name() else {
        return MapOutcome::Unmapped;
    };
    let Ok(name) = name.parse::<ToolName>() else {
        return MapOutcome::Malformed;
    };
    let origin = ToolOrigin::new(item.namespace.as_deref(), name.as_str());
    let server = item.server.take().map(Into::into).or(origin.server);
    let kind = if matches!(item.kind, ItemKind::McpToolCall) || server.is_some() {
        ToolKind::Mcp
    } else {
        origin.kind
    };
    let namespace = origin.namespace;
    let category = item_category(&item.kind, item.namespace.as_deref(), name.as_str(), kind);
    // The item that completes a command is its only record, so it also writes the end.
    let end_fact = ToolCallEndRow {
        header: record.header(event_id, end_time, BTreeMap::new()),
        session_id,
        turn_id,
        end_time,
        status,
        result_size_bytes: None,
        spawned_session_id,
        spawned_agent_type: None,
        exit_code: item.exit_code,
        error_fingerprint: None,
    };
    let mut call = ToolCallRow {
        header: record.header(event_id, start, BTreeMap::new()),
        step: step(session_id, turn_id, start, end, status),
        native_id: id,
        name,
        kind,
        category,
        server,
        codex_namespace: namespace,
        skill_name: None,
        requested_agent_type: None,
        arguments_size_bytes: None,
        arguments_digest: None,
    };
    let mut rows = Vec::new();
    if kind == ToolKind::Mcp {
        append_mcp_content(&mut rows, record, &mut call, end_time, &item);
    }
    rows.push(CoreRow::ToolCall(Box::new(call)));
    rows.extend(FallibleRow::ToolCallEnd(end_fact).rows(&CODEX, || {
        item.error
            .as_ref()
            .and_then(error_message)
            .and_then(message_template)
    }));
    rows.extend(item.command.as_deref().and_then(command_line).map(|line| {
        let header = record.header(event_id, start, BTreeMap::new());
        CoreRow::ToolCallShell(Box::new(shell_row(header, session_id, line)))
    }));
    rows.extend(facet.map(|facet| CoreRow::CodexToolCallItem(Box::new(facet))));
    mapped(rows)
}

fn append_mcp_content(
    rows: &mut Vec<CoreRow>,
    record: RowContext<'_>,
    call: &mut ToolCallRow,
    end_time: DateTime<Utc>,
    item: &TurnItem,
) {
    let event_id = call.header.event_id;
    let session_id = call.step.session_id;
    if let Some(input) = &item.arguments {
        let arguments = input.to_string();
        call.arguments_size_bytes = Some(arguments.len() as u64);
        call.arguments_digest = Some(ArgumentsDigest::of(&arguments));
        rows.push(CoreRow::ContentToolIo(Box::new(ContentToolIoRow {
            header: record.header(event_id, call.step.start_time, BTreeMap::new()),
            session_id,
            arguments: arguments.into(),
            secrets: Box::default(),
        })));
    }
    if let Some(result) = &item.result {
        rows.push(CoreRow::ContentToolResults(Box::new(
            ContentToolResultRow {
                header: record.header(event_id, end_time, BTreeMap::new()),
                session_id,
                result: result.to_string().into(),
                secrets: Box::default(),
            },
        )));
    }
}

/// A rollback's `rewind` session event. A rollback names no id of its own, so its line does: by
/// its number `ordinal` in the thread, or by its place in the file, since only a paginated thread
/// numbers its lines.
fn rollback(
    record: RowContext<'_>,
    written: DateTime<Utc>,
    ordinal: Option<u64>,
    num_turns: u32,
) -> MapOutcome {
    let line = match ordinal {
        Some(ordinal) => ordinal.to_string().parse::<NativeId>().ok(),
        None => position(record.raw()),
    };
    let (Some(thread), Some(line)) = (capture::ids(record.raw()).session, line) else {
        return MapOutcome::Unmapped;
    };
    let id = EventId::derive_in(
        CoreTable::SessionEvent,
        Owner::Harness(&CODEX),
        &[&thread, &line],
    );
    let attributes = BTreeMap::from([("codex.num_turns".to_owned(), num_turns.to_string())]);
    mapped(vec![CoreRow::SessionEvent(Box::new(SessionEventRow {
        header: record.header(id, written, attributes),
        session_id: session(&thread),
        turn_id: None,
        kind: "rewind".parse().expect("a valid kind"),
        title: None,
    }))])
}

/// The files an `apply_patch` call adds, deletes, updates or moves to, in order and each once,
/// as the patch spells them (`AgentsView` #1901). The patch is the JSON arguments' `patch`, or
/// the free-text input itself.
fn patch_paths(arguments: &str) -> Vec<String> {
    const MARKERS: [&str; 4] = [
        "*** Add File: ",
        "*** Delete File: ",
        "*** Update File: ",
        "*** Move to: ",
    ];
    let patch = match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(json) => json["patch"].as_str().unwrap_or_default().to_owned(),
        Err(_) if arguments.contains("*** Begin Patch") => arguments.to_owned(),
        Err(_) => String::new(),
    };
    let mut paths: Vec<String> = Vec::new();
    for line in patch.lines() {
        if let Some(path) = MARKERS.iter().find_map(|marker| line.strip_prefix(marker))
            && let path = path.trim()
            && !path.is_empty()
            && !paths.iter().any(|seen| seen == path)
        {
            paths.push(path.to_owned());
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use scry_pipeline::envelope::{FILE, OFFSET};
    use scry_schema::{AgentType, ShellParseStatus, SkillName, ToolCallShellRow, ToolCategory};

    use super::*;
    use crate::ROLLOUT;
    use scry_pipeline::RecordOutcome;

    use crate::normalize::inventory::COPY;
    use crate::normalize::inventory::tests::outcome;
    use crate::normalize::tools::tests::{at, log, map_outcome, rows};
    use crate::test_rows::{THREAD, native};

    fn file() -> String {
        format!("/codex-home/sessions/2026/10/01/rollout-2026-10-01T00-00-00-{THREAD}.jsonl")
    }

    /// A rollout line the agent read at a time after Codex wrote it.
    fn line(body: &str, resource: &[(&str, &str)]) -> scry_pipeline::RawRecord {
        log(ROLLOUT, at(30), "", body, resource, &[(FILE, &file())])
    }

    // `metadata` is dropped as replay state, but its compaction marker is a gap, kept.
    #[test]
    fn a_lines_compaction_output_marker_is_kept_as_an_extra_field() {
        let record = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","payload":{"type":"message","id":"msg-1","role":"assistant","content":[{"type":"output_text","text":"Summary."}]},"metadata":{"compaction_output":true,"user_input_order":3}}"#,
            &[(TURN_ID.as_str(), "turn-1")],
        );
        let extra: Vec<String> = scry_pipeline::Harness::normalizers(&crate::Codex::default())
            .iter()
            .filter_map(|normalizer| {
                scry_pipeline::Normalized::new(normalizer.as_ref(), &record).counted
            })
            .flat_map(|counted| counted.extra_fields)
            .map(|field| field.path)
            .collect();
        assert_eq!(extra, ["metadata.compaction_output"]);
    }

    #[test]
    fn a_kind_maps_exactly_when_it_is_listed_as_read() {
        let response = |payload: &str| {
            format!(
                r#"{{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","payload":{payload}}}"#
            )
        };
        // Each turn item with the fields Codex writes for its kind (protocol/src/items.rs).
        let item = |kind: &str, fields: &str| {
            format!(
                r#"{{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{{"type":"item_completed","turn_id":"turn-1","item":{{"type":"{kind}","id":"exec-1","status":"completed"{fields}}},"started_at_ms":1,"completed_at_ms":2}}}}"#
            )
        };
        let call = |kind: &str| {
            response(&format!(
                r#"{{"type":"{kind}","call_id":"call_1","name":"exec","arguments":"{{}}"}}"#
            ))
        };
        let output = |kind: &str| {
            response(&format!(
                r#"{{"type":"{kind}","call_id":"call_1","output":"ok"}}"#
            ))
        };
        let mut cases = vec![
            (
                "response_item/function_call".to_owned(), call("function_call")),
            (
                "response_item/custom_tool_call".to_owned(), call("custom_tool_call")),
            (
                "response_item/local_shell_call".to_owned(), call("local_shell_call")),
            (
                "response_item/function_call_output".to_owned(), output("function_call_output")),
            (
                "response_item/custom_tool_call_output".to_owned(), output("custom_tool_call_output")),
            (
                "event_msg/thread_rolled_back".to_owned(),
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","ordinal":12,"payload":{"type":"thread_rolled_back","num_turns":1}}"#.to_owned(),
            ),
            (
                "event_msg/mcp_tool_call_end".to_owned(),
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"mcp_tool_call_end","call_id":"call_1","invocation":{"server":"linear","tool":"get_issue"},"duration":{"secs":0,"nanos":0},"result":{"Err":"no"}}}"#.to_owned(),
            ),
            (
                "event_msg/patch_apply_end".to_owned(),
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"patch_apply_end","call_id":"call_1","stdout":"","stderr":"","success":true,"status":"completed"}}"#.to_owned(),
            ),
        ];
        for (kind, fields) in [
            ("CommandExecution", ""),
            ("FileChange", ""),
            ("McpToolCall", r#","server":"linear","tool":"get_issue""#),
            ("DynamicToolCall", r#","tool":"lookup""#),
            ("CollabAgentToolCall", r#","tool":"spawn_agent""#),
            ("WebSearch", ""),
            ("ImageView", ""),
            ("ImageGeneration", ""),
            ("Extension", r#","kind":"web.search""#),
        ] {
            cases.push((
                format!("event_msg/item_completed/{kind}"),
                item(kind, fields),
            ));
        }
        for (kind, body) in cases {
            let outcome = map_outcome(
                &RolloutNormalizer::new(),
                &line(&body, &[(TURN_ID.as_str(), "turn-1")]),
            );
            assert_eq!(
                matches!(outcome, MapOutcome::Mapped(_)),
                ReadKind::ALL
                    .iter()
                    .any(|read| read.as_str() == kind.as_str()),
                "{kind}: {outcome:?}"
            );
        }
    }

    #[test]
    fn a_model_level_call_takes_its_own_turn_and_shares_its_id_with_its_arguments() {
        let raw = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","ordinal":7,"type":"response_item","payload":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"get_issue","namespace":"mcp__linear","arguments":"{\"id\":\"A-1\"}","internal_chat_message_metadata_passthrough":{"turn_id":"turn-1"}}}"#,
            &[(TURN_ID.as_str(), "turn-0")],
        );
        let [CoreRow::ToolCall(call), CoreRow::ContentToolIo(content)] =
            &rows(&RolloutNormalizer::new(), &raw)[..]
        else {
            panic!("a tool call and its content");
        };
        assert_eq!(call.header.event_id, tool_call(&native("call_1")));
        assert_eq!(content.header.event_id, call.header.event_id);
        assert_eq!(call.step.session_id, session(&native(THREAD)));
        assert_eq!(call.step.turn_id, Some(turn(&native("turn-1"))));
        assert_eq!(
            (call.step.start_time, call.header.ts, content.header.ts),
            (at(5), at(5), at(5)),
            "the line's own time"
        );
        assert_eq!(
            (call.kind, call.server.as_deref()),
            (ToolKind::Mcp, Some("linear"))
        );
        assert_eq!(&*content.arguments, r#"{"id":"A-1"}"#);
        assert_eq!(call.arguments_size_bytes, Some(12));
        assert_eq!(
            call.arguments_digest,
            Some(ArgumentsDigest::of(&content.arguments))
        );
    }

    #[test]
    fn a_call_in_a_namespace_of_its_own_keeps_it() {
        let raw = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","payload":{"type":"function_call","call_id":"call_3","name":"spawn_agent","namespace":"collaboration","arguments":"{}"}}"#,
            &[(TURN_ID.as_str(), "turn-2")],
        );
        let [CoreRow::ToolCall(call), _] = &rows(&RolloutNormalizer::new(), &raw)[..] else {
            panic!("a tool call and its content");
        };
        assert_eq!(
            (call.kind, call.codex_namespace.as_deref()),
            (ToolKind::Subagent, Some("collaboration"))
        );
        // Arguments with no `agent_type` ask for the default.
        assert_eq!(
            call.requested_agent_type.as_ref().map(AgentType::as_str),
            Some("default")
        );
    }

    #[test]
    fn a_spawn_agent_call_names_the_subagent_type_it_asks_for() {
        // Codex trims the type and spawns the default for a blank one; only `spawn_agent` asks.
        let cases = [
            ("spawn_agent", "explorer", Some("explorer")),
            ("spawn_agent", " explorer ", Some("explorer")),
            ("spawn_agent", " ", Some("default")),
            ("exec_command", "explorer", None),
        ];
        for (name, agent_type, expected) in cases {
            let arguments =
                serde_json::json!({ "message": "Look.", "cmd": "ls", "agent_type": agent_type });
            let body = serde_json::json!({
                "timestamp": "2026-10-01T00:00:05.000Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "call_id": "call_4",
                    "name": name,
                    "arguments": arguments.to_string(),
                },
            });
            let raw = line(&body.to_string(), &[(TURN_ID.as_str(), "turn-2")]);
            let Some(CoreRow::ToolCall(call)) = rows(&RolloutNormalizer::new(), &raw)
                .into_iter()
                .find(|row| matches!(row, CoreRow::ToolCall(_)))
            else {
                panic!("a tool call");
            };
            assert_eq!(
                (
                    call.requested_agent_type.as_ref().map(AgentType::as_str),
                    call.skill_name.as_ref().map(SkillName::as_str)
                ),
                (expected, None),
                "{name} asking for {agent_type:?}"
            );
        }
    }

    #[test]
    fn a_typeless_spawn_runs_the_default_role_unless_it_forks() {
        // v1 forks only with `fork_context`; v2, which names a task, unless `fork_turns` is `none`.
        let cases = [
            (serde_json::json!({ "message": "Look." }), Some("default")),
            (
                serde_json::json!({ "message": "Look.", "fork_context": true }),
                None,
            ),
            (
                serde_json::json!({ "message": "Look.", "task_name": "scan" }),
                None,
            ),
            (
                serde_json::json!({ "message": "Look.", "task_name": "scan", "fork_turns": "all" }),
                None,
            ),
            (
                serde_json::json!({ "message": "Look.", "task_name": "scan", "fork_turns": " None " }),
                Some("default"),
            ),
            (
                serde_json::json!({ "message": "Look.", "task_name": "scan", "agent_type": "explorer" }),
                Some("explorer"),
            ),
        ];
        for (arguments, expected) in cases {
            let body = serde_json::json!({
                "timestamp": "2026-10-01T00:00:05.000Z",
                "type": "response_item",
                "payload": {
                    "type": "function_call",
                    "call_id": "call_5",
                    "name": "spawn_agent",
                    "arguments": arguments.to_string(),
                },
            });
            let raw = line(&body.to_string(), &[(TURN_ID.as_str(), "turn-2")]);
            let Some(CoreRow::ToolCall(call)) = rows(&RolloutNormalizer::new(), &raw)
                .into_iter()
                .find(|row| matches!(row, CoreRow::ToolCall(_)))
            else {
                panic!("a tool call");
            };
            assert_eq!(
                call.requested_agent_type.as_ref().map(AgentType::as_str),
                expected,
                "{arguments}"
            );
        }
    }

    #[test]
    fn an_apply_patch_call_names_its_files() {
        let raw = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"call_2","name":"apply_patch","input":"*** Begin Patch\n*** Update File: src/a.rs\n*** Move to: src/b.rs\n*** Add File: notes.txt\n+x\n*** Update File: src/a.rs\n*** End Patch\n"}}"#,
            &[(TURN_ID.as_str(), "turn-2")],
        );
        let [CoreRow::ToolCall(call), _] = &rows(&RolloutNormalizer::new(), &raw)[..] else {
            panic!("a tool call and its content");
        };
        assert_eq!(
            call.header.attributes[PATCH_PATHS],
            r#"["src/a.rs","src/b.rs","notes.txt"]"#
        );
        // A line that names no turn takes the latest started one.
        assert_eq!(call.step.turn_id, Some(turn(&native("turn-2"))));
    }

    #[test]
    fn patch_paths_read_a_json_patch_and_ignore_text_without_markers() {
        assert_eq!(
            patch_paths(
                r#"{"patch":"*** Begin Patch\n*** Delete File:  old.txt \n*** End Patch"}"#
            ),
            ["old.txt"]
        );
        let none: [&str; 0] = [];
        assert_eq!(patch_paths(r#"{"cmd":"ls"}"#), none);
        assert_eq!(patch_paths("*** Add File: x"), none, "no Begin Patch");
        assert_eq!(patch_paths("*** Begin Patch\n*** Add File:   \n"), none);
    }

    proptest! {
        #[test]
        fn patch_paths_are_trimmed_marker_lines_each_once(lines in prop::collection::vec(
            (prop::sample::select(&["*** Add File: ", "*** Move to: ", "+", ""][..]), "[ a-c./]{0,6}"),
            0..8,
        )) {
            let text: String = std::iter::once("*** Begin Patch\n".to_owned())
                .chain(lines.iter().map(|(marker, path)| format!("{marker}{path}\n")))
                .collect();
            let paths = patch_paths(&text);
            for (index, path) in paths.iter().enumerate() {
                prop_assert!(!path.is_empty() && path.trim() == path);
                prop_assert!(!paths[..index].contains(path));
                prop_assert!(lines.iter().any(|(marker, line)| marker.starts_with("***") && line.trim() == path));
            }
        }

        #[test]
        fn map_never_panics(body in any::<String>()) {
            let _ = RolloutNormalizer::new().map(RowContext::new(&line(&body, &[]), 1));
        }
    }

    #[test]
    fn an_output_ends_its_call_under_the_calls_id_with_its_result() {
        let text = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"Exit code: 0\nok\n","internal_chat_message_metadata_passthrough":{"turn_id":"turn-1"}}}"#,
            &[(TURN_ID.as_str(), "turn-0")],
        );
        let [
            CoreRow::ToolCallEnd(end),
            CoreRow::ContentToolResults(result),
        ] = &rows(&RolloutNormalizer::new(), &text)[..]
        else {
            panic!("an end and its result");
        };
        assert_eq!(end.header.event_id, tool_call(&native("call_1")));
        assert_eq!(result.header.event_id, end.header.event_id);
        assert_eq!(end.turn_id, Some(turn(&native("turn-1"))));
        assert_eq!((end.end_time, end.status), (at(5), StepStatus::Unknown));
        assert_eq!((end.header.ts, result.header.ts), (at(5), at(5)));
        assert_eq!(&*result.result, "Exit code: 0\nok\n");
        assert_eq!(end.result_size_bytes, Some(16));

        let items = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call_2","output":[{"type":"input_text","text":"Done"}]}}"#,
            &[(TURN_ID.as_str(), "turn-2")],
        );
        let [
            CoreRow::ToolCallEnd(end),
            CoreRow::ContentToolResults(result),
        ] = &rows(&RolloutNormalizer::new(), &items)[..]
        else {
            panic!("an end and its result");
        };
        assert_eq!(end.turn_id, Some(turn(&native("turn-2"))));
        assert_eq!(&*result.result, r#"[{"text":"Done","type":"input_text"}]"#);
    }

    #[test]
    fn a_failed_inner_call_gets_a_fingerprint_and_a_template_only_without_an_exit_code() {
        let completed = |item: &str| {
            let raw = line(
                &format!(
                    r#"{{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{{"type":"item_completed","thread_id":"019a0000-0000-7000-8000-000000000001","turn_id":"turn-2","item":{item}}}}}"#
                ),
                &[],
            );
            rows(&RolloutNormalizer::new(), &raw)
        };
        let end_of = |rows: &[CoreRow]| {
            rows.iter()
                .find_map(|row| match row {
                    CoreRow::ToolCallEnd(end) => Some((**end).clone()),
                    _ => None,
                })
                .expect("an end")
        };
        let templates = |rows: &[CoreRow]| -> Vec<String> {
            rows.iter()
                .filter_map(|row| match row {
                    CoreRow::ContentErrors(content) => Some(content.message_template.to_string()),
                    _ => None,
                })
                .collect()
        };
        let command = completed(
            r#"{"type":"CommandExecution","id":"exec-1","status":"failed","exit_code":2,"command":["/bin/bash","-lc","cargo test"]}"#,
        );
        let end = end_of(&command);
        assert!(end.error_fingerprint.is_some());
        assert_eq!(
            (end.exit_code, end.error_fingerprint),
            (Some(2), end.fingerprint(&CODEX, None))
        );
        assert_eq!(templates(&command), Vec::<String>::new());

        let template = "tool <str> failed after <num>";
        for item in [
            r#"{"type":"McpToolCall","id":"exec-2","server":"linear","tool":"get_issue","status":"failed","error":{"message":"tool \"get_issue\" failed after 30s"}}"#,
            r#"{"type":"DynamicToolCall","id":"exec-3","tool":"lookup","status":"failed","error":"tool 'lookup' failed after 2"}"#,
        ] {
            let rows = completed(item);
            let end = end_of(&rows);
            assert!(end.error_fingerprint.is_some(), "{item}");
            assert_eq!(
                end.error_fingerprint,
                end.fingerprint(&CODEX, Some(template)),
                "{item}"
            );
            assert_eq!(templates(&rows), [template], "{item}");
        }

        let ok = completed(
            r#"{"type":"CommandExecution","id":"exec-4","status":"completed","exit_code":0,"command":["/bin/bash","-lc","ls"]}"#,
        );
        assert_eq!(end_of(&ok).error_fingerprint, None);
    }

    /// The rows of a model-level call's completed `item`, with `times` beside it, on a line
    /// written at 5 s.
    fn completed_item(item: &str, times: &str) -> Vec<CoreRow> {
        let raw = line(
            &format!(
                r#"{{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{{"type":"item_completed","turn_id":"turn-2","item":{item}{times}}}}}"#
            ),
            &[],
        );
        rows(&RolloutNormalizer::new(), &raw)
    }

    /// The `core_codex_tool_call_item` row that leads `rows`.
    fn item_row(rows: &[CoreRow]) -> &CodexToolCallItemRow {
        let [CoreRow::CodexToolCallItem(row), ..] = rows else {
            panic!("an item row first, not {rows:?}");
        };
        row
    }

    /// The message templates among `rows`.
    fn templates(rows: &[CoreRow]) -> Vec<&str> {
        rows.iter()
            .filter_map(|row| match row {
                CoreRow::ContentErrors(content) => Some(&*content.message_template),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_model_level_calls_item_records_its_status_by_its_kinds_rule() {
        let cases = [
            (
                r#"{"type":"CommandExecution","id":"call_1","status":"completed","exit_code":0}"#,
                StepStatus::Ok,
                Some(0),
            ),
            (
                r#"{"type":"CommandExecution","id":"call_1","status":"failed","exit_code":1}"#,
                StepStatus::Error,
                Some(1),
            ),
            // Codex writes -1 for a declined command (core/src/tools/events.rs:538-557).
            (
                r#"{"type":"CommandExecution","id":"call_1","status":"declined","exit_code":-1}"#,
                StepStatus::Denied,
                Some(-1),
            ),
            (
                r#"{"type":"FileChange","id":"call_1","status":"failed"}"#,
                StepStatus::Error,
                None,
            ),
            (
                r#"{"type":"McpToolCall","id":"call_1","server":"linear","tool":"get_issue","status":"completed","result":{"content":[]}}"#,
                StepStatus::Ok,
                None,
            ),
            // Codex fails a call whose result reports an error
            // (core/src/mcp_tool_call.rs:1063-1072).
            (
                r#"{"type":"McpToolCall","id":"call_1","server":"linear","tool":"get_issue","status":"failed","result":{"content":[],"isError":true}}"#,
                StepStatus::Error,
                None,
            ),
            (
                r#"{"type":"McpToolCall","id":"call_1","server":"linear","tool":"get_issue","status":"inProgress"}"#,
                StepStatus::Unknown,
                None,
            ),
            (
                r#"{"type":"DynamicToolCall","id":"call_1","tool":"lookup","status":"failed","success":false}"#,
                StepStatus::Error,
                None,
            ),
            (
                r#"{"type":"CollabAgentToolCall","id":"call_1","tool":"wait","status":"interrupted"}"#,
                StepStatus::Cancelled,
                None,
            ),
        ];
        for (item, status, exit_code) in cases {
            let rows = completed_item(item, "");
            let row = item_row(&rows);
            assert_eq!(
                (row.status, row.exit_code),
                (Some(status), exit_code),
                "{item}"
            );
            assert_eq!(
                (row.header.event_id, row.turn_id, row.end_time),
                (
                    tool_call(&native("call_1")),
                    Some(turn(&native("turn-2"))),
                    at(5)
                ),
                "{item}"
            );
        }
    }

    #[test]
    fn a_calls_duration_is_its_items_else_the_time_from_its_start_to_its_completion() {
        let (started, completed) = (at(2).timestamp_millis(), at(3).timestamp_millis());
        let item = |duration: &str| {
            format!(
                r#"{{"type":"McpToolCall","id":"call_1","server":"linear","tool":"get_issue","status":"completed"{duration}}}"#
            )
        };
        let cases = [
            (
                item(r#","duration":{"secs":1,"nanos":500000000}"#),
                format!(r#","started_at_ms":{started},"completed_at_ms":{completed}"#),
                Some(1500),
            ),
            (
                item(""),
                format!(r#","started_at_ms":{started},"completed_at_ms":{completed}"#),
                Some(1000),
            ),
            (item(""), format!(r#","completed_at_ms":{completed}"#), None),
            // Codex writes zero for an error or a decline (core/src/tools/events.rs:538-557).
            (
                item(r#","duration":{"secs":0,"nanos":0}"#),
                format!(r#","started_at_ms":{started},"completed_at_ms":{completed}"#),
                None,
            ),
        ];
        for (item, times, duration_ms) in cases {
            let rows = completed_item(&item, &times);
            let row = item_row(&rows);
            assert_eq!(row.duration_ms, duration_ms, "{item}{times}");
            assert_eq!(row.end_time, at(3), "{item}{times}");
        }
    }

    #[test]
    fn an_inner_mcp_item_without_a_server_is_still_an_mcp_call() {
        let rows = completed_item(
            r#"{"type":"McpToolCall","id":"exec-1","tool":"list","status":"completed"}"#,
            "",
        );
        let [CoreRow::ToolCall(call), ..] = rows.as_slice() else {
            panic!("expected the inner call");
        };
        assert_eq!(call.kind, ToolKind::Mcp);
        assert!(call.server.is_none());
    }

    #[test]
    fn an_mcp_calls_item_names_who_it_reached() {
        let rows = completed_item(
            r#"{"type":"McpToolCall","id":"call_1","server":"linear","tool":"get_issue","status":"completed","connectorId":"c1","pluginId":"p1","appName":"Linear","actionName":"get","linkId":"l1","readOnlyHint":true}"#,
            "",
        );
        let row = item_row(&rows);
        assert_eq!(
            (
                row.connector_id.as_deref(),
                row.plugin_id.as_deref(),
                row.app_name.as_deref(),
                row.action_name.as_deref(),
                row.link_id.as_deref(),
                row.read_only_hint
            ),
            (
                Some("c1"),
                Some("p1"),
                Some("Linear"),
                Some("get"),
                Some("l1"),
                Some(true)
            )
        );
    }

    #[test]
    fn a_spawn_agent_calls_item_names_the_one_session_it_started() {
        let cases = [
            (
                "spawn_agent",
                r#"["thread-2"]"#,
                Some(session(&native("thread-2"))),
            ),
            ("spawn_agent", r#"["thread-2","thread-3"]"#, None),
            ("wait", r#"["thread-2"]"#, None),
        ];
        for (tool, receivers, spawned) in cases {
            let rows = completed_item(
                &format!(
                    r#"{{"type":"CollabAgentToolCall","id":"call_1","tool":"{tool}","status":"completed","receiver_thread_ids":{receivers}}}"#
                ),
                "",
            );
            assert_eq!(
                item_row(&rows).spawned_session_id,
                spawned,
                "{tool} {receivers}"
            );
        }
    }

    #[test]
    fn a_failed_calls_fingerprint_is_its_own_not_an_identical_inner_commands() {
        let failed = |id: &str| {
            completed_item(
                &format!(
                    r#"{{"type":"McpToolCall","id":"{id}","server":"linear","tool":"get_issue","status":"failed","error":{{"message":"tool \"get_issue\" failed after 30s"}}}}"#
                ),
                "",
            )
        };
        let call = failed("call_1");
        let inner = failed("exec-1");
        let template = "tool <str> failed after <num>";
        let row = item_row(&call);
        assert_eq!(templates(&call), [template]);
        assert_eq!(
            row.error_fingerprint,
            row.fingerprint(&CODEX, Some(template))
        );
        let Some(CoreRow::ToolCallEnd(end)) = inner
            .iter()
            .find(|row| matches!(row, CoreRow::ToolCallEnd(_)))
        else {
            panic!("an inner command's end");
        };
        assert!(row.error_fingerprint.is_some());
        assert_ne!(row.error_fingerprint, end.error_fingerprint);
    }

    #[test]
    fn a_legacy_threads_end_line_records_its_calls_outcome() {
        let end = |payload: &str| {
            let raw = line(
                &format!(
                    r#"{{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{payload}}}"#
                ),
                &[(TURN_ID.as_str(), "turn-1")],
            );
            rows(&RolloutNormalizer::new(), &raw)
        };
        let mcp = |result: &str| {
            end(&format!(
                r#"{{"type":"mcp_tool_call_end","call_id":"call_1","turn_id":"turn-2","invocation":{{"server":"linear","tool":"get_issue"}},"app_name":"Linear","duration":{{"secs":2,"nanos":0}},"result":{result}}}"#
            ))
        };

        let ok = mcp(r#"{"Ok":{"content":[]}}"#);
        let row = item_row(&ok);
        assert_eq!(
            (row.header.event_id, row.turn_id, row.end_time, row.status),
            (
                tool_call(&native("call_1")),
                Some(turn(&native("turn-2"))),
                at(5),
                Some(StepStatus::Ok)
            )
        );
        assert_eq!(
            (row.duration_ms, row.app_name.as_deref()),
            (Some(2000), Some("Linear"))
        );

        let reported = mcp(r#"{"Ok":{"content":[],"isError":true}}"#);
        assert_eq!(item_row(&reported).status, Some(StepStatus::Error));
        assert_eq!(templates(&reported), Vec::<&str>::new());

        let failed = mcp(r#"{"Err":"tool call failed after 30s"}"#);
        assert_eq!(item_row(&failed).status, Some(StepStatus::Error));
        assert_eq!(templates(&failed), ["tool call failed after <num>"]);

        // An older line's empty turn falls back to the latest started one.
        let declined = end(
            r#"{"type":"patch_apply_end","call_id":"call_2","turn_id":"","stdout":"","stderr":"","success":false,"status":"declined"}"#,
        );
        let row = item_row(&declined);
        assert_eq!(
            (row.status, row.turn_id),
            (Some(StepStatus::Denied), Some(turn(&native("turn-1"))))
        );

        // An older Codex's patch end says only whether it applied (`rust-v0.100.0`
        // protocol/src/protocol.rs:2222-2238).
        for (success, status) in [("true", StepStatus::Ok), ("false", StepStatus::Error)] {
            let older = end(&format!(
                r#"{{"type":"patch_apply_end","call_id":"call_3","turn_id":"turn-2","stdout":"","stderr":"","success":{success},"changes":{{}}}}"#
            ));
            assert_eq!(item_row(&older).status, Some(status), "{success}");
        }
    }

    #[test]
    fn an_inner_command_is_a_child_row_with_its_own_times_and_turn() {
        let raw = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","thread_id":"019a0000-0000-7000-8000-000000000001","turn_id":"turn-2","item":{"type":"CommandExecution","id":"exec-1","status":"failed","exit_code":1,"command":["/bin/bash","-lc","git status | head"]},"started_at_ms":1790812801000,"completed_at_ms":1790812803000}}"#,
            &[(TURN_ID.as_str(), "turn-1")],
        );
        let [
            CoreRow::ToolCall(call),
            CoreRow::ToolCallEnd(end),
            CoreRow::ToolCallShell(shell),
            CoreRow::CodexToolCallItem(facet),
        ] = &rows(&RolloutNormalizer::new(), &raw)[..]
        else {
            panic!("a tool call, its end, its shell stages and its item row");
        };
        // The item row holds only what the end lacks: here, the time from start to completion.
        assert_eq!(
            (
                facet.header.event_id,
                facet.status,
                facet.exit_code,
                facet.duration_ms
            ),
            (call.header.event_id, None, None, Some(2000))
        );
        assert_eq!(call.category, Some(ToolCategory::Shell));
        assert_eq!(call.arguments_size_bytes, None);
        assert_eq!(
            (end.header.event_id, end.status, end.exit_code, end.end_time),
            (
                call.header.event_id,
                StepStatus::Error,
                Some(1),
                call.step.end_time.expect("an end")
            )
        );
        let programs: Vec<_> = shell
            .stages
            .iter()
            .map(|stage| {
                stage.as_ref().map_or((None, None), |stage| {
                    (Some(&*stage.program), stage.subcommand.as_deref())
                })
            })
            .collect();
        assert_eq!(
            programs,
            [(Some("git"), Some("status")), (Some("head"), None)]
        );
        assert_eq!(call.header.event_id, tool_call(&native("exec-1")));
        assert_eq!(call.name.as_str(), "exec_command");
        assert_eq!(call.step.turn_id, Some(turn(&native("turn-2"))));
        assert_eq!(call.step.status, StepStatus::Error);
        assert_eq!(call.step.parent_event_id, None, "a linker's");
        assert_eq!(
            (
                call.step.start_time.timestamp(),
                call.step.end_time.map(|end| end.timestamp())
            ),
            (1_790_812_801, Some(1_790_812_803))
        );

        let search = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"Extension","id":"exec-4","kind":"web.search","query":"q"}}}"#,
            &[],
        );
        let [CoreRow::ToolCall(call), CoreRow::ToolCallEnd(end)] =
            &rows(&RolloutNormalizer::new(), &search)[..]
        else {
            panic!("a tool call and its end");
        };
        assert_eq!(
            (call.name.as_str(), call.step.status, call.category),
            (
                "web.search",
                StepStatus::Unknown,
                Some(ToolCategory::WebSearch)
            )
        );
        assert_eq!(
            (end.exit_code, end.end_time),
            (None, at(5)),
            "no end of its own"
        );
        assert_eq!(
            (call.step.start_time, call.header.ts),
            (at(5), at(5)),
            "no start of its own, so the line's time"
        );
    }

    /// The (program, subcommand) pairs of a shell row's stages.
    fn programs(shell: &ToolCallShellRow) -> Vec<(Option<&str>, Option<&str>)> {
        shell
            .stages
            .iter()
            .map(|stage| {
                stage.as_ref().map_or((None, None), |stage| {
                    (Some(&*stage.program), stage.subcommand.as_deref())
                })
            })
            .collect()
    }

    #[test]
    fn a_model_level_exec_command_call_writes_its_shell_stages_under_its_id() {
        let raw = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","payload":{"type":"function_call","call_id":"call_3","name":"exec_command","arguments":"{\"cmd\":\"cargo test -p scry-schema | tail -5\"}"}}"#,
            &[(TURN_ID.as_str(), "turn-2")],
        );
        let [
            CoreRow::ToolCall(call),
            CoreRow::ContentToolIo(_),
            CoreRow::ToolCallShell(shell),
        ] = &rows(&RolloutNormalizer::new(), &raw)[..]
        else {
            panic!("a tool call, its content and its shell stages");
        };
        assert_eq!(
            (shell.header.event_id, shell.header.ts, shell.session_id),
            (call.header.event_id, call.header.ts, call.step.session_id)
        );
        assert_eq!(shell.parse_status, ShellParseStatus::Clean);
        assert_eq!(
            programs(shell),
            [(Some("cargo"), Some("test")), (Some("tail"), None)]
        );
    }

    #[test]
    fn only_an_argv_that_runs_a_command_line_writes_shell_stages() {
        // Each argv, and the one stage its shell row holds, if it writes one.
        let cases = [
            (r#"["/bin/sh","-c","git log"]"#, Some(("git", "log"))),
            (
                r#"["/bin/bash","-lc","git status"]"#,
                Some(("git", "status")),
            ),
            (r#"["bash","-x","git status"]"#, None),
            (r#"["git","status"]"#, None),
            (r#"["/bin/bash","-lc"]"#, None),
        ];
        for (argv, stage) in cases {
            let raw = line(
                &format!(
                    r#"{{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{{"type":"item_completed","turn_id":"t","item":{{"type":"CommandExecution","id":"exec-1","status":"completed","command":{argv}}}}}}}"#
                ),
                &[],
            );
            let mapped = rows(&RolloutNormalizer::new(), &raw);
            let shells: Vec<_> = mapped
                .iter()
                .filter_map(|row| match row {
                    CoreRow::ToolCallShell(shell) => Some(programs(shell)),
                    _ => None,
                })
                .map(|stages| match stages.as_slice() {
                    [(Some(program), Some(subcommand))] => Some((*program, *subcommand)),
                    _ => None,
                })
                .collect();
            assert_eq!(shells, Vec::from_iter(stage.map(Some)), "{argv}");
        }
    }

    #[test]
    fn an_inner_commands_item_names_its_tool_and_status() {
        // (kind, status, the call's name, its step status, whether it writes an item row)
        let cases = [
            (
                "CommandExecution",
                "completed",
                "exec_command",
                StepStatus::Ok,
                true,
            ),
            (
                "FileChange",
                "completed",
                "apply_patch",
                StepStatus::Ok,
                true,
            ),
            (
                "ImageView",
                "in_progress",
                "view_image",
                StepStatus::Unknown,
                false,
            ),
        ];
        for (variant, status, name, step_status, has_item_row) in cases {
            let raw = line(
                &format!(
                    r#"{{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{{"type":"item_completed","turn_id":"turn-2","item":{{"type":"{variant}","id":"exec-1","status":"{status}"}}}}}}"#
                ),
                &[],
            );
            let [
                CoreRow::ToolCall(call),
                CoreRow::ToolCallEnd(end),
                item_rows @ ..,
            ] = &rows(&RolloutNormalizer::new(), &raw)[..]
            else {
                panic!("a tool call and its end: {variant}");
            };
            assert_eq!((call.name.as_str(), call.step.status), (name, step_status));
            assert_eq!(end.status, step_status, "{variant}");
            assert_eq!(
                matches!(item_rows, [CoreRow::CodexToolCallItem(_)]),
                has_item_row,
                "{variant}: {item_rows:?}"
            );
        }
    }

    #[test]
    fn an_inner_commands_item_row_holds_only_what_its_end_lacks() {
        let raw = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"McpToolCall","id":"exec-2","server":"linear","tool":"get_issue","status":"failed","error":{"message":"tool \"get_issue\" failed after 30s"},"duration":{"secs":1,"nanos":0},"appName":"Linear"}}}"#,
            &[],
        );
        let [
            CoreRow::ToolCall(call),
            CoreRow::ToolCallEnd(end),
            CoreRow::ContentErrors(_),
            CoreRow::CodexToolCallItem(facet),
        ] = &rows(&RolloutNormalizer::new(), &raw)[..]
        else {
            panic!("a tool call, its end, its template and its item row");
        };
        // The end records the failure, so the item row keeps no status and no fingerprint.
        assert_eq!(
            (end.status, end.error_fingerprint.is_some()),
            (StepStatus::Error, true)
        );
        assert_eq!(
            (
                facet.header.event_id,
                facet.status,
                facet.error_fingerprint,
                facet.duration_ms,
                facet.app_name.as_deref()
            ),
            (call.header.event_id, None, None, Some(1000), Some("Linear"))
        );

        // An inner `spawn_agent` call's end and item row name the session it started, so the
        // item row proves the launch.
        let spawn = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"CollabAgentToolCall","id":"exec-3","tool":"spawn_agent","status":"completed","receiver_thread_ids":["thread-2"]}}}"#,
            &[],
        );
        let [
            CoreRow::ToolCall(_),
            CoreRow::ToolCallEnd(end),
            CoreRow::CodexToolCallItem(facet),
        ] = &rows(&RolloutNormalizer::new(), &spawn)[..]
        else {
            panic!("a tool call, its end and its item row");
        };
        assert_eq!(
            (end.spawned_session_id, facet.spawned_session_id),
            (
                Some(session(&native("thread-2"))),
                Some(session(&native("thread-2")))
            )
        );
    }

    #[test]
    fn an_inner_commands_result_size_is_on_its_item_row_never_its_end() {
        // (the item's type and output fields, the size its item row holds)
        let cases = [
            (r#""CommandExecution","aggregated_output":"ok\n""#, Some(3)),
            (r#""FileChange","stdout":"Done\n","stderr":"!""#, Some(6)),
            (
                r#""McpToolCall","server":"s","tool":"t","result":{"content":[]}"#,
                Some(14),
            ),
            (
                r#""McpToolCall","server":"s","tool":"t","error":{"message":"m"}"#,
                Some(15),
            ),
            (
                r#""DynamicToolCall","tool":"t","content_items":[]"#,
                Some(2),
            ),
            (
                r#""Extension","kind":"image_gen.generation","result":"cG5n""#,
                Some(4),
            ),
            (r#""Extension","kind":"web.search","results":[{}]"#, Some(4)),
            // An image view records only its path (protocol/src/items.rs:395-402).
            (r#""ImageView","path":"file:///a.png""#, None),
        ];
        for (item, size) in cases {
            let raw = line(
                &format!(
                    r#"{{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{{"type":"item_completed","turn_id":"turn-2","item":{{"type":{item},"id":"exec-1","status":"completed"}}}}}}"#
                ),
                &[],
            );
            let rows = rows(&RolloutNormalizer::new(), &raw);
            let facet_size = rows.iter().find_map(|row| match row {
                CoreRow::CodexToolCallItem(facet) => Some(facet.result_size_bytes),
                _ => None,
            });
            let end_size = rows.iter().find_map(|row| match row {
                CoreRow::ToolCallEnd(end) => Some(end.result_size_bytes),
                _ => None,
            });
            assert_eq!(
                (facet_size.flatten(), end_size),
                (size, Some(None)),
                "{item}"
            );
        }
    }

    #[test]
    fn a_subagents_start_names_the_session_its_spawn_call_started() {
        let started = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"SubAgentActivity","id":"call_1","kind":"started","agent_thread_id":"thread-2","agent_path":"/root/look"},"completed_at_ms":1790812803000}}"#,
            &[],
        );
        let started = rows(&RolloutNormalizer::new(), &started);
        let facet = item_row(&started);
        assert_eq!(
            (
                started.len(),
                facet.header.event_id,
                facet.spawned_session_id,
                facet.turn_id,
                facet.status,
                facet.end_time.timestamp()
            ),
            (
                1,
                tool_call(&native("call_1")),
                Some(session(&native("thread-2"))),
                Some(turn(&native("turn-2"))),
                None,
                1_790_812_803
            )
        );

        // A Legacy thread's copy names the call in `event_id`, and its turn is the latest started.
        let legacy = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"sub_agent_activity","event_id":"call_1","occurred_at_ms":1790812803000,"agent_thread_id":"thread-2","agent_path":"/root/look","kind":"started"}}"#,
            &[(TURN_ID.as_str(), "turn-2")],
        );
        let legacy = rows(&RolloutNormalizer::new(), &legacy);
        let facet = item_row(&legacy);
        assert_eq!(
            (
                facet.header.event_id,
                facet.spawned_session_id,
                facet.turn_id,
                facet.end_time.timestamp()
            ),
            (
                tool_call(&native("call_1")),
                Some(session(&native("thread-2"))),
                Some(turn(&native("turn-2"))),
                1_790_812_803
            )
        );

        // A spawn a code-mode cell ran has no call row to name the child on.
        for inner in [
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"SubAgentActivity","id":"exec-3f2a","kind":"started","agent_thread_id":"thread-2","agent_path":"/root/look"}}}"#,
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"sub_agent_activity","event_id":"exec-3f2a","agent_thread_id":"thread-2","agent_path":"/root/look","kind":"started"}}"#,
        ] {
            assert_eq!(
                outcome(&line(inner, &[])),
                RecordOutcome::Skipped(INNER_SPAWN_UNLINKED),
                "{inner}"
            );
        }

        // Any later activity is the child's own.
        for later in [
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"SubAgentActivity","id":"call_2","kind":"interacted","agent_thread_id":"thread-2","agent_path":"/root/look"}}}"#,
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"sub_agent_activity","event_id":"call_2","agent_thread_id":"thread-2","agent_path":"/root/look","kind":"completed"}}"#,
        ] {
            assert_eq!(
                outcome(&line(later, &[])),
                RecordOutcome::Skipped(CHILD_OWNS_LINK),
                "{later}"
            );
        }
    }

    // Nothing else holds a skipped activity's fields, so it keeps the ones no column reads.
    #[test]
    fn a_skipped_subagent_activity_keeps_its_extra_fields() {
        for (activity, path) in [
            (
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"SubAgentActivity","id":"call_2","kind":"interacted","agent_thread_id":"thread-2","agent_path":"/root/look","future":1}}}"#,
                "payload.item.future",
            ),
            (
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"sub_agent_activity","event_id":"call_2","agent_thread_id":"thread-2","agent_path":"/root/look","kind":"completed","future":1}}"#,
                "payload.future",
            ),
            (
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"SubAgentActivity","id":"exec-3f2a","kind":"started","agent_thread_id":"thread-2","agent_path":"/root/look","future":1}}}"#,
                "payload.item.future",
            ),
            (
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"sub_agent_activity","event_id":"exec-3f2a","agent_thread_id":"thread-2","agent_path":"/root/look","kind":"started","future":1}}"#,
                "payload.future",
            ),
        ] {
            let record = line(activity, &[]);
            let extra: Vec<String> = scry_pipeline::Harness::normalizers(&crate::Codex::default())
                .iter()
                .filter_map(|normalizer| {
                    scry_pipeline::Normalized::new(normalizer.as_ref(), &record).counted
                })
                .flat_map(|counted| counted.extra_fields)
                .map(|field| field.path)
                .collect();
            assert_eq!(extra, [path], "{activity}");
        }
    }

    #[test]
    fn an_items_type_says_whether_it_is_a_subagents_activity() {
        // Codex requires an activity's thread (protocol/src/items.rs:368-377).
        let threadless = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"SubAgentActivity","id":"call_1","kind":"started","agent_path":"/root/look"}}}"#,
            &[],
        );
        assert_eq!(outcome(&threadless), RecordOutcome::Malformed);

        // An activity whose kind is missing is no start.
        let kindless = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"SubAgentActivity","id":"call_1","agent_thread_id":"thread-2","agent_path":"/root/look"}}}"#,
            &[],
        );
        assert_eq!(outcome(&kindless), RecordOutcome::Skipped(CHILD_OWNS_LINK));

        // Another item that names a thread is read as its own kind.
        let spawn = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"CollabAgentToolCall","id":"call_3","tool":"spawn_agent","status":"completed","receiver_thread_ids":["thread-4"],"agent_thread_id":"thread-9"}}}"#,
            &[],
        );
        let spawn = rows(&RolloutNormalizer::new(), &spawn);
        assert_eq!(
            item_row(&spawn).spawned_session_id,
            Some(session(&native("thread-4")))
        );
    }

    #[test]
    fn a_declined_inner_command_writes_only_its_item_row() {
        // Its call and end are its OTel decision's, since it never ran.
        let raw = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2","item":{"type":"CommandExecution","id":"exec-2","status":"declined","exit_code":-1,"duration":{"secs":0,"nanos":0},"plugin_id":"p1"}}}"#,
            &[],
        );
        let [CoreRow::CodexToolCallItem(facet)] = &rows(&RolloutNormalizer::new(), &raw)[..] else {
            panic!("only an item row");
        };
        assert_eq!(
            (
                facet.header.event_id,
                facet.status,
                facet.exit_code,
                facet.duration_ms,
                facet.plugin_id.as_deref()
            ),
            (tool_call(&native("exec-2")), None, None, None, Some("p1"))
        );
    }

    #[test]
    fn an_agent_or_dynamic_tool_item_is_categorized_by_its_kind() {
        let cases = [
            (
                r#"{"type":"CollabAgentToolCall","id":"exec-9","tool":"wait","status":"completed"}"#,
                Some(ToolCategory::AgentMessage),
            ),
            (
                r#"{"type":"CollabAgentToolCall","id":"exec-8","tool":"teleport","status":"completed"}"#,
                None,
            ),
            (
                r#"{"type":"DynamicToolCall","id":"exec-5","tool":"lookup_ticket","arguments":{},"status":"completed"}"#,
                Some(ToolCategory::Other),
            ),
            (
                r#"{"type":"DynamicToolCall","id":"exec-6","tool":"exec_command","arguments":{},"status":"completed"}"#,
                Some(ToolCategory::Other),
            ),
            // Code mode's own `wait` runs its cell.
            (
                r#"{"type":"CommandExecution","id":"exec-7","tool":"wait","status":"completed"}"#,
                Some(ToolCategory::Other),
            ),
        ];
        for (item, category) in cases {
            let raw = line(
                &format!(
                    r#"{{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{{"type":"item_completed","turn_id":"t","item":{item}}}}}"#
                ),
                &[],
            );
            let [
                CoreRow::ToolCall(call),
                CoreRow::ToolCallEnd(_),
                CoreRow::CodexToolCallItem(_),
            ] = &rows(&RolloutNormalizer::new(), &raw)[..]
            else {
                panic!("a tool call, its end and its item row: {item}");
            };
            assert_eq!(call.category, category, "{item}");
        }
    }

    #[test]
    fn an_inner_command_without_a_start_starts_no_later_than_it_completes() {
        // The times beside the item, and the start and end they give a line written at 5 s.
        let completed_at_ms = at(3).timestamp_millis();
        let cases = [
            (
                format!(r#","completed_at_ms":{completed_at_ms}"#),
                at(3),
                Some(at(3)),
            ),
            (
                format!(r#","started_at_ms":0,"completed_at_ms":{completed_at_ms}"#),
                at(3),
                Some(at(3)),
            ),
            (String::new(), at(5), None),
        ];
        for (times, start, end) in cases {
            let raw = line(
                &format!(
                    r#"{{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{{"type":"item_completed","turn_id":"turn-2","item":{{"type":"CommandExecution","id":"exec-1","status":"completed"}}{times}}}}}"#
                ),
                &[],
            );
            let [
                CoreRow::ToolCall(call),
                CoreRow::ToolCallEnd(end_row),
                CoreRow::CodexToolCallItem(_),
            ] = &rows(&RolloutNormalizer::new(), &raw)[..]
            else {
                panic!("a tool call, its end and its item row");
            };
            assert_eq!(
                (call.step.start_time, call.step.end_time),
                (start, end),
                "{times}"
            );
            // With no completion time, the end row takes the line's.
            assert_eq!(end_row.end_time, end.unwrap_or(at(5)), "{times}");
            assert!(end.is_none_or(|end| call.step.start_time <= end), "{times}");
        }
    }

    #[test]
    fn a_command_whose_time_is_past_what_clickhouse_stores_is_malformed() {
        // A command completed in 2026 maps; 2286 and 2300 are past 2262, the last year a
        // `DateTime64(9)` holds.
        let completed_at_ms = at(3).timestamp_millis();
        let past = 10_000_000_000_000_u64;
        let cases = [
            (
                "2026-10-01T00:00:05.000Z",
                format!(r#","completed_at_ms":{completed_at_ms}"#),
                RecordOutcome::Mapped,
            ),
            (
                "2026-10-01T00:00:05.000Z",
                format!(r#","started_at_ms":{past}"#),
                RecordOutcome::Malformed,
            ),
            (
                "2026-10-01T00:00:05.000Z",
                format!(r#","completed_at_ms":{past}"#),
                RecordOutcome::Malformed,
            ),
            (
                "2300-01-01T00:00:00.000Z",
                String::new(),
                RecordOutcome::Malformed,
            ),
        ];
        for (written, times, expected) in cases {
            let raw = line(
                &format!(
                    r#"{{"timestamp":"{written}","type":"event_msg","payload":{{"type":"item_completed","turn_id":"turn-2","item":{{"type":"CommandExecution","id":"exec-1","status":"completed"}}{times}}}}}"#
                ),
                &[],
            );
            assert_eq!(outcome(&raw), expected, "{written}{times}");
        }
    }

    #[test]
    fn each_line_counts_once_by_its_kind_and_rule() {
        let cases = [
            // A model-level command's item carries its outcome.
            (
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"CommandExecution","id":"call_1","status":"completed"}}}"#,
                RecordOutcome::Mapped,
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"ImageView","id":"call_1"}}}"#,
                RecordOutcome::Skipped(REPEATED_CALL_ITEM),
            ),
            // An MCP call's item alone records whether the call failed: the rollout keeps no
            // success flag of its output (protocol/src/models.rs:2418-2431).
            (
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"McpToolCall","id":"call_4","server":"linear","tool":"get_issue","status":"failed"}}}"#,
                RecordOutcome::Mapped,
            ),
            // A sleep's item repeats its `clock.sleep` call.
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"Extension","kind":"clock.sleep","id":"call_2","duration_ms":1000}}}"#,
                RecordOutcome::Skipped(REPEATED_SLEEP_CALL),
            ),
            // Any other extension's item repeats its call's response item.
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"Extension","kind":"web.search","id":"call_3"}}}"#,
                RecordOutcome::Skipped(REPEATED_CALL_ITEM),
            ),
            // An image generation's item holds its image as a string `result`
            // (ext/items/src/image_generation.rs:70-86).
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"Extension","kind":"image_gen.generation","id":"call_6","status":"completed","result":"cG5n"}}}"#,
                RecordOutcome::Skipped(REPEATED_CALL_ITEM),
            ),
            // A declined command writes its item row; its OTel decision writes its call.
            (
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"CommandExecution","id":"exec-2","status":"declined"}}}"#,
                RecordOutcome::Mapped,
            ),
            // One whose item records no outcome writes nothing.
            (
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"ImageView","id":"exec-5","status":"declined"}}}"#,
                RecordOutcome::Skipped(DECLINED_BY_DECISION),
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"AgentMessage","id":"msg_1"}}}"#,
                RecordOutcome::Skipped(COPY),
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"WebSearch","id":"exec-3"}}}"#,
                RecordOutcome::Skipped(COPY),
            ),
            (
                r#"{"type":"response_item","payload":{"type":"web_search_call","status":"completed"}}"#,
                RecordOutcome::Unmapped,
            ),
            ("not json", RecordOutcome::Malformed),
            (
                r#"{"type":"response_item","payload":{"type":"function_call","call_id":"call_1"}}"#,
                RecordOutcome::Malformed,
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"thread_rolled_back","num_turns":1}}"#,
                RecordOutcome::Malformed,
            ),
            // Lines that don't say when Codex wrote them, or say it badly.
            (
                r#"{"type":"response_item","payload":{"type":"function_call","call_id":"call_1","name":"x","arguments":"{}"}}"#,
                RecordOutcome::Malformed,
            ),
            (
                r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"ok"}}"#,
                RecordOutcome::Malformed,
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"CommandExecution","id":"exec-1","status":"completed"},"started_at_ms":1790812801000}}"#,
                RecordOutcome::Malformed,
            ),
            (
                r#"{"type":"event_msg","ordinal":12,"payload":{"type":"thread_rolled_back","num_turns":2}}"#,
                RecordOutcome::Malformed,
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"McpToolCall","id":"call_4","server":"linear","tool":"get_issue","status":"failed"}}}"#,
                RecordOutcome::Malformed,
            ),
            (
                r#"{"type":"event_msg","payload":{"type":"patch_apply_end","call_id":"call_5","status":"completed"}}"#,
                RecordOutcome::Malformed,
            ),
            (
                r#"{"timestamp":"yesterday","type":"response_item","payload":{"type":"function_call","call_id":"call_1","name":"x","arguments":"{}"}}"#,
                RecordOutcome::Malformed,
            ),
        ];
        for (body, expected) in cases {
            assert_eq!(outcome(&line(body, &[])), expected, "{body}");
        }
        let call = r#"{"type":"response_item","payload":{"type":"function_call","call_id":"call_1","name":"x","arguments":"{}"}}"#;
        assert_eq!(
            outcome(&line(call, &[(INHERITED_BY.as_str(), THREAD)])),
            RecordOutcome::Skipped(COPIED_HISTORY),
            "a copied parent line"
        );
    }

    #[test]
    fn an_output_that_answers_no_call_ends_none() {
        let cases = [
            // A client's context, and any other standalone output.
            (
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","payload":{"type":"function_call_output","id":"fco_1","name":"t3_code","namespace":"agent","output":"Runtime."},"metadata":{"additional_context_tool_output":true}}"#,
                RecordOutcome::Skipped(STANDALONE_OUTPUT),
            ),
            (
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","payload":{"type":"function_call_output","output":"ok"}}"#,
                RecordOutcome::Skipped(STANDALONE_OUTPUT),
            ),
            // A custom tool's output always names its call.
            (
                r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","output":"ok"}}"#,
                RecordOutcome::Malformed,
            ),
        ];
        for (body, expected) in cases {
            assert_eq!(outcome(&line(body, &[])), expected, "{body}");
        }
    }

    #[test]
    fn only_a_line_that_maps_needs_its_thread() {
        // A line from a file whose name holds no thread.
        let unfiled = |body: &str| log(ROLLOUT, at(30), "", body, &[], &[]);
        let call = r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"response_item","payload":{"type":"function_call","call_id":"call_1","name":"x","arguments":"{}"}}"#;
        assert_eq!(
            map_outcome(&RolloutNormalizer::new(), &unfiled(call)),
            MapOutcome::Unmapped
        );
    }

    #[test]
    fn a_rollback_is_keyed_on_its_line_in_the_thread() {
        let raw = line(
            r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","ordinal":12,"payload":{"type":"thread_rolled_back","num_turns":2}}"#,
            &[],
        );
        let [CoreRow::SessionEvent(event)] = &rows(&RolloutNormalizer::new(), &raw)[..] else {
            panic!("one session event");
        };
        assert_eq!(event.kind.as_str(), "rewind");
        assert_eq!(event.header.attributes["codex.num_turns"], "2");
        assert_eq!(event.header.ts, at(5));
        assert_eq!(
            event.header.event_id,
            EventId::derive_in(
                CoreTable::SessionEvent,
                Owner::Harness(&CODEX),
                &[&native(THREAD), &native("12")]
            )
        );
    }

    #[test]
    fn a_rollback_on_an_unnumbered_line_is_keyed_on_its_place_in_the_file() {
        // Only a paginated thread numbers its lines (0.130.0: protocol/src/protocol.rs).
        let body = r#"{"timestamp":"2026-10-01T00:00:05.000Z","type":"event_msg","payload":{"type":"thread_rolled_back","num_turns":2}}"#;
        let at_offset = [(FILE, &*file()), (OFFSET, "4096")];
        let raw = log(ROLLOUT, at(30), "", body, &[], &at_offset);
        let [CoreRow::SessionEvent(event)] = &rows(&RolloutNormalizer::new(), &raw)[..] else {
            panic!("one session event");
        };
        assert_eq!(event.kind.as_str(), "rewind");
        assert_eq!(
            event.header.event_id,
            EventId::derive_in(
                CoreTable::SessionEvent,
                Owner::Harness(&CODEX),
                &[&native(THREAD), &native("offset:4096")]
            )
        );
    }
}
