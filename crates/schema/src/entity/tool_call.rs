//! `core_tool_call`, its end fact `core_tool_call_end`, its decision facet
//! `core_tool_call_decision`, its shell facet `core_tool_call_shell`, its content
//! `core_content_tool_io` and `core_content_tool_results`, Codex's cell facet
//! `core_codex_tool_call_cell` and item facet `core_codex_tool_call_item`, the waits on a person
//! `core_wait` and `core_wait_end`, `core_hook_run`, Claude Code's tool hook times
//! `core_claude_code_tool_hook`, and the calls Codex's hooks name `core_codex_tool_hook`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::error::ErrorFacts;
use super::{ErrorClass, ErrorFingerprint, RowHeader, StepHeader, StepStatus};
use crate::class::Column;
use crate::name::check_non_empty;
use crate::{AgentType, CoreTable, EventId, HarnessKind, NativeId, SessionId, TurnId};

string_enum! {
    /// What a tool call runs.
    pub enum ToolKind {
        /// A tool built into the harness.
        Builtin => "builtin",
        /// A tool of an MCP server.
        Mcp => "mcp",
        /// A skill.
        Skill => "skill",
        /// A subagent.
        Subagent => "subagent",
    }
}

string_enum! {
    /// What a tool does, beside [`ToolKind`], which says what runs it. Each harness declares it
    /// per tool identity against its pinned version, never from arguments or text.
    pub enum ToolCategory {
        /// Runs a shell command.
        Shell => "shell",
        /// Reads a file.
        FileRead => "file_read",
        /// Edits a file in place.
        FileEdit => "file_edit",
        /// Writes a whole file.
        FileWrite => "file_write",
        /// Searches code or file names.
        CodeSearch => "code_search",
        /// Searches the web.
        WebSearch => "web_search",
        /// Fetches a URL.
        WebFetch => "web_fetch",
        /// Keeps a plan or todo list.
        Plan => "plan",
        /// Asks the person a question.
        Question => "question",
        /// Schedules or waits for a later time.
        Schedule => "schedule",
        /// Starts, messages or waits on another agent.
        AgentMessage => "agent_message",
        /// Views or generates an image.
        Image => "image",
        /// Declared by its harness, but no category fits.
        Other => "other",
    }
}

impl ToolKind {
    /// The category every tool of this kind has, in every harness; `None` for a built-in tool,
    /// whose harness declares it by name.
    pub const fn category(self) -> Option<ToolCategory> {
        match self {
            Self::Subagent => Some(ToolCategory::AgentMessage),
            // A skill is a prompt the model follows, so what it does isn't the call's; MCP
            // servers are the person's own, so every MCP tool is declared.
            Self::Skill | Self::Mcp => Some(ToolCategory::Other),
            Self::Builtin => None,
        }
    }
}

string_newtype! {
    /// A tool's name, as the harness spells it (`Bash`, `apply_patch`, `mcp__linear__get_issue`).
    pub struct ToolName, checked by check_non_empty;
}

string_newtype! {
    /// A permission decision, as the harness spells it (Claude Code `accept`, Codex `approved`).
    pub struct PermissionDecision, checked by check_non_empty;
}

string_newtype! {
    /// Who made a permission decision, as the harness spells it (Claude Code `config`,
    /// `user_temporary`, `user_permanent`).
    pub struct DecisionSource, checked by check_non_empty;
}

string_newtype! {
    /// A skill, by the name its call resolves to (`pdf`, `plugin:skill`).
    pub struct SkillName, checked by check_non_empty;
}

/// A `core_tool_call` row. A Codex model-level call (`call_…`) is one row and each command
/// inside it a child row (`exec-…`) whose `parent_event_id` is the call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The step header.
    #[serde(flatten)]
    pub step: StepHeader,
    /// The harness's tool call id (`tool_use_id`, `call_…`, `exec-…`).
    pub native_id: NativeId,
    /// The tool.
    pub name: ToolName,
    /// What the tool runs.
    pub kind: ToolKind,
    /// What the tool does; `None` when its harness's table doesn't name the tool, which marks it
    /// undeclared for pipeline health to count per harness version.
    pub category: Option<ToolCategory>,
    /// The MCP server, for an MCP tool.
    pub server: Option<Box<str>>,
    /// The namespace Codex called the tool in, when it isn't an MCP server's (`collaboration`).
    pub codex_namespace: Option<Box<str>>,
    /// The skill a skill call activates, from Claude Code `Skill`'s input `skill`, trimmed and
    /// with one leading `/` and one leading `anthropic-skills:` dropped (`pdf`, `plugin:skill`);
    /// none when that leaves nothing or the input names none.
    pub skill_name: Option<SkillName>,
    /// The subagent type a subagent call asks for, as its harness reads it from the input
    /// (Claude Code `Agent`'s `subagent_type` as written, Codex `spawn_agent`'s `agent_type`
    /// trimmed); none when the call leaves the harness's default, or when its type is unknown
    /// because its input doesn't parse.
    pub requested_agent_type: Option<AgentType>,
    /// The arguments' size in bytes, as the harness wrote them and `core_content_tool_io` holds
    /// them; none when the call writes no arguments row.
    pub arguments_size_bytes: Option<u64>,
    /// The arguments' digest, so a loop monitor compares two calls' arguments without reading
    /// content; none when the call writes no arguments row.
    pub arguments_digest: Option<ArgumentsDigest>,
}

/// A digest of a tool call's arguments, equal for equal arguments, so two calls' arguments
/// compare without reading content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ArgumentsDigest(u64);

impl ArgumentsDigest {
    /// The digest of `arguments` as the harness wrote them and `core_content_tool_io` holds
    /// them: the first 8 bytes, big-endian, of their SHA-256.
    pub fn of(arguments: &str) -> Self {
        let digest = Sha256::digest(arguments.as_bytes());
        let head = digest
            .first_chunk::<8>()
            .expect("SHA-256 digests are 32 bytes");
        Self(u64::from_be_bytes(*head))
    }
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("native_id"),
    Column::meta("name"),
    Column::meta("kind"),
    Column::meta("category"),
    Column::meta("server"),
    Column::meta("codex_namespace"),
    Column::meta("skill_name"),
    Column::meta("requested_agent_type"),
    Column::meta("arguments_size_bytes"),
    Column::meta("arguments_digest"),
];

/// A `core_tool_call_end` row: a tool call's end, from the later record that carries its
/// result (Claude Code's `tool_result` block, Codex's `function_call_output`), under the tool
/// call's `event_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallEndRow {
    /// The row header; `event_id` is the tool call's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The turn, when the end record names it.
    pub turn_id: Option<TurnId>,
    /// When the tool call ended.
    pub end_time: DateTime<Utc>,
    /// How it ended.
    pub status: StepStatus,
    /// The result's size in bytes.
    pub result_size_bytes: Option<u64>,
    /// The subagent session the result names (Claude Code `toolUseResult.agentId`). A continued
    /// subagent keeps its id, so two tool calls may name one session.
    pub spawned_session_id: Option<SessionId>,
    /// That subagent's type, as written (Claude Code `toolUseResult.agentType`, such as
    /// `general-purpose`).
    pub spawned_agent_type: Option<AgentType>,
    /// The exit code the end record reports. Claude Code's is read from any failed result that
    /// opens with `Exit code N`, whatever its tool, so a shell's exit codes are those of calls
    /// whose `category` is `shell`.
    pub exit_code: Option<i32>,
    /// The failure's fingerprint; only an end with status `error` has one.
    pub error_fingerprint: Option<ErrorFingerprint>,
}

impl ToolCallEndRow {
    /// The fingerprint of this end in `harness`'s rows, over its exit code and the template of
    /// its `core_content_errors` row, if it has one; none unless its status is `error`.
    pub fn fingerprint(
        &self,
        harness: &HarnessKind,
        message_template: Option<&str>,
    ) -> Option<ErrorFingerprint> {
        failure_fingerprint(
            CoreTable::ToolCallEnd,
            harness,
            self.status,
            self.exit_code,
            message_template,
        )
    }
}

pub(super) const END_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("end_time"),
    Column::meta("status"),
    Column::meta("result_size_bytes"),
    Column::meta("spawned_session_id"),
    Column::meta("spawned_agent_type"),
    Column::meta("exit_code"),
    Column::meta("error_fingerprint"),
];

/// A `core_tool_call_otel` row: what OTel knows about a tool call that its owner doesn't, under
/// the tool call's `event_id`.
///
/// A facet, not an end fact: the rollout or transcript writes the call's `core_tool_call_end`
/// under the same id, and only an id's first row is stored, so these facts could be lost there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallOtelRow {
    /// The row header; `event_id` is the tool call's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The turn, when the record names it.
    pub turn_id: Option<TurnId>,
    /// How long the tool ran.
    pub duration_ms: Option<u64>,
    /// Whether the tool reports it ran (Codex `codex.tool_result` `success`): its own verdict,
    /// not an exit status, so a command that exits non-zero can still have run.
    pub codex_has_run: Option<bool>,
    /// The class of a failed call's error, as Claude Code's `tool_result` names it (`error_type`:
    /// the error's class, `Error:<code>` with an errno-style code such as `ENOENT`, its name such
    /// as `ShellError`, `Error` or `UnknownError`, never message text); null on a call that
    /// succeeded and for another harness.
    pub claude_code_error_type: Option<ErrorClass>,
}

pub(super) const OTEL_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("duration_ms"),
    Column::meta("codex_has_run"),
    Column::meta("claude_code_error_type"),
];

/// A `core_tool_call_decision` row: a permission decision on a tool call and who made it.
///
/// Codex can decide a call twice, as when its config approves a sandboxed run and the person is
/// then asked about an unsandboxed retry, so readers take its latest row by `ts`. Claude Code
/// keeps distinct decisions so readers can reject conflicting answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallDecisionRow {
    /// The decision's own id derives from the call and time, plus the session, turn, answer
    /// and source for Claude Code.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The turn, when the record names it.
    pub turn_id: Option<TurnId>,
    /// The `event_id` of the tool call it decides.
    pub tool_call_id: EventId,
    /// The permission decision.
    pub permission_decision: PermissionDecision,
    /// Who made it.
    pub decision_source: DecisionSource,
}

pub(super) const DECISION_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("tool_call_id"),
    Column::meta("permission_decision"),
    Column::meta("decision_source"),
];

string_enum! {
    /// How a shell call's command parsed.
    pub enum ShellParseStatus {
        /// Parsed with no recovery.
        Clean => "clean",
        /// Parsed after the parser recovered from an error; the stages are its best reading.
        Recovered => "recovered",
        /// The parser stopped on an error, so no stages are stored.
        Fatal => "fatal",
        /// The parser panicked, so no stages are stored.
        Panicked => "panicked",
    }
}

/// One simple command of a shell command line whose program is known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellStage {
    /// The program's file name after wrappers (`sudo`, `env`, `timeout`) are stripped; the
    /// wrapper itself when it runs no command (`command -v jq`, `sudo -l`) or has none after it
    /// (`env`, `sudo -u root`).
    pub program: Box<str>,
    /// The word after the program, only for programs on the declared subcommand list and only
    /// when that word is a plain name (`git status`, `cargo test`); a declared nested subcommand
    /// keeps its next plain word too, after a space (`gh pr create` is `pr create`).
    pub subcommand: Option<Box<str>>,
}

/// The program and subcommand of the [`ShellStage`] that opens a pull request, `gh pr create`,
/// which the sessions feature pairs with the pull request it opened.
pub const PR_CREATE_STAGE: (&str, &str) = ("gh", "pr create");

/// A `core_tool_call_shell` row: the programs a shell call ran, under the tool call's
/// `event_id`. The command itself stays content in `core_content_tool_io`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallShellRow {
    /// The row header; `event_id` is the tool call's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, so its shell calls read without a join.
    pub session_id: SessionId,
    /// How the command parsed.
    pub parse_status: ShellParseStatus,
    /// Every simple command, in source order; empty when the parse is fatal or panicked. A
    /// stage is `None` when its program isn't knowable: the word isn't a plain command name (an
    /// expansion such as `$EDITOR`, an option or an assignment), or a wrapper's options leave it
    /// unknown (`env -S 'git status'`).
    pub stages: Box<[Option<ShellStage>]>,
}

pub(super) const SHELL_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("parse_status"),
    Column::meta("stages"),
];

/// A `core_content_tool_io` row: a tool call's arguments, under its `event_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentToolIoRow {
    /// The row header; `event_id` is the tool call's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, so its tool calls read without a join.
    pub session_id: SessionId,
    /// The arguments as the harness wrote them, usually JSON.
    pub arguments: Box<str>,
    /// The secret values masked out of the content columns, by the index their
    /// `[secret:<rule>:<index>]` placeholders name; empty when nothing was masked.
    pub secrets: Box<[Box<str>]>,
}

pub(super) const CONTENT_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::content("arguments"),
    Column::secret("secrets"),
];

/// A `core_content_tool_results` row: a tool call's result, from its end record, under the tool
/// call's `event_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentToolResultRow {
    /// The row header; `event_id` is the tool call's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, so its tool results read without a join.
    pub session_id: SessionId,
    /// The result as the harness wrote it.
    pub result: Box<str>,
    /// The secret values masked out of the content columns, by the index their
    /// `[secret:<rule>:<index>]` placeholders name; empty when nothing was masked.
    pub secrets: Box<[Box<str>]>,
}

pub(super) const CONTENT_RESULT_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::content("result"),
    Column::secret("secrets"),
];

string_newtype! {
    /// A Codex code-mode cell: the run one model-level `exec` call starts, as Codex's `cell.id`
    /// names it. Codex numbers cells from 1 in every process, so an id is unique only within its
    /// turn.
    pub struct CodexCellId, checked by check_non_empty;
}

string_enum! {
    /// How a Codex tool call relates to its code-mode cell.
    pub enum CodexCellRole {
        /// The model-level `exec` call (`call_…`) that started the cell, from its
        /// `code_mode.handler.execute` span.
        Exec => "exec",
        /// A command (`exec-…`) that ran inside the cell, from its
        /// `codex.code_mode.nested_tool_dispatched` span event.
        Nested => "nested",
        /// A model-level `wait` call (`call_…`) that waited on or ended a live cell, from its
        /// `code_mode.handler.wait` span.
        Wait => "wait",
    }
}

/// A `core_codex_tool_call_cell` row: the code-mode cell a Codex tool call started, ran in or
/// waited on, under the tool call's `event_id`.
///
/// A command links to the `exec` call with its session, turn and cell: Codex numbers cells from 1
/// in every process, so a resumed session reuses cell ids, but a cell's commands carry the turn
/// of the `exec` call that started it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexToolCallCellRow {
    /// The row header; `event_id` is the tool call's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The turn the row's span or span event names: the `exec` call's for an `exec` or nested
    /// row, and the `wait` call's own for a `wait` row, which therefore doesn't join its cell by
    /// turn.
    pub turn_id: TurnId,
    /// The code-mode cell the call started, ran in or waited on, unique only within the turn of
    /// the `exec` call that started it.
    pub cell_id: CodexCellId,
    /// Whether the call started the cell, ran inside it or waited on it.
    pub role: CodexCellRole,
    /// How an `exec` or `wait` call ended, as its handler span's last `outcome` states it:
    /// `cancelled` for a call whose future was dropped. Null for an inner command, whose end
    /// holds it.
    pub status: Option<StepStatus>,
}

pub(super) const CODEX_CELL_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("cell_id"),
    Column::meta("role"),
    Column::meta("status"),
];

/// A `core_codex_tool_call_item` row: a Codex tool call's outcome and attribution, under the tool
/// call's `event_id`, holding only what the call's end lacks.
///
/// It comes from the call's completed turn item or, in a Legacy thread, its `mcp_tool_call_end`
/// or `patch_apply_end` line. A multi-agent v2 `spawn_agent` call writes its
/// `CollabAgentToolCall` item only to analytics, so its row comes from its subagent's start, a
/// `SubAgentActivity` item or, in a Legacy thread, a `sub_agent_activity` line, and holds only
/// the session that start's `agent_thread_id` names. A facet, because another record owns the
/// call's `core_tool_call_end`: a model-level call's (`call_…`) output, whose status is
/// `unknown` because the rollout keeps no success flag, or an inner command's (`exec-…`) own
/// item, whose end holds its status, exit code and spawned session. Readers take this row's
/// status, else the end's, through `scry_query::tool_call_status_sql`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexToolCallItemRow {
    /// The row header; `event_id` is the tool call's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The turn, when the record names it.
    pub turn_id: Option<TurnId>,
    /// When the call completed.
    pub end_time: DateTime<Utc>,
    /// How it ended: `denied` for a declined call, `cancelled` for an interrupted one; null for
    /// an inner command, whose end holds it.
    pub status: Option<StepStatus>,
    /// A command's exit code; Codex writes -1 for one that failed to run or was declined. Null
    /// for an inner command, whose end holds it.
    pub exit_code: Option<i32>,
    /// How long the work took: the command's run or the MCP request, not an approval wait. Null
    /// for the zero Codex writes for an error or a decline (core/src/tools/events.rs:538-557).
    pub duration_ms: Option<u64>,
    /// The failure's fingerprint; only a row with status `error` has one.
    pub error_fingerprint: Option<ErrorFingerprint>,
    /// An MCP call's app connector.
    pub connector_id: Option<Box<str>>,
    /// The plugin an MCP call's tool came from.
    pub plugin_id: Option<Box<str>>,
    /// An MCP call's app, as Codex names it (`Linear`).
    pub app_name: Option<Box<str>>,
    /// An MCP call's app action.
    pub action_name: Option<Box<str>>,
    /// The app link an MCP call went through, by its key (`link_calendar`).
    pub link_id: Option<Box<str>>,
    /// Whether an MCP call's tool is annotated read-only, not whether the call wrote nothing.
    pub read_only_hint: Option<bool>,
    /// The session a `spawn_agent` call started; null for an inner command, whose end holds it.
    pub spawned_session_id: Option<SessionId>,
    /// The byte length of the output an inner command's item records, which went to its code-mode
    /// cell, not the model; null for a model-level call, whose end holds its size, and for an
    /// item that records none.
    pub result_size_bytes: Option<u64>,
}

impl CodexToolCallItemRow {
    /// The fingerprint of this outcome in `harness`'s rows, over its exit code and the template
    /// of its `core_content_errors` row, if it has one; none unless its status is `error`. Its
    /// own table keeps it apart from an identical inner command's end.
    pub fn fingerprint(
        &self,
        harness: &HarnessKind,
        message_template: Option<&str>,
    ) -> Option<ErrorFingerprint> {
        failure_fingerprint(
            CoreTable::CodexToolCallItem,
            harness,
            self.status?,
            self.exit_code,
            message_template,
        )
    }
}

pub(super) const CODEX_ITEM_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("end_time"),
    Column::meta("status"),
    Column::meta("exit_code"),
    Column::meta("duration_ms"),
    Column::meta("error_fingerprint"),
    Column::meta("connector_id"),
    Column::meta("plugin_id"),
    Column::meta("app_name"),
    Column::meta("action_name"),
    Column::meta("link_id"),
    Column::meta("read_only_hint"),
    Column::meta("spawned_session_id"),
    Column::meta("result_size_bytes"),
];

string_enum! {
    /// What a person was waited on for.
    pub enum WaitKind {
        /// A permission prompt.
        Permission => "permission",
        /// A question to the person, or an idle prompt.
        UserInput => "user_input",
    }
}

/// A `core_wait` row: time a harness waited on a person. Its tool call is the step header's
/// `parent_event_id` when the record names it, else a `parent_tool_call` link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The step header.
    #[serde(flatten)]
    pub step: StepHeader,
    /// What the person was waited on for.
    pub kind: WaitKind,
}

pub(super) const WAIT_COLUMNS: &[Column] = &[Column::meta("kind")];

/// A `core_wait_end` row: a wait's end, under the wait's `event_id` when the end record
/// names it, else under its own and joined to the wait by an `end_of` link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitEndRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session, which places the row in a link unit.
    pub session_id: SessionId,
    /// The turn, when the end record names it.
    pub turn_id: Option<TurnId>,
    /// When the wait ended.
    pub end_time: DateTime<Utc>,
    /// How it ended.
    pub status: StepStatus,
    /// The permission decision that ended it.
    pub permission_decision: Option<PermissionDecision>,
    /// Who made the decision.
    pub decision_source: Option<DecisionSource>,
}

pub(super) const WAIT_END_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("end_time"),
    Column::meta("status"),
    Column::meta("permission_decision"),
    Column::meta("decision_source"),
];

string_newtype! {
    /// A hook event, as the harness names it (`PreToolUse`, `PostModelRequest`).
    pub struct HookEvent, checked by check_non_empty;
}

/// A `core_hook_run` row: one run of a user's hook command, or of scry's capture hook when it
/// failed or was stopped.
///
/// It is keyed on the harness record of the run, such as a Claude Code transcript's hook
/// attachment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookRunRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The step header.
    #[serde(flatten)]
    pub step: StepHeader,
    /// The hook event.
    pub event: HookEvent,
    /// The command the hook ran, when the record names it.
    pub command: Option<Box<str>>,
    /// Its exit code.
    pub exit_code: Option<i32>,
    /// How long it ran.
    pub duration_ms: Option<u64>,
    /// The failure's fingerprint; only a run with status `error` has one.
    pub error_fingerprint: Option<ErrorFingerprint>,
}

impl HookRunRow {
    /// The fingerprint of this run in `harness`'s rows, over its exit code and the template of
    /// its `core_content_errors` row, if it has one; none unless its status is `error`.
    pub fn fingerprint(
        &self,
        harness: &HarnessKind,
        message_template: Option<&str>,
    ) -> Option<ErrorFingerprint> {
        failure_fingerprint(
            CoreTable::HookRun,
            harness,
            self.step.status,
            self.exit_code,
            message_template,
        )
    }
}

/// The fingerprint of a step in `table` that ended with `status`, only when that is a failure.
fn failure_fingerprint(
    table: CoreTable,
    harness: &HarnessKind,
    status: StepStatus,
    exit_code: Option<i32>,
    message_template: Option<&str>,
) -> Option<ErrorFingerprint> {
    matches!(status, StepStatus::Error).then(|| {
        ErrorFingerprint::derive(
            table,
            harness,
            ErrorFacts {
                class: None,
                api_error_code: None,
                http_status: None,
                exit_code,
                message_template,
            },
        )
    })
}

pub(super) const HOOK_RUN_COLUMNS: &[Column] = &[
    Column::meta("event"),
    // A command line can name paths and accounts.
    Column::identity("command"),
    Column::meta("exit_code"),
    Column::meta("duration_ms"),
    Column::meta("error_fingerprint"),
];

/// A `core_claude_code_hook_event_run` row: one firing of a Claude Code hook event.
///
/// Every hook command the event's matchers selected runs together, and OTel
/// `hook_execution_complete` sums them. Its runs are `core_hook_run` rows only where a record
/// names each one, so the counts here are its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCodeHookEventRunRow {
    /// The row header; `event_id` is derived from the event's session, sequence and time.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session the hooks ran in: the subagent's when `agent_id` names one.
    pub session_id: SessionId,
    /// The turn, when the event names it.
    pub turn_id: Option<TurnId>,
    /// The hook event.
    pub event: HookEvent,
    /// What the event's matchers were checked against: the tool of a tool event (`Bash`), the
    /// agent type of `SubagentStart`, the source of `SessionStart`; null for an event without
    /// one.
    pub match_query: Option<Box<str>>,
    /// When the last hook finished.
    pub end_time: DateTime<Utc>,
    /// How long the hooks ran, from the first start to the last finish.
    pub duration_ms: Option<u64>,
    /// The hook commands run.
    pub hook_count: Option<u64>,
    /// Those that succeeded.
    pub success_count: Option<u64>,
    /// Those that blocked the action (exit code 2, or a blocking decision).
    pub blocking_count: Option<u64>,
    /// Those that failed without blocking.
    pub non_blocking_error_count: Option<u64>,
    /// Those cancelled, by a timeout or an abort.
    pub cancelled_count: Option<u64>,
    /// Characters the successful hooks printed.
    pub stdout_chars: Option<u64>,
    /// Characters of context the hooks added for the model.
    pub additional_context_chars: Option<u64>,
    /// Characters of messages the hooks showed the person.
    pub system_message_chars: Option<u64>,
    /// Characters of a first user message the hooks supplied.
    pub initial_user_message_chars: Option<u64>,
    /// Hook outputs saved to files because they were too long to inline.
    pub persisted_output_count: Option<u64>,
    /// Whether only managed (policy) hooks may run.
    pub is_managed_only: Option<bool>,
    /// Whether the session runs in safe mode.
    pub is_safe_mode: Option<bool>,
}

string_enum! {
    /// A Claude Code hook event that times its tool call (`core_claude_code_tool_hook.event`).
    pub enum ClaudeCodeToolHookEvent {
        /// Runs just before the call's permission check.
        PreToolUse => "PreToolUse",
        /// Runs after the call succeeded.
        PostToolUse => "PostToolUse",
        /// Runs after the call failed.
        PostToolUseFailure => "PostToolUseFailure",
    }
}

/// A `core_claude_code_tool_hook` row: when Claude Code fired a tool hook event for a tool
/// call, as the agent received scry's capture hook's payload.
///
/// The capture hook's payload names its tool call, so its time orders the call's permission
/// check against the waits of its turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeCodeToolHookRow {
    /// The row header; `event_id` is derived from the capture hook's `scry.hook_id`.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session the hook fired in: the subagent's when `agent_id` names one.
    pub session_id: SessionId,
    /// The turn, when the payload names it.
    pub turn_id: Option<TurnId>,
    /// The `event_id` of the tool call the payload names.
    pub tool_call_id: EventId,
    /// The hook event.
    pub event: ClaudeCodeToolHookEvent,
    /// When the agent received the payload, as the hook fired.
    pub fired_at: DateTime<Utc>,
}

pub(super) const CLAUDE_CODE_TOOL_HOOK_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("tool_call_id"),
    Column::meta("event"),
    Column::meta("fired_at"),
];

/// A `core_codex_tool_hook` row: a tool call Codex's `PreToolUse` hook named before it ran, as
/// the agent received scry's capture hook's payload.
///
/// `PermissionRequest` names no call but carries the same turn, tool and input, so the wait
/// linker finds a prompt's call through this row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexToolHookRow {
    /// The row header; `event_id` is derived from the capture hook's `scry.hook_id`.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session of the thread the hook fired in.
    pub session_id: SessionId,
    /// The turn, when the payload names it.
    pub turn_id: Option<TurnId>,
    /// The `event_id` of the tool call the payload names.
    pub tool_call_id: EventId,
}

pub(super) const CODEX_TOOL_HOOK_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("tool_call_id"),
];

pub(super) const CLAUDE_CODE_HOOK_EVENT_RUN_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("event"),
    // A tool, agent type or session source, never arguments.
    Column::meta("match_query"),
    Column::meta("end_time"),
    Column::meta("duration_ms"),
    Column::meta("hook_count"),
    Column::meta("success_count"),
    Column::meta("blocking_count"),
    Column::meta("non_blocking_error_count"),
    Column::meta("cancelled_count"),
    Column::meta("stdout_chars"),
    Column::meta("additional_context_chars"),
    Column::meta("system_message_chars"),
    Column::meta("initial_user_message_chars"),
    Column::meta("persisted_output_count"),
    Column::meta("is_managed_only"),
    Column::meta("is_safe_mode"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, id, id_in, step, time};

    #[test]
    fn every_kind_but_builtin_has_its_own_category() {
        assert_eq!(
            ToolKind::Subagent.category(),
            Some(ToolCategory::AgentMessage)
        );
        assert_eq!(ToolKind::Skill.category(), Some(ToolCategory::Other));
        assert_eq!(ToolKind::Mcp.category(), Some(ToolCategory::Other));
        assert_eq!(ToolKind::Builtin.category(), None);
    }

    pub(crate) fn tool_call_row() -> ToolCallRow {
        ToolCallRow {
            header: header(CoreTable::ToolCall, "toolu-1"),
            step: step(),
            native_id: "toolu-1".parse().expect("valid id"),
            name: "mcp__linear__get_issue".parse().expect("valid name"),
            kind: ToolKind::Mcp,
            category: Some(ToolCategory::Other),
            server: Some("linear".into()),
            codex_namespace: None,
            skill_name: Some("pdf".parse().expect("valid skill name")),
            requested_agent_type: Some("Explore".parse().expect("valid agent type")),
            arguments_size_bytes: Some(42),
            arguments_digest: Some(ArgumentsDigest::of("{}")),
        }
    }

    #[test]
    fn tool_call_round_trip() {
        assert_round_trip(CoreTable::ToolCall, &tool_call_row());
    }

    #[test]
    fn equal_arguments_give_one_digest_and_other_arguments_another() {
        let digest = ArgumentsDigest::of(r#"{"command":"ls"}"#);
        assert_eq!(ArgumentsDigest::of(r#"{"command":"ls"}"#), digest);
        assert_ne!(ArgumentsDigest::of(r#"{"command":"ls -a"}"#), digest);
        // The value is stored and compared across releases, so its bytes are fixed: the head
        // of SHA-256 over nothing.
        assert_eq!(
            ArgumentsDigest::of(""),
            ArgumentsDigest(0xe3b0_c442_98fc_1c14)
        );
    }

    #[test]
    fn a_stored_tool_call_refuses_an_empty_skill_name() {
        let mut stored = serde_json::to_value(tool_call_row()).expect("serializes");
        stored["skill_name"] = serde_json::json!("");
        assert!(serde_json::from_value::<ToolCallRow>(stored).is_err());
    }

    pub(crate) fn tool_call_decision_row() -> ToolCallDecisionRow {
        ToolCallDecisionRow {
            header: header(CoreTable::ToolCallDecision, "toolu-1"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            tool_call_id: id_in(CoreTable::ToolCall, "toolu-1"),
            permission_decision: "accept".parse().expect("valid decision"),
            decision_source: "config".parse().expect("valid source"),
        }
    }

    #[test]
    fn tool_call_decision_round_trip() {
        assert_round_trip(CoreTable::ToolCallDecision, &tool_call_decision_row());
    }

    pub(crate) fn content_tool_io_row() -> ContentToolIoRow {
        ContentToolIoRow {
            header: header(CoreTable::ToolCall, "toolu-1"),
            session_id: id("s-1"),
            arguments: r#"{"command":"ls"}"#.into(),
            secrets: Box::default(),
        }
    }

    #[test]
    fn content_tool_io_round_trip() {
        assert_round_trip(CoreTable::ContentToolIo, &content_tool_io_row());
    }

    pub(crate) fn tool_call_end_row() -> ToolCallEndRow {
        ToolCallEndRow {
            header: header(CoreTable::ToolCall, "toolu-1"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            end_time: time(7),
            status: StepStatus::Ok,
            result_size_bytes: Some(2048),
            spawned_session_id: Some(id("s-2")),
            spawned_agent_type: Some("general-purpose".parse().expect("a valid agent type")),
            exit_code: Some(1),
            error_fingerprint: None,
        }
    }

    #[test]
    fn tool_call_end_round_trip() {
        assert_round_trip(CoreTable::ToolCallEnd, &tool_call_end_row());
    }

    pub(crate) fn tool_call_otel_row() -> ToolCallOtelRow {
        ToolCallOtelRow {
            header: header(CoreTable::ToolCallOtel, "call-1"),
            session_id: id("s-1"),
            turn_id: None,
            duration_ms: Some(150),
            codex_has_run: Some(false),
            claude_code_error_type: Some("ShellError".parse().expect("a class")),
        }
    }

    #[test]
    fn tool_call_otel_round_trip() {
        assert_round_trip(CoreTable::ToolCallOtel, &tool_call_otel_row());
    }

    pub(crate) fn tool_call_shell_row() -> ToolCallShellRow {
        ToolCallShellRow {
            header: header(CoreTable::ToolCall, "toolu-1"),
            session_id: id("s-1"),
            parse_status: ShellParseStatus::Recovered,
            stages: Box::new([
                Some(ShellStage {
                    program: "git".into(),
                    subcommand: Some("status".into()),
                }),
                None,
            ]),
        }
    }

    #[test]
    fn tool_call_shell_round_trip() {
        assert_round_trip(CoreTable::ToolCallShell, &tool_call_shell_row());
    }

    pub(crate) fn content_tool_result_row() -> ContentToolResultRow {
        ContentToolResultRow {
            header: header(CoreTable::ToolCall, "toolu-1"),
            session_id: id("s-1"),
            result: "README.md".into(),
            secrets: Box::default(),
        }
    }

    #[test]
    fn content_tool_result_round_trip() {
        assert_round_trip(CoreTable::ContentToolResults, &content_tool_result_row());
    }

    pub(crate) fn codex_tool_call_cell_row() -> CodexToolCallCellRow {
        CodexToolCallCellRow {
            header: header(CoreTable::ToolCall, "exec-1"),
            session_id: id("s-1"),
            turn_id: id("t-1"),
            cell_id: "cell-1".parse().expect("valid cell id"),
            role: CodexCellRole::Nested,
            status: None,
        }
    }

    #[test]
    fn codex_tool_call_cell_round_trip() {
        assert_round_trip(CoreTable::CodexToolCallCell, &codex_tool_call_cell_row());
    }

    pub(crate) fn codex_tool_call_item_row() -> CodexToolCallItemRow {
        CodexToolCallItemRow {
            header: header(CoreTable::CodexToolCallItem, "call-1"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            end_time: time(7),
            status: Some(StepStatus::Error),
            exit_code: Some(2),
            duration_ms: Some(1500),
            error_fingerprint: None,
            connector_id: Some("connector-1".into()),
            plugin_id: Some("plugin-1".into()),
            app_name: Some("Linear".into()),
            action_name: Some("get".into()),
            link_id: Some("link-1".into()),
            read_only_hint: Some(true),
            spawned_session_id: Some(id("s-2")),
            result_size_bytes: Some(512),
        }
    }

    #[test]
    fn a_codex_item_groups_only_failures_by_exit_code() {
        let mut item = codex_tool_call_item_row();
        let failure = item
            .fingerprint(&HarnessKind::Codex, None)
            .expect("a failed item has a fingerprint");
        item.exit_code = Some(1);
        let other = item
            .fingerprint(&HarnessKind::Codex, None)
            .expect("exit code 1 also has a fingerprint");
        assert_ne!(other, failure);
        item.status = Some(StepStatus::Ok);
        assert_eq!(item.fingerprint(&HarnessKind::Codex, None), None);
    }

    #[test]
    fn codex_tool_call_item_round_trip() {
        assert_round_trip(CoreTable::CodexToolCallItem, &codex_tool_call_item_row());
    }

    pub(crate) fn wait_row() -> WaitRow {
        WaitRow {
            header: header(CoreTable::Wait, "w-1"),
            step: step(),
            kind: WaitKind::Permission,
        }
    }

    #[test]
    fn wait_round_trip() {
        assert_round_trip(CoreTable::Wait, &wait_row());
    }

    pub(crate) fn wait_end_row() -> WaitEndRow {
        WaitEndRow {
            header: header(CoreTable::Wait, "w-1"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            end_time: time(7),
            status: StepStatus::Ok,
            permission_decision: Some("reject".parse().expect("valid decision")),
            decision_source: Some("user_temporary".parse().expect("valid source")),
        }
    }

    #[test]
    fn wait_end_round_trip() {
        assert_round_trip(CoreTable::WaitEnd, &wait_end_row());
    }

    pub(crate) fn hook_run_row() -> HookRunRow {
        HookRunRow {
            header: header(CoreTable::HookRun, "h-1"),
            step: step(),
            event: "PreToolUse".parse().expect("valid event"),
            command: Some("scry hook claude-code".into()),
            exit_code: Some(0),
            duration_ms: Some(12),
            error_fingerprint: None,
        }
    }

    #[test]
    fn hook_run_round_trip() {
        assert_round_trip(CoreTable::HookRun, &hook_run_row());
    }

    pub(crate) fn claude_code_hook_event_run_row() -> ClaudeCodeHookEventRunRow {
        ClaudeCodeHookEventRunRow {
            header: header(CoreTable::ClaudeCodeHookEventRun, "s-1/7"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            event: "PostToolUse".parse().expect("valid event"),
            match_query: Some("Bash".into()),
            end_time: time(3),
            duration_ms: Some(518),
            hook_count: Some(5),
            success_count: Some(4),
            blocking_count: Some(0),
            non_blocking_error_count: Some(1),
            cancelled_count: Some(0),
            stdout_chars: Some(120),
            additional_context_chars: Some(0),
            system_message_chars: Some(0),
            initial_user_message_chars: Some(0),
            persisted_output_count: Some(0),
            is_managed_only: Some(false),
            is_safe_mode: Some(false),
        }
    }

    pub(crate) fn claude_code_tool_hook_row() -> ClaudeCodeToolHookRow {
        ClaudeCodeToolHookRow {
            header: header(CoreTable::ClaudeCodeToolHook, "h-1"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            tool_call_id: id_in(CoreTable::ToolCall, "toolu-1"),
            event: "PreToolUse".parse().expect("valid event"),
            fired_at: time(2),
        }
    }

    #[test]
    fn claude_code_tool_hook_round_trip() {
        assert_round_trip(CoreTable::ClaudeCodeToolHook, &claude_code_tool_hook_row());
    }

    pub(crate) fn codex_tool_hook_row() -> CodexToolHookRow {
        CodexToolHookRow {
            header: header(CoreTable::CodexToolHook, "h-1"),
            session_id: id("s-1"),
            turn_id: Some(id("t-1")),
            tool_call_id: id_in(CoreTable::ToolCall, "call-1"),
        }
    }

    #[test]
    fn codex_tool_hook_round_trip() {
        assert_round_trip(CoreTable::CodexToolHook, &codex_tool_hook_row());
    }

    #[test]
    fn claude_code_hook_event_run_round_trip() {
        assert_round_trip(
            CoreTable::ClaudeCodeHookEventRun,
            &claude_code_hook_event_run_row(),
        );
    }

    #[test]
    fn only_a_failed_end_or_hook_run_has_a_fingerprint_over_its_own_exit_code() {
        let end = |status, exit_code| ToolCallEndRow {
            header: header(CoreTable::ToolCallEnd, "toolu-1"),
            session_id: id("s-1"),
            turn_id: None,
            end_time: time(7),
            status,
            result_size_bytes: None,
            spawned_session_id: None,
            spawned_agent_type: None,
            exit_code,
            error_fingerprint: None,
        };
        let run = |status, exit_code| HookRunRow {
            header: header(CoreTable::HookRun, "h-1"),
            step: StepHeader { status, ..step() },
            event: "PostToolUse".parse().expect("valid event"),
            command: None,
            exit_code,
            duration_ms: None,
            error_fingerprint: None,
        };
        let harness = HarnessKind::ClaudeCode;
        for status in [
            StepStatus::Ok,
            StepStatus::Cancelled,
            StepStatus::Denied,
            StepStatus::Unknown,
        ] {
            assert_eq!(end(status, Some(1)).fingerprint(&harness, None), None);
            assert_eq!(run(status, Some(1)).fingerprint(&harness, Some("x")), None);
        }

        let failed_end =
            |exit_code, template| end(StepStatus::Error, exit_code).fingerprint(&harness, template);
        let failed_run =
            |exit_code, template| run(StepStatus::Error, exit_code).fingerprint(&harness, template);
        let fingerprints = [
            failed_end(Some(1), None),
            failed_end(Some(2), None),
            failed_end(None, Some("<num>")),
            failed_run(Some(1), None),
            failed_run(None, Some("<num>")),
        ];
        assert!(fingerprints.iter().all(Option::is_some));
        // Each exit code, template and table groups apart.
        let distinct: std::collections::HashSet<_> = fingerprints.iter().collect();
        assert_eq!(distinct.len(), fingerprints.len());
    }
}
