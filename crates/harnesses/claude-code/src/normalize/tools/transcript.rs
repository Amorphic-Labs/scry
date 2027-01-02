//! Transcript lines to tool calls with their arguments, their ends with their results and a
//! failure's message template, the hook runs the hook attachments and the `Stop` hook summaries
//! record, the session events the title, name, folder and worktree lines carry, and the
//! artifacts the link lines record.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_pipeline::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawRecord, RawSignal, RowContext, RuleName,
    SkipRule, SkippedRecord, message_template, shell_row,
};
use scry_schema::{
    AgentType, ArgumentsDigest, Artifact, ArtifactRow, ContentToolIoRow, ContentToolResultRow,
    CoreRow, CoreTable, EventId, FallibleRow, HarnessKind, HookEvent, HookRunRow, MessageRole,
    NativeId, NormalizerId, SessionEventRow, SessionId, SkillName, StepHeader, StepStatus,
    StoredResult, ToolCallEndRow, ToolCallRow, ToolKind, ToolName,
};
use serde::Deserialize;
use serde_json::value::RawValue;

use super::category::{category, runs_bash};
use super::{OWNER, Place, ToolHook, is_subagent_tool, tool_call_id};
use crate::capture::{ids, is_fork_copy, is_scry_hook, lenient};
use crate::normalize::conversation::{EntryShape, FORK_COPY, ZERO_USAGE_COPY, ended_step};
use crate::normalize::inventory::{TOOLS_TRANSCRIPT, TRANSCRIPT_KINDS, transcript_kind};
use crate::normalize::{ForkedFrom, Identity, workflow_run_attributes};

/// Maps each `tool_use` block of an assistant line to a `core_tool_call` row and its
/// arguments, each `tool_result` block of a user line to the call's `core_tool_call_end` row and
/// its result, each hook result attachment and each `Stop` run only a summary records to a
/// `core_hook_run` row, each title, name, moved working folder or worktree line to a
/// `core_session_event` row, and each pull request or frame link line to a `core_artifact`
/// row, or to an `artifacts_published` event when it names no frame. Other lines, and a forked
/// session's copies of another session's lines, write nothing here.
pub(super) struct TranscriptNormalizer(Identity);

impl TranscriptNormalizer {
    pub(super) fn new() -> Self {
        Self(Identity::new(
            TOOLS_TRANSCRIPT,
            [Arc::clone(&TRANSCRIPT_KINDS)],
        ))
    }
}

/// A content block's `type`, which is always text.
#[derive(Deserialize)]
struct Kind<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
}

/// A prompt, an answer or a title line with no tool block: its message is the conversation
/// module's.
const NO_TOOL_BLOCK: SkipRule = SkipRule {
    name: RuleName::new("no_tool_block"),
    source: "Claude Code 2.1.312 writes `tool_use` and `tool_result` as content blocks of \
             `assistant` and `user` lines",
    record: SkippedRecord::Copy,
};

/// The attachment of a successful run of scry's capture hook (`scry hook`), which is no run of
/// the user's hooks: the payload it forwarded writes what it carries, and no hook run.
const CAPTURE_HOOK_ATTACHMENT: SkipRule = SkipRule {
    name: RuleName::new("capture_hook_attachment"),
    source: "Claude Code 2.1.312's hook result attachments record every command hook run \
             (`hook_success`, `hook_non_blocking_error`, `hook_cancelled` with `command`); \
             scry's is the command `capture/plan.rs` writes, which exits 0 once it has run, so \
             only its `hook_success` follows a forwarded payload",
    record: SkippedRecord::NothingToWrite,
};

/// A `Stop` hook summary whose runs their own attachments record: Claude Code lists each run's
/// command in `hookInfos`, with the duration of its `hook_success` or `hook_non_blocking_error`
/// attachment, and collects failures' text in `hookErrors`, so only a run that blocked with no
/// attachment, whose text opens with `[<command>]: `, is the summary's own.
const HOOK_SUMMARY: SkipRule = SkipRule {
    name: RuleName::new("hook_summary"),
    source: "Claude Code 2.1.312 fills a `stop_hook_summary`'s `hookInfos` from each `Stop` hook's \
             `hook_progress` `command`, with `durationMs` from the attachment that names that \
             command, and its `hookErrors` from each `hook_non_blocking_error`'s `stderr`, each \
             `hook_error_during_execution`'s `content` and each block's `blockingError`; it writes \
             a block of an exit 2 or an unmet prompt hook as `[<command>]: <reason>` with no \
             attachment, and a JSON `decision: block` as its reason with a `hook_blocking_error` \
             attachment",
    record: SkippedRecord::Copy,
};

/// A fork's copy of the parent's subagent call or its placeholder result.
const FORK_LAUNCH: SkipRule = SkipRule {
    name: RuleName::new("fork_launch"),
    source: "Claude Code 2.1.312 copies the parent's tool use and supplies a placeholder result \
             before the fork directive",
    record: SkippedRecord::Copy,
};

/// A title or name line with an empty title, which names nothing.
const EMPTY_TITLE: SkipRule = SkipRule {
    name: RuleName::new("empty_title"),
    source: "Claude Code 2.1.312 writes `ai-title`, `custom-title` and `agent-name` lines",
    record: SkippedRecord::NothingToWrite,
};

scry_pipeline::read_kinds! {
    /// A transcript line this normalizer reads, by its `type`, then `/attachment.type` for an
    /// attachment line and `/subtype` for a `system` line; the stream's inventory routes no
    /// other.
    pub(crate) enum ReadKind {
        Assistant => "assistant",
        User => "user",
        AiTitle => "ai-title",
        CustomTitle => "custom-title",
        AgentName => "agent-name",
        Relocated => "relocated",
        WorktreeState => "worktree-state",
        PrLink => "pr-link",
        FrameLink => "frame-link",
        HookSuccess => "attachment/hook_success",
        HookNonBlockingError => "attachment/hook_non_blocking_error",
        HookBlockingError => "attachment/hook_blocking_error",
        HookErrorDuringExecution => "attachment/hook_error_during_execution",
        HookCancelled => "attachment/hook_cancelled",
        StopHookSummary => "system/stop_hook_summary",
    }
}

/// How a hook run a hook result attachment records ended.
#[derive(Clone, Copy)]
enum HookResult {
    Success,
    NonBlockingError,
    /// The run blocked what it ran for, by exiting 2 or answering `block`, which Claude Code
    /// 2.1.312 logs as an `error` outcome.
    BlockingError,
    /// The run failed around its command: its input couldn't be prepared, or its result
    /// couldn't be handled.
    ErrorDuringExecution,
    Cancelled,
}

impl HookResult {
    /// The status of the run.
    const fn status(self) -> StepStatus {
        match self {
            Self::Success => StepStatus::Ok,
            Self::NonBlockingError | Self::BlockingError | Self::ErrorDuringExecution => {
                StepStatus::Error
            }
            Self::Cancelled => StepStatus::Cancelled,
        }
    }
}

/// A hook result attachment's line: a `hook_success`, `hook_non_blocking_error`,
/// `hook_error_during_execution`, `hook_cancelled` or `hook_blocking_error` attachment (Claude Code
/// 2.1.312).
#[derive(Deserialize)]
struct HookLine<'a> {
    timestamp: DateTime<Utc>,
    #[serde(borrow)]
    attachment: HookAttachment<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookAttachment<'a> {
    hook_event: HookEvent,
    /// The tool call a tool event's hook ran for; another event's is a random id.
    #[serde(rename = "toolUseID", default, deserialize_with = "lenient")]
    tool_use_id: Option<NativeId>,
    command: Option<Box<str>>,
    exit_code: Option<i32>,
    duration_ms: Option<u64>,
    #[serde(borrow)]
    stderr: Option<Cow<'a, str>>,
    /// A `hook_error_during_execution`'s error; another kind's output.
    #[serde(borrow)]
    content: Option<Cow<'a, str>>,
    #[serde(borrow)]
    blocking_error: Option<Block<'a>>,
}

/// A `stop_hook_summary` line, which Claude Code 2.1.312 writes once the turn end's `Stop` hook
/// runs end.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopHookSummary<'a> {
    timestamp: DateTime<Utc>,
    hook_infos: Vec<HookInfo>,
    #[serde(borrow)]
    hook_errors: Vec<Cow<'a, str>>,
}

/// A run a `Stop` hook summary lists.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HookInfo {
    /// The command, or a prompt hook's prompt.
    command: Box<str>,
    /// A prompt hook's prompt; a command hook has none.
    prompt_text: Option<Box<str>>,
    /// The duration of the attachment that records the run, when it names its command.
    duration_ms: Option<u64>,
}

/// What a `hook_blocking_error` says blocked: the `[command]: reason` text and the command.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Block<'a> {
    #[serde(borrow)]
    blocking_error: Cow<'a, str>,
    command: Option<Box<str>>,
}

/// The content blocks this normalizer reads; every other block is `Other`.
#[derive(Clone, Copy)]
enum BlockKind {
    ToolUse,
    ToolResult,
    Other,
}

impl BlockKind {
    /// The kind of block `json`; `None` when its `type` isn't text.
    fn of(json: &str) -> Option<Self> {
        let Kind { kind } = serde_json::from_str::<Kind<'_>>(json).ok()?;
        Some(match &*kind {
            "tool_use" => Self::ToolUse,
            "tool_result" => Self::ToolResult,
            _ => Self::Other,
        })
    }
}

/// The kind of line that titles or names a session.
#[derive(Clone, Copy)]
enum TitleKind {
    Ai,
    Custom,
    AgentName,
}

impl TitleKind {
    /// The line's kind, whose name is its session event's kind.
    const fn read_kind(self) -> ReadKind {
        match self {
            Self::Ai => ReadKind::AiTitle,
            Self::Custom => ReadKind::CustomTitle,
            Self::AgentName => ReadKind::AgentName,
        }
    }
}

/// An assistant line: one API response's content blocks, or some of them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Assistant<'a> {
    timestamp: DateTime<Utc>,
    #[serde(borrow)]
    message: AssistantMessage<'a>,
}

#[derive(Deserialize)]
struct AssistantMessage<'a> {
    #[serde(borrow)]
    content: Vec<&'a RawValue>,
}

/// A `tool_use` content block; its input is kept as written.
#[derive(Deserialize)]
struct ToolUse<'a> {
    id: NativeId,
    name: ToolName,
    #[serde(borrow)]
    input: &'a RawValue,
}

/// The skill a `Skill` call's input activates, from its `skill` key (Claude Code 2.1.312), named as
/// the Skill tool resolves it before it runs the skill, and by its unqualified name when that name
/// alone tells it (`anthropic-skills:pdf` is `pdf`); none when the input names none or resolves to
/// nothing.
fn skill_name(input: &RawValue) -> Option<SkillName> {
    #[derive(Deserialize)]
    struct SkillInput<'a> {
        #[serde(borrow)]
        skill: Cow<'a, str>,
    }
    let SkillInput { skill } = serde_json::from_str(input.get()).ok()?;
    // The Skill tool trims the name and drops one leading `/` before it runs the skill (Claude Code
    // 2.1.312).
    let skill = skill.trim_matches(is_js_white_space);
    let skill = skill.strip_prefix('/').unwrap_or(skill);
    // Claude Code attributes spend under the skill's unqualified name. A synced skill's is its name
    // without the fixed `anthropic-skills:` prefix. A directory-scoped skill's (`dir:name` runs as
    // `name`) stays qualified here: telling one from a plugin's `plugin:skill` takes the installed
    // skills, which no record lists.
    let skill = skill.strip_prefix("anthropic-skills:").unwrap_or(skill);
    skill.parse().ok()
}

/// Whether JavaScript's `String.prototype.trim` strips `c`: Unicode white space except U+0085,
/// plus the byte-order mark.
fn is_js_white_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

/// The agent an `Agent` or `Task` call runs when its input names no type, as Claude Code 2.1.312
/// names it in `x-claude-code-agent-type`.
const DEFAULT_AGENT_TYPE: &str = "general-purpose";

/// The type an `Agent` or `Task` call's input asks for, read from its `subagent_type` key as Claude
/// Code 2.1.312 reads it, or [`DEFAULT_AGENT_TYPE`] when the input leaves the key out.
fn requested_agent_type(input: &RawValue) -> Option<AgentType> {
    #[derive(Deserialize)]
    struct AgentInput<'a> {
        #[serde(borrow)]
        subagent_type: Option<Cow<'a, str>>,
    }
    let AgentInput { subagent_type } = serde_json::from_str(input.get()).ok()?;
    subagent_type
        .as_deref()
        .unwrap_or(DEFAULT_AGENT_TYPE)
        .parse()
        .ok()
}

/// A shell tool's input; only its command line is read.
#[derive(Deserialize)]
struct ShellInput<'a> {
    #[serde(borrow)]
    command: Cow<'a, str>,
}

/// A user line: a prompt, or the results of tool calls.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User<'a> {
    timestamp: DateTime<Utc>,
    #[serde(borrow)]
    message: UserMessage<'a>,
    #[serde(borrow)]
    tool_use_result: Option<&'a RawValue>,
    tool_denial_kind: Option<DenialKind>,
    /// Whether the denial came after the tool had started: a hook's refusal, or Claude Code's own
    /// interruption (2.1.325).
    #[serde(default)]
    tool_denial_after_run: bool,
}

/// Why Claude Code refused or stopped a tool call, from a user line's `toolDenialKind`. 2.1.312
/// sets it on every refused call's result, from a closed list of kinds that 2.1.325 keeps.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum DenialKind {
    /// The person said no at the prompt, or interrupted calls still queued.
    UserRejected,
    /// A deny rule, the permission mode, a hook's `deny` or the isolation latch.
    PermissionRule,
    /// The auto-mode classifier refused the call.
    AutomodeBlocked,
    /// The auto-mode classifier couldn't run, so the call was refused.
    AutomodeUnavailable,
    /// The auto-mode classifier's answer didn't parse, so the call was refused.
    AutomodeParsingError,
    /// The turn was aborted.
    Interrupted,
    /// A background abort, the session's end, or an approval that expired unanswered.
    Cancelled,
    /// A kind this build doesn't write.
    #[serde(other)]
    Other,
}

impl DenialKind {
    /// The status of the call it ended; `None` for a kind that doesn't say.
    const fn status(self) -> Option<StepStatus> {
        match self {
            Self::UserRejected
            | Self::PermissionRule
            | Self::AutomodeBlocked
            | Self::AutomodeUnavailable
            | Self::AutomodeParsingError => Some(StepStatus::Denied),
            Self::Interrupted | Self::Cancelled => Some(StepStatus::Cancelled),
            Self::Other => None,
        }
    }
}

/// Where a line came from, when a forked session copied it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Lineage {
    forked_from: Option<ForkedFrom>,
}

#[derive(Deserialize)]
struct UserMessage<'a> {
    /// A prompt's text, or an array of content blocks.
    #[serde(borrow)]
    content: &'a RawValue,
}

/// A `tool_result` content block.
#[derive(Deserialize)]
struct ToolResultBlock<'a> {
    tool_use_id: NativeId,
    /// The result's text, or an array of text and image blocks.
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    is_error: Option<bool>,
}

/// A `tool_result` block's content as its result row holds it.
enum ResultContent<'a> {
    /// A string's text.
    Text(String),
    /// Other content's JSON.
    Json(&'a str),
}

impl<'a> ResultContent<'a> {
    /// Block content `content`: a JSON string as its text, other content as written.
    fn of(content: &'a RawValue) -> Self {
        serde_json::from_str(content.get()).map_or(Self::Json(content.get()), Self::Text)
    }

    /// What the row's `result` holds.
    fn as_str(&self) -> &str {
        match self {
            Self::Text(text) => text,
            Self::Json(json) => json,
        }
    }

    /// The reference to result row `row`, which holds this content, that a stored block holds in
    /// place of the content.
    fn stored_result(&self, row: EventId) -> StoredResult {
        match self {
            Self::Text(_) => StoredResult::Text(row),
            Self::Json(_) => StoredResult::Json(row),
        }
    }
}

impl From<ResultContent<'_>> for Box<str> {
    fn from(content: ResultContent<'_>) -> Self {
        match content {
            ResultContent::Text(text) => text.into(),
            ResultContent::Json(json) => json.into(),
        }
    }
}

/// What a tool's structured result says the call started: a subagent tool's names the subagent it
/// ran, or the earlier one it continued, and its type, and a Workflow's the run, whose agents are
/// many.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Started {
    agent_id: Option<NativeId>,
    resumed_agent_id: Option<NativeId>,
    agent_type: Option<Box<str>>,
    run_id: Option<NativeId>,
}

/// An `ai-title`, `custom-title` or `agent-name` line. Only `custom-title` carries a time.
#[derive(Deserialize)]
struct Title {
    #[serde(alias = "aiTitle", alias = "customTitle", alias = "agentName")]
    title: Box<str>,
    timestamp: Option<DateTime<Utc>>,
}

/// A `pr-link` line: a pull request the session opened or pushed to.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrLink {
    pr_number: u64,
    pr_repository: Box<str>,
    pr_url: NativeId,
    timestamp: DateTime<Utc>,
}

/// A `frame-link` line: a frame the session published, or only how many artifacts it
/// published.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameLink {
    artifact_count: Option<u64>,
    frame_url: Option<NativeId>,
    title: Option<Box<str>>,
    path: Option<String>,
    timestamp: DateTime<Utc>,
}

/// A `relocated` line: the working folder the session moved to (Claude Code 2.1.312).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Relocated {
    relocated_cwd: NativeId,
}

/// A `worktree-state` line: the worktree the session works in, or none once it left one
/// (Claude Code 2.1.312).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorktreeState {
    // Claude Code always writes the key, `null` once the session left its worktree, so a missing
    // key is malformed, not an exit; `deserialize_with` stops serde reading it as `None`.
    #[serde(deserialize_with = "Option::deserialize")]
    worktree_session: Option<WorktreeSession>,
}

/// The worktree a session entered, as Claude Code saves it to resume the session there.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorktreeSession {
    worktree_path: NativeId,
    worktree_name: Option<String>,
    worktree_branch: Option<String>,
    original_cwd: Option<String>,
    pre_enter_original_cwd: Option<String>,
    original_branch: Option<String>,
    original_head_commit: Option<String>,
    session_id: Option<String>,
    tmux_session_name: Option<String>,
    hook_based: Option<bool>,
    entered_existing: Option<bool>,
    made_elsewhere: Option<bool>,
}

impl WorktreeSession {
    /// Every field but the path, which is the event's title, as the event's attributes.
    fn into_attributes(self) -> BTreeMap<String, String> {
        let flag_text = |flag: Option<bool>| flag.map(|flag| flag.to_string());
        [
            ("claude-code.worktree_name", self.worktree_name),
            ("claude-code.worktree_branch", self.worktree_branch),
            ("claude-code.original_cwd", self.original_cwd),
            (
                "claude-code.pre_enter_original_cwd",
                self.pre_enter_original_cwd,
            ),
            ("claude-code.original_branch", self.original_branch),
            (
                "claude-code.original_head_commit",
                self.original_head_commit,
            ),
            ("claude-code.worktree_session_id", self.session_id),
            ("claude-code.tmux_session_name", self.tmux_session_name),
            ("claude-code.hook_based", flag_text(self.hook_based)),
            (
                "claude-code.entered_existing",
                flag_text(self.entered_existing),
            ),
            ("claude-code.made_elsewhere", flag_text(self.made_elsewhere)),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_owned(), value?)))
        .collect()
    }
}

/// The attribute that holds a frame's file on the host, which no column holds.
const FRAME_PATH: &str = "claude-code.frame_path";

impl Normalizer for TranscriptNormalizer {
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
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let Some(kind) = transcript_kind(record.raw()) else {
            return MapOutcome::Malformed;
        };
        let Some(kind) = ReadKind::parse(kind.as_str()) else {
            return MapOutcome::Unmapped;
        };
        let native = ids(record.raw());
        let place = Place::of(&native);
        let title = |kind| {
            native
                .session
                .as_ref()
                .and_then(|session| title_event(record, session, kind, &log.body, log.timestamp))
        };
        // A folder, worktree or link line writes its rows under the session, or is malformed.
        let session_rows = |rows: &dyn Fn(&NativeId) -> Option<Vec<CoreRow>>| {
            native
                .session
                .as_ref()
                .and_then(rows)
                .and_then(MappedRows::new)
                .map_or(MapOutcome::Malformed, MapOutcome::Mapped)
        };
        let hook = |result| {
            hook_line(
                record.raw(),
                &log.body,
                place,
                native.message.as_ref(),
                |place, uuid| hook_run(record, place, uuid, result, &log.body),
            )
        };
        // Each kind names the rule for a line that writes nothing.
        let (rows, empty) = match kind {
            ReadKind::Assistant => {
                if let Err(outcome) =
                    ensure_original(record.raw(), &log.body, MessageRole::Assistant)
                {
                    return outcome;
                }
                (
                    place.and_then(|place| tool_calls(record, place, &log.body)),
                    NO_TOOL_BLOCK,
                )
            }
            ReadKind::User => {
                if let Err(outcome) = ensure_original(record.raw(), &log.body, MessageRole::User) {
                    return outcome;
                }
                (
                    ResultLine::parse(place, &log.body).map(|line| tool_ends(record, line)),
                    NO_TOOL_BLOCK,
                )
            }
            ReadKind::AiTitle => (title(TitleKind::Ai), EMPTY_TITLE),
            ReadKind::CustomTitle => (title(TitleKind::Custom), EMPTY_TITLE),
            ReadKind::AgentName => (title(TitleKind::AgentName), EMPTY_TITLE),
            // A hook attachment's run is its own, or scry's capture hook's.
            ReadKind::HookSuccess => return hook(HookResult::Success),
            ReadKind::HookNonBlockingError => return hook(HookResult::NonBlockingError),
            ReadKind::HookBlockingError => return hook(HookResult::BlockingError),
            ReadKind::HookErrorDuringExecution => return hook(HookResult::ErrorDuringExecution),
            ReadKind::HookCancelled => return hook(HookResult::Cancelled),
            ReadKind::StopHookSummary => {
                return hook_line(
                    record.raw(),
                    &log.body,
                    place,
                    native.message.as_ref(),
                    |place, uuid| stop_hook_runs(record, place, uuid, &log.body),
                );
            }
            // Every well-formed folder, worktree or link line writes a row.
            ReadKind::Relocated => {
                return session_rows(&|session| {
                    relocated_event(record, session, &log.body, log.timestamp).map(|row| vec![row])
                });
            }
            ReadKind::WorktreeState => {
                return session_rows(&|session| {
                    worktree_event(record, session, &log.body, log.timestamp).map(|row| vec![row])
                });
            }
            ReadKind::PrLink => {
                return session_rows(&|session| {
                    pull_request(record, session, &log.body).map(|row| vec![row])
                });
            }
            ReadKind::FrameLink => {
                return session_rows(&|session| frame(record, session, &log.body));
            }
        };
        match rows {
            Some(rows) => {
                MappedRows::new(rows).map_or(MapOutcome::Skipped(empty), MapOutcome::Mapped)
            }
            None => MapOutcome::Malformed,
        }
    }
}

/// A tool call row and its arguments per `tool_use` block of an assistant line, and the shell
/// stages of a bash command; `None` when the line or a `tool_use` block doesn't parse.
fn tool_calls(record: RowContext<'_>, place: Place, body: &str) -> Option<Vec<CoreRow>> {
    let Assistant { timestamp, message } = serde_json::from_str(body).ok()?;
    let mut rows = Vec::new();
    for block in message.content {
        let kind = BlockKind::of(block.get())?;
        match kind {
            BlockKind::ToolUse => {}
            BlockKind::ToolResult | BlockKind::Other => continue,
        }
        let ToolUse { id, name, input } = serde_json::from_str(block.get()).ok()?;
        let event_id = tool_call_id(&id);
        if runs_bash(&name)
            && let Ok(ShellInput { command }) = serde_json::from_str(input.get())
        {
            rows.push(CoreRow::ToolCallShell(Box::new(shell_row(
                record.header(event_id, timestamp, BTreeMap::new()),
                place.session,
                &command,
            ))));
        }
        let kind = tool_kind(&name);
        // Each tool names only by its own key, so another tool's key never decides a name.
        let (skill_name, requested_agent_type) = match kind {
            ToolKind::Skill => (skill_name(input), None),
            ToolKind::Subagent => (None, requested_agent_type(input)),
            ToolKind::Builtin | ToolKind::Mcp => (None, None),
        };
        rows.push(CoreRow::ToolCall(Box::new(ToolCallRow {
            header: record.header(event_id, timestamp, BTreeMap::new()),
            step: place.step(timestamp),
            native_id: id,
            kind,
            category: category(&name, kind),
            server: mcp_server(&name).map(Box::from),
            codex_namespace: None,
            skill_name,
            requested_agent_type,
            name,
            arguments_size_bytes: Some(input.get().len() as u64),
            arguments_digest: Some(ArgumentsDigest::of(input.get())),
        })));
        rows.push(CoreRow::ContentToolIo(Box::new(ContentToolIoRow {
            header: record.header(event_id, timestamp, BTreeMap::new()),
            session_id: place.session,
            arguments: input.get().into(),
            secrets: Box::default(),
        })));
    }
    Some(rows)
}

/// A tool call end and its result ([`ResultContent`]) per `tool_result` block of user line
/// `line`, under the tool call's `event_id`. The line's `toolUseResult` and `toolDenialKind`
/// describe its result when the line holds one, which is how Claude Code writes them, so only
/// then do they name the subagent, the Workflow run or the denial.
fn tool_ends(record: RowContext<'_>, line: ResultLine<'_>) -> Vec<CoreRow> {
    let ResultLine {
        place,
        timestamp,
        tool_use_result,
        tool_denial_kind,
        results,
    } = line;
    // A continued subagent keeps its session, so its second transcript joins the first.
    let started = match (results.as_slice(), tool_use_result) {
        ([_], Some(structured)) => serde_json::from_str::<Started>(structured.get()).ok(),
        _ => None,
    };
    let attributes =
        workflow_run_attributes(started.as_ref().and_then(|started| started.run_id.as_ref()));
    let (spawned, spawned_agent_type) = started
        .and_then(|started| {
            let agent = started.agent_id.or(started.resumed_agent_id)?;
            Some((
                Some(SessionId::derive(OWNER, &[&agent])),
                started
                    .agent_type
                    .and_then(|agent_type| agent_type.parse().ok()),
            ))
        })
        .unwrap_or_default();
    let denial = match results.as_slice() {
        [_] => tool_denial_kind.and_then(DenialKind::status),
        _ => None,
    };
    let mut rows = Vec::new();
    for block in results {
        let event_id = tool_call_id(&block.tool_use_id);
        let result = block.content.map(ResultContent::of);
        let text = result.as_ref().map(ResultContent::as_str);
        let is_error = block.is_error == Some(true);
        let status = denial.unwrap_or(if is_error {
            StepStatus::Error
        } else {
            StepStatus::Ok
        });
        let exit_code = text.filter(|_| is_error).and_then(exit_code);
        let end = ToolCallEndRow {
            // Only a line's one result names a run or a subagent, so these clone at most once.
            header: record.header(event_id, timestamp, attributes.clone()),
            session_id: place.session,
            turn_id: place.turn,
            end_time: timestamp,
            status,
            result_size_bytes: text.and_then(|text| u64::try_from(text.len()).ok()),
            spawned_session_id: spawned,
            spawned_agent_type: spawned_agent_type.clone(),
            exit_code,
            error_fingerprint: None,
        };
        rows.extend(
            FallibleRow::ToolCallEnd(end).rows(&HarnessKind::ClaudeCode, || {
                message_template(failure_message(&failure_text(block.content?)))
            }),
        );
        rows.extend(result.map(|result| {
            CoreRow::ContentToolResults(Box::new(ContentToolResultRow {
                header: record.header(event_id, timestamp, BTreeMap::new()),
                session_id: place.session,
                result: result.into(),
                secrets: Box::default(),
            }))
        }));
    }
    rows
}

/// Checks that conversation line `body` of `raw` is an original, as the conversation module reads
/// it, since only an original writes rows here: `Err` with the outcome of one that breaks the
/// schema, or of a re-appended copy, which repeats tool calls its original writes.
fn ensure_original(raw: &RawRecord, body: &str, role: MessageRole) -> Result<(), MapOutcome> {
    match EntryShape::of(raw, body, role) {
        EntryShape::Malformed => Err(MapOutcome::Malformed),
        EntryShape::ZeroUsageCopy => Err(MapOutcome::Skipped(ZERO_USAGE_COPY)),
        EntryShape::ForkLaunch => Err(MapOutcome::Skipped(FORK_LAUNCH)),
        EntryShape::ForkCopy => Err(MapOutcome::Skipped(FORK_COPY)),
        EntryShape::Original => Ok(()),
    }
}

/// A user line's `tool_result` blocks, with the fields that describe them.
struct ResultLine<'a> {
    /// Where this reader writes the line's results: the place its record names.
    place: Place,
    timestamp: DateTime<Utc>,
    tool_use_result: Option<&'a RawValue>,
    /// The denial that ended the call; `None` for a refusal that came after the call ran, whose
    /// run's result gives the status.
    tool_denial_kind: Option<DenialKind>,
    /// Its `tool_result` blocks: none for a prompt.
    results: Vec<ToolResultBlock<'a>>,
}

impl<'a> ResultLine<'a> {
    /// Original user line `body` ([`ensure_original`]) at `place`, the place its record names;
    /// `None`, a malformed line here, without a place or when the line or a `tool_result` block
    /// doesn't parse.
    fn parse(place: Option<Place>, body: &'a str) -> Option<Self> {
        let place = place?;
        let User {
            timestamp,
            message,
            tool_use_result,
            tool_denial_kind,
            tool_denial_after_run,
        } = serde_json::from_str(body).ok()?;
        // A call refused after it ran ended as its run did, so its `is_error` gives the status; one
        // interrupted after it started was still cancelled.
        let tool_denial_kind = tool_denial_kind.filter(|kind| {
            !(tool_denial_after_run && matches!(kind.status(), Some(StepStatus::Denied)))
        });
        // A prompt's content is its text, which holds no blocks.
        let blocks =
            serde_json::from_str::<Vec<&RawValue>>(message.content.get()).unwrap_or_default();
        let mut results = Vec::new();
        for block in blocks {
            match BlockKind::of(block.get())? {
                BlockKind::ToolResult => results.push(serde_json::from_str(block.get()).ok()?),
                BlockKind::ToolUse | BlockKind::Other => {}
            }
        }
        Some(Self {
            place,
            timestamp,
            tool_use_result,
            tool_denial_kind,
            results,
        })
    }
}

/// Per `tool_use` id, the [`StoredResult`] naming the result row this reader writes from
/// original user line `raw` ([`ensure_original`], which the caller has checked), which the
/// line's stored block holds in place of the result. A block without content writes no row, and
/// a call whose id two of the line's blocks share is left out, since its one row can't hold both
/// results.
pub(crate) fn stored_results(raw: &RawRecord) -> BTreeMap<NativeId, StoredResult> {
    let RawSignal::Log(log) = &raw.signal else {
        return BTreeMap::new();
    };
    let Some(ResultLine { results, .. }) = ResultLine::parse(Place::of(&ids(raw)), &log.body)
    else {
        return BTreeMap::new();
    };
    let mut blocks_per_call = BTreeMap::<&NativeId, usize>::new();
    for block in &results {
        *blocks_per_call.entry(&block.tool_use_id).or_default() += 1;
    }
    results
        .iter()
        .filter(|block| blocks_per_call[&block.tool_use_id] == 1)
        .filter_map(|block| {
            let row = tool_call_id(&block.tool_use_id);
            let stored_result = ResultContent::of(block.content?).stored_result(row);
            Some((block.tool_use_id.clone(), stored_result))
        })
        .collect()
}

/// The exit code a failed result opens with. Claude Code 2.1.312 records a shell's in no structured
/// field: a `ShellError`'s result opens with `Exit code N`, while a success, or a non-zero exit it
/// reads as success (`grep` finding nothing), gets no code. A result line doesn't name its tool, so
/// another tool's failure that opens that way gives its code too; a result that doesn't has none.
fn exit_code(result: &str) -> Option<i32> {
    result
        .strip_prefix("Exit code ")?
        .lines()
        .next()?
        .parse()
        .ok()
}

/// What hook line `body` of `raw` maps to: a fork's copy is skipped, a line without its place or
/// `uuid` is malformed, and any other is what `map` makes of it there.
fn hook_line(
    raw: &RawRecord,
    body: &str,
    place: Option<Place>,
    uuid: Option<&NativeId>,
    map: impl FnOnce(Place, &NativeId) -> MapOutcome,
) -> MapOutcome {
    let lineage = serde_json::from_str::<Lineage>(body).ok();
    if is_fork_copy(raw, lineage.and_then(|line| line.forked_from).as_ref()) {
        return MapOutcome::Skipped(FORK_COPY);
    }
    let (Some(place), Some(uuid)) = (place, uuid) else {
        return MapOutcome::Malformed;
    };
    map(place, uuid)
}

/// A hook attachment's `core_hook_run` row in `place`, which ended as `result` says, keyed on its
/// line's `uuid`; a failure also gets a fingerprint and the template of its error text's first
/// line. A successful run of scry's capture hook is skipped; a line without its fields is
/// malformed.
fn hook_run(
    record: RowContext<'_>,
    place: Place,
    uuid: &NativeId,
    result: HookResult,
    body: &str,
) -> MapOutcome {
    let Ok(HookLine {
        timestamp,
        attachment,
    }) = serde_json::from_str::<HookLine<'_>>(body)
    else {
        return MapOutcome::Malformed;
    };
    let HookAttachment {
        hook_event,
        tool_use_id,
        command,
        exit_code,
        duration_ms,
        stderr,
        content,
        blocking_error,
    } = attachment;
    // Each failure keeps its text in its own field; a block names its command beside its text.
    let (command, error) = match result {
        HookResult::Success | HookResult::Cancelled => (command, None),
        HookResult::NonBlockingError => (command, stderr),
        HookResult::ErrorDuringExecution => (command, content),
        HookResult::BlockingError => blocking_error.map_or((command, None), |block| {
            (block.command, Some(block.blocking_error))
        }),
    };
    let status = result.status();
    // scry's capture hook that failed or was stopped forwarded nothing, so its run is this one.
    if matches!(status, StepStatus::Ok) && command.as_deref().is_some_and(is_scry_hook) {
        return MapOutcome::Skipped(CAPTURE_HOOK_ATTACHMENT);
    }
    let event_id = EventId::derive_in(CoreTable::HookRun, OWNER, &[uuid]);
    let is_tool_event = !matches!(ToolHook::from(&hook_event), ToolHook::Other);
    let run = HookRunRow {
        header: record.header(event_id, timestamp, BTreeMap::new()),
        step: StepHeader {
            root_session_id: place.root_session,
            parent_event_id: tool_use_id
                .as_ref()
                .filter(|_| is_tool_event)
                .map(tool_call_id),
            status,
            ..ended_step(place.session, place.turn, timestamp, duration_ms)
        },
        event: hook_event,
        command,
        exit_code,
        duration_ms,
        error_fingerprint: None,
    };
    MapOutcome::Mapped(
        MappedRows::new(
            FallibleRow::HookRun(run).rows(&HarnessKind::ClaudeCode, || {
                error.as_deref().and_then(message_template)
            }),
        )
        .expect("the hook run row is always there"),
    )
}

/// The rows of the `Stop` runs only summary line `body` records, in `place`, each keyed on the
/// line's `uuid` and its index in `hookInfos`: a run with no attachment duration that blocked
/// with `[<command>]: ` text, which ended in error by exiting 2, or with no exit code as a prompt
/// hook. A summary with no such run is skipped; a line without its fields is malformed.
fn stop_hook_runs(record: RowContext<'_>, place: Place, uuid: &NativeId, body: &str) -> MapOutcome {
    let Ok(summary) = serde_json::from_str::<StopHookSummary<'_>>(body) else {
        return MapOutcome::Malformed;
    };
    // Claude Code names a subagent's turn end `SubagentStop`.
    let event: HookEvent = if place.root_session.is_some() {
        "SubagentStop"
    } else {
        "Stop"
    }
    .parse()
    .expect("a valid hook event");
    let mut rows = Vec::new();
    for (index, info) in summary.hook_infos.into_iter().enumerate() {
        // shortcut: a hook with a `statusMessage`, or a plugin's with `${CLAUDE_PLUGIN_ROOT}`, is
        // listed under a name its block text doesn't open with, so its block writes no run; match
        // those once the summary names each run's outcome.
        let prefix = format!("[{}]: ", info.command);
        let blocked = summary
            .hook_errors
            .iter()
            .find(|error| error.starts_with(&prefix));
        let (None, Some(error)) = (info.duration_ms, blocked) else {
            continue;
        };
        let index: NativeId = index.to_string().parse().expect("a number is a native id");
        let event_id = EventId::derive_in(CoreTable::HookRun, OWNER, &[uuid, &index]);
        let run = HookRunRow {
            header: record.header(event_id, summary.timestamp, BTreeMap::new()),
            step: StepHeader {
                root_session_id: place.root_session,
                status: StepStatus::Error,
                ..ended_step(place.session, place.turn, summary.timestamp, None)
            },
            event: event.clone(),
            exit_code: info.prompt_text.is_none().then_some(2),
            command: Some(info.command),
            duration_ms: None,
            error_fingerprint: None,
        };
        rows.extend(
            FallibleRow::HookRun(run).rows(&HarnessKind::ClaudeCode, || message_template(error)),
        );
    }
    MappedRows::new(rows).map_or(MapOutcome::Skipped(HOOK_SUMMARY), MapOutcome::Mapped)
}

/// What a failed result's `content` says: its text, or the text of its first text block, which is
/// how Claude Code 2.1.312 writes a result a plugin withheld; else its blocks as written.
fn failure_text(content: &RawValue) -> Cow<'_, str> {
    if let Ok(text) = serde_json::from_str::<Cow<'_, str>>(content.get()) {
        return text;
    }
    serde_json::from_str::<Vec<ResultBlock<'_>>>(content.get())
        .ok()
        .and_then(|blocks| blocks.into_iter().find_map(|block| block.text))
        .unwrap_or(Cow::Borrowed(content.get()))
}

/// A block of a result's content; only a text block has `text`.
#[derive(Deserialize)]
struct ResultBlock<'a> {
    #[serde(borrow)]
    text: Option<Cow<'a, str>>,
}

/// A failed result's message: its text inside the `<tool_use_error>` tags Claude Code 2.1.312 wraps
/// a tool's own error in, else the whole result.
fn failure_message(result: &str) -> &str {
    let Some(message) = result.strip_prefix("<tool_use_error>") else {
        return result;
    };
    message
        .split_once("</tool_use_error>")
        .map_or(message, |(message, _)| message)
}

/// What a tool runs, from its name.
fn tool_kind(name: &ToolName) -> ToolKind {
    match name.as_str() {
        tool if is_subagent_tool(tool) => ToolKind::Subagent,
        "Skill" => ToolKind::Skill,
        _ if mcp_server(name).is_some() => ToolKind::Mcp,
        _ => ToolKind::Builtin,
    }
}

/// The MCP server of a tool named `mcp__<server>__<tool>`.
fn mcp_server(name: &ToolName) -> Option<&str> {
    let (server, _tool) = name.as_str().strip_prefix("mcp__")?.split_once("__")?;
    (!server.is_empty()).then_some(server)
}

/// The session event of a title or name line in `session`; empty when the title is empty,
/// `None` when the line doesn't parse or its title can't key a row. A line without its own time
/// takes the time the agent read it.
fn title_event(
    record: RowContext<'_>,
    session: &NativeId,
    kind: TitleKind,
    body: &str,
    read_at: DateTime<Utc>,
) -> Option<Vec<CoreRow>> {
    let Title { title, timestamp } = serde_json::from_str(body).ok()?;
    if title.is_empty() {
        return Some(Vec::new());
    }
    let event = session_event(
        record,
        session,
        kind.read_kind(),
        Some(title.parse().ok()?),
        BTreeMap::new(),
        timestamp.unwrap_or(read_at),
    );
    Some(vec![event])
}

/// The session event of a `relocated` line in `session`, titled with the folder it moved to;
/// `None` when the line doesn't parse. The line has no time of its own, so the event takes the
/// time the agent read it.
fn relocated_event(
    record: RowContext<'_>,
    session: &NativeId,
    body: &str,
    read_at: DateTime<Utc>,
) -> Option<CoreRow> {
    let Relocated { relocated_cwd } = serde_json::from_str(body).ok()?;
    Some(session_event(
        record,
        session,
        ReadKind::Relocated,
        Some(relocated_cwd),
        BTreeMap::new(),
        read_at,
    ))
}

/// The session event of a `worktree-state` line in `session`: the worktree it entered, titled
/// with its path, or its leaving one, untitled; `None` when the line doesn't parse. The line has
/// no time of its own, so the event takes the time the agent read it.
fn worktree_event(
    record: RowContext<'_>,
    session: &NativeId,
    body: &str,
    read_at: DateTime<Utc>,
) -> Option<CoreRow> {
    let WorktreeState { worktree_session } = serde_json::from_str(body).ok()?;
    let (path, attributes) = match worktree_session {
        Some(worktree) => (
            Some(worktree.worktree_path.clone()),
            worktree.into_attributes(),
        ),
        None => (None, BTreeMap::new()),
    };
    Some(session_event(
        record,
        session,
        ReadKind::WorktreeState,
        path,
        attributes,
        read_at,
    ))
}

/// The `core_session_event` row of a title, name, folder or worktree line of `kind` in
/// `session`, at `ts`.
///
/// These lines have no id of their own, and Claude Code re-appends some at each metadata
/// rewrite, so the event is keyed on its session, kind and title, whatever its time: a repeated
/// line collapses onto its first event. A line that returns to an earlier title, folder or
/// worktree, or leaves a worktree again, collapses onto that first event too, so the latest
/// event of a kind need not name the session's current state.
fn session_event(
    record: RowContext<'_>,
    session: &NativeId,
    kind: ReadKind,
    title: Option<NativeId>,
    attributes: BTreeMap<String, String>,
    ts: DateTime<Utc>,
) -> CoreRow {
    let kind_id: NativeId = kind
        .as_str()
        .parse()
        .expect("a line type is a valid native id");
    let key: &[&NativeId] = match &title {
        Some(title) => &[session, &kind_id, title],
        None => &[session, &kind_id],
    };
    let event_id = EventId::derive_in(CoreTable::SessionEvent, OWNER, key);
    CoreRow::SessionEvent(Box::new(SessionEventRow {
        header: record.header(event_id, ts, attributes),
        session_id: SessionId::derive(OWNER, &[session]),
        turn_id: None,
        kind: kind
            .as_str()
            .parse()
            .expect("a line type is a valid session event kind"),
        title: title.map(|title| title.as_str().into()),
    }))
}

/// The `core_artifact` row of a `pr-link` line in `session`; `None` when the line doesn't parse.
fn pull_request(record: RowContext<'_>, session: &NativeId, body: &str) -> Option<CoreRow> {
    let PrLink {
        pr_number,
        pr_repository,
        pr_url,
        timestamp,
    } = serde_json::from_str(body).ok()?;
    Some(CoreRow::Artifact(Box::new(ArtifactRow {
        header: record.header(
            artifact_id(session, &pr_url, timestamp),
            timestamp,
            BTreeMap::new(),
        ),
        session_id: SessionId::derive(OWNER, &[session]),
        artifact: Artifact::PullRequest {
            repository: pr_repository,
            number: pr_number,
        },
        url: pr_url.as_str().into(),
        title: None,
    })))
}

/// The rows of a `frame-link` line in `session`: the `core_artifact` row of the frame it names,
/// and the `artifacts_published` event of the session's count of published artifacts, which no
/// artifact row holds; `None` when the line doesn't parse or names neither.
fn frame(record: RowContext<'_>, session: &NativeId, body: &str) -> Option<Vec<CoreRow>> {
    let FrameLink {
        artifact_count,
        frame_url,
        title,
        path,
        timestamp,
    } = serde_json::from_str(body).ok()?;
    let session_id = SessionId::derive(OWNER, &[session]);
    let artifact = frame_url.map(|url| {
        let attributes = path
            .map(|path| (FRAME_PATH.to_owned(), path))
            .into_iter()
            .collect();
        CoreRow::Artifact(Box::new(ArtifactRow {
            header: record.header(artifact_id(session, &url, timestamp), timestamp, attributes),
            session_id,
            artifact: Artifact::Frame,
            url: url.as_str().into(),
            title,
        }))
    });
    let count = artifact_count.map(|count| {
        let event_id = EventId::derive_in(
            CoreTable::SessionEvent,
            OWNER,
            &[
                session,
                &ARTIFACTS_PUBLISHED.parse().expect("a valid native id"),
                &key_time(timestamp),
            ],
        );
        CoreRow::SessionEvent(Box::new(SessionEventRow {
            header: record.header(event_id, timestamp, BTreeMap::new()),
            session_id,
            turn_id: None,
            kind: ARTIFACTS_PUBLISHED
                .parse()
                .expect("a valid session event kind"),
            title: Some(count.to_string().into()),
        }))
    });
    let rows: Vec<CoreRow> = artifact.into_iter().chain(count).collect();
    (!rows.is_empty()).then_some(rows)
}

/// The kind of the session event that records a frame link's count.
const ARTIFACTS_PUBLISHED: &str = "artifacts_published";

/// The `event_id` of an artifact at `url` that `session` published at `timestamp`: a repeated
/// line collapses onto its row, and a later line of the same artifact is a row of its own.
fn artifact_id(session: &NativeId, url: &NativeId, timestamp: DateTime<Utc>) -> EventId {
    EventId::derive_in(
        CoreTable::Artifact,
        OWNER,
        &[session, url, &key_time(timestamp)],
    )
}

/// `timestamp` as an `event_id` key part, to the nanosecond.
fn key_time(timestamp: DateTime<Utc>) -> NativeId {
    timestamp
        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
        .parse()
        .expect("a formatted time is a valid native id")
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use proptest::prelude::*;
    use scry_schema::{
        CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE, SessionId, ShellParseStatus, StepStatus,
        ToolCategory, TurnId,
    };

    use super::*;
    use scry_pipeline::RawRecord;

    use crate::TRANSCRIPT;
    use crate::capture::{HEADLESS_FORK_COPY, fixture};
    use crate::normalize::conversation::records::transcript;
    use crate::normalize::tools::test_support::{map_outcome, native, record, rows};

    const MAIN: &str = include_str!(
        "../../../tests/fixtures/config/projects/-work-demo/5e55a0e1-0000-4000-8000-000000000001.jsonl"
    );

    /// The fixture's main-transcript line of `kind` whose text contains `marker`.
    fn line(kind: &str, marker: &str) -> &'static str {
        MAIN.lines()
            .find(|line| line.contains(&format!(r#""type":"{kind}""#)) && line.contains(marker))
            .expect("the fixture has the line")
    }

    fn at(second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 2, 17, 0, second)
            .single()
            .expect("a valid time")
    }

    fn raw_line(body: &str) -> RawRecord {
        record(TRANSCRIPT, body, at(59), &[])
    }

    fn map(body: &str) -> Option<Vec<CoreRow>> {
        rows(&TranscriptNormalizer::new(), &raw_line(body))
    }

    fn session() -> SessionId {
        SessionId::derive(OWNER, &[&native("5e55a0e1-0000-4000-8000-000000000001")])
    }

    #[test]
    fn a_tool_use_block_writes_its_call_and_its_arguments_as_written() {
        // The assistant line names no prompt: its turn is the one the agent stamped on it.
        let lines: Vec<String> = MAIN.lines().map(str::to_owned).collect();
        let body = line("assistant", "toolu_fixture0001");
        let raw = transcript(&lines)
            .into_iter()
            .find(|raw| matches!(&raw.signal, RawSignal::Log(log) if log.body == body))
            .expect("the fixture has the line");
        let mapped = rows(&TranscriptNormalizer::new(), &raw).expect("mapped");
        let [CoreRow::ToolCall(call), CoreRow::ContentToolIo(content)] = mapped.as_slice() else {
            panic!("a tool call and its content, got {mapped:?}");
        };
        let event_id = tool_call_id(&native("toolu_fixture0001"));
        assert_eq!(
            (call.header.event_id, content.header.event_id),
            (event_id, event_id)
        );
        assert_eq!(
            (call.name.as_str(), call.kind, call.server.as_deref()),
            ("Task", ToolKind::Subagent, None)
        );
        assert_eq!(
            (
                call.requested_agent_type.as_ref().map(AgentType::as_str),
                call.skill_name.as_ref().map(SkillName::as_str)
            ),
            (Some("Explore"), None)
        );
        assert_eq!(call.step.session_id, session());
        assert_eq!(
            call.step.turn_id,
            Some(TurnId::derive(
                OWNER,
                &[&native("f1a7c000-0000-4000-8000-000000000001")]
            ))
        );
        assert_eq!(
            (call.step.start_time, call.step.end_time, call.step.status),
            (at(5), None, StepStatus::Unknown)
        );
        assert_eq!(
            &*content.arguments,
            r#"{"description":"Find the helper","prompt":"Find the helper.","subagent_type":"Explore"}"#
        );
        assert_eq!(
            call.arguments_size_bytes,
            Some(content.arguments.len() as u64)
        );
        assert_eq!(content.session_id, session());
    }

    #[test]
    fn each_tool_use_block_of_a_line_is_a_call_and_other_blocks_write_nothing() {
        let body = r#"{"type":"assistant","uuid":"u-1","sessionId":"s-1","promptId":"p-1","timestamp":"2026-11-02T17:00:05Z","message":{"content":[{"type":"text","text":"Two reads."},{"type":"tool_use","id":"toolu_a","name":"Read","input":{"file_path":"a"}},{"type":"tool_use","id":"toolu_b","name":"mcp__linear__get_issue","input":{ "id" : 7 }}]}}"#;
        let mapped = map(body).expect("mapped");
        let calls: Vec<_> = mapped
            .iter()
            .filter_map(|row| match row {
                CoreRow::ToolCall(call) => {
                    Some((call.native_id.as_str(), call.kind, call.server.as_deref()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            calls,
            [
                ("toolu_a", ToolKind::Builtin, None),
                ("toolu_b", ToolKind::Mcp, Some("linear"))
            ]
        );
        let arguments: Vec<_> = mapped
            .iter()
            .filter_map(|row| match row {
                CoreRow::ContentToolIo(content) => Some(&*content.arguments),
                _ => None,
            })
            .collect();
        assert_eq!(arguments, [r#"{"file_path":"a"}"#, r#"{ "id" : 7 }"#]);

        let thinking = line("assistant", "Plan the edit.");
        assert_eq!(
            map_outcome(&TranscriptNormalizer::new(), &raw_line(thinking)),
            MapOutcome::Skipped(NO_TOOL_BLOCK)
        );
    }

    // Spaces, an escape and unsorted keys, which serializing the input again would change.
    #[test]
    fn a_calls_arguments_size_is_its_input_as_the_line_writes_it() {
        let body = r#"{"type":"assistant","uuid":"u-1","sessionId":"s-1","promptId":"p-1","timestamp":"2026-11-02T17:00:05Z","message":{"content":[{"type":"tool_use","id":"toolu_a","name":"Read","input":{"z": 1, "path": "\u00e9t\u00e9.rs"}}]}}"#;
        let mapped = map(body).expect("mapped");
        let [CoreRow::ToolCall(call), CoreRow::ContentToolIo(content)] = mapped.as_slice() else {
            panic!("a tool call and its arguments, got {mapped:?}");
        };
        assert_eq!(
            &*content.arguments,
            r#"{"z": 1, "path": "\u00e9t\u00e9.rs"}"#
        );
        assert_eq!(call.arguments_size_bytes, Some(36));
        assert_eq!(
            call.arguments_digest,
            Some(ArgumentsDigest::of(&content.arguments))
        );
    }

    #[test]
    fn a_call_names_its_skill_or_subagent_type_only_by_its_own_tools_key() {
        let body = r#"{"type":"assistant","uuid":"u-1","sessionId":"s-1","promptId":"p-1","timestamp":"2026-11-02T17:00:05Z","message":{"content":[{"type":"tool_use","id":"toolu_a","name":"Skill","input":{"skill":"pdf","args":"report.pdf"}},{"type":"tool_use","id":"toolu_b","name":"Skill","input":{"skill":""}},{"type":"tool_use","id":"toolu_c","name":"Agent","input":{"prompt":"Look.","subagent_type":"Plan","skill":"pdf"}},{"type":"tool_use","id":"toolu_d","name":"Agent","input":{"prompt":"Look."}},{"type":"tool_use","id":"toolu_e","name":"Read","input":{"skill":"pdf","subagent_type":"Plan"}},{"type":"tool_use","id":"toolu_f","name":"Agent","input":{"subagent_type":"Plan","skill":{}}},{"type":"tool_use","id":"toolu_g","name":"Skill","input":{"skill":"pdf","subagent_type":42}}]}}"#;
        let mapped = map(body).expect("mapped");
        let names: Vec<_> = mapped
            .iter()
            .filter_map(|row| match row {
                CoreRow::ToolCall(call) => Some((
                    call.native_id.as_str(),
                    call.skill_name.as_ref().map(SkillName::as_str),
                    call.requested_agent_type.as_ref().map(AgentType::as_str),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            names,
            [
                ("toolu_a", Some("pdf"), None),
                ("toolu_b", None, None),
                ("toolu_c", None, Some("Plan")),
                // A call that names no type runs the general-purpose agent.
                ("toolu_d", None, Some("general-purpose")),
                ("toolu_e", None, None),
                // Another tool's key of another type leaves the name.
                ("toolu_f", None, Some("Plan")),
                ("toolu_g", Some("pdf"), None),
            ]
        );
    }

    #[test]
    fn a_skill_is_named_as_the_skill_tool_resolves_it() {
        // Each expected name is the one Claude Code reports the skill's spend under.
        let cases = [
            ("pdf", Some("pdf")),
            ("plugin:skill", Some("plugin:skill")),
            ("impeccable:impeccable", Some("impeccable:impeccable")),
            ("anthropic-skills:pdf", Some("pdf")),
            (" /anthropic-skills:pdf", Some("pdf")),
            (
                "anthropic-skills:anthropic-skills:pdf",
                Some("anthropic-skills:pdf"),
            ),
            ("anthropic-skills:", None),
            ("anthropic-skills:plugin:skill", Some("plugin:skill")),
            ("Anthropic-Skills:pdf", Some("Anthropic-Skills:pdf")),
            ("anthropic-skills: pdf", Some(" pdf")),
            (" /pdf", Some("pdf")),
            ("\t pdf \n", Some("pdf")),
            ("\u{a0}pdf\u{3000}", Some("pdf")),
            ("\u{feff}pdf", Some("pdf")),
            ("\u{85}pdf", Some("\u{85}pdf")),
            ("//pdf", Some("/pdf")),
            ("/ pdf", Some(" pdf")),
            ("/", None),
            ("  ", None),
            ("", None),
        ];
        for (skill, expected) in cases {
            let input = serde_json::value::to_raw_value(&serde_json::json!({ "skill": skill }))
                .expect("a JSON object");
            assert_eq!(
                skill_name(&input).as_ref().map(SkillName::as_str),
                expected,
                "{skill:?}"
            );
        }
    }

    #[test]
    fn a_subagent_line_places_its_call_in_the_subagent_under_its_parent() {
        let body = r#"{"type":"assistant","uuid":"u-2","sessionId":"s-1","agentId":"a-1","isSidechain":true,"timestamp":"2026-11-02T17:00:05Z","message":{"content":[{"type":"tool_use","id":"toolu_a","name":"Grep","input":{}}]}}"#;
        let mapped = map(body).expect("mapped");
        let Some(CoreRow::ToolCall(call)) = mapped.first() else {
            panic!("a tool call, got {mapped:?}");
        };
        assert_eq!(
            (call.step.session_id, call.step.root_session_id),
            (
                SessionId::derive(OWNER, &[&native("a-1")]),
                Some(SessionId::derive(OWNER, &[&native("s-1")]))
            )
        );
    }

    // Claude Code's assistant lines name no prompt.
    #[test]
    fn a_line_without_its_prompt_takes_the_one_the_agent_stamped() {
        let turn = |prompt_id: &str, stamped: Option<&str>| {
            let body = format!(
                r#"{{"type":"assistant","uuid":"u-8","sessionId":"s-1",{prompt_id}"timestamp":"2026-11-02T17:00:05Z","message":{{"content":[{{"type":"tool_use","id":"toolu_a","name":"Grep","input":{{}}}}]}}}}"#
            );
            let mut raw = record(TRANSCRIPT, &body, at(59), &[]);
            raw.resource
                .extend(stamped.map(|id| (crate::capture::PROMPT_ID.to_string(), id.to_owned())));
            match rows(&TranscriptNormalizer::new(), &raw).as_deref() {
                Some([CoreRow::ToolCall(call), CoreRow::ContentToolIo(_)]) => call.step.turn_id,
                other => panic!("a tool call and its content, got {other:?}"),
            }
        };
        let prompt = |id: &str| Some(TurnId::derive(OWNER, &[&native(id)]));
        assert_eq!(turn("", Some("p-2")), prompt("p-2"));
        assert_eq!(turn(r#""promptId":"p-1","#, Some("p-2")), prompt("p-1"));
        assert_eq!(turn(r#""promptId":"p-1","#, None), prompt("p-1"));
        assert_eq!(turn("", None), None);
    }

    /// What one tool call end of a user line says.
    #[derive(Debug, PartialEq)]
    struct End {
        call: EventId,
        status: StepStatus,
        result_size_bytes: Option<u64>,
        spawned: Option<SessionId>,
        result: Option<String>,
    }

    fn ends(body: &str) -> Option<Vec<End>> {
        let mut ends: Vec<End> = Vec::new();
        for row in map(body)? {
            match row {
                CoreRow::ToolCallEnd(end) => {
                    assert_eq!(end.end_time, end.header.ts);
                    ends.push(End {
                        call: end.header.event_id,
                        status: end.status,
                        result_size_bytes: end.result_size_bytes,
                        spawned: end.spawned_session_id,
                        result: None,
                    });
                }
                CoreRow::ContentToolResults(content) => {
                    let last = ends.last_mut().expect("the result follows its end");
                    assert_eq!(content.header.event_id, last.call);
                    last.result = Some(content.result.into());
                }
                // A failure's template, checked on its own below.
                CoreRow::ContentErrors(_) => {}
                other => panic!("a tool call end, result or template, got {other:?}"),
            }
        }
        Some(ends)
    }

    fn end(
        tool_use_id: &str,
        status: StepStatus,
        result: Option<&str>,
        spawned: Option<&str>,
    ) -> End {
        End {
            call: tool_call_id(&native(tool_use_id)),
            status,
            result_size_bytes: result.map(|r| r.len() as u64),
            spawned: spawned.map(|agent| SessionId::derive(OWNER, &[&native(agent)])),
            result: result.map(str::to_owned),
        }
    }

    #[test]
    fn a_subagents_result_ends_its_call_and_names_the_subagent() {
        let body = line("user", "toolUseResult");
        assert_eq!(
            ends(body),
            Some(vec![end(
                "toolu_fixture0001",
                StepStatus::Ok,
                Some("It is in lib.rs."),
                Some("a5ub0000000000001")
            )])
        );
        let Some(CoreRow::ToolCallEnd(row)) = map(body).expect("mapped").first().cloned() else {
            panic!("a tool call end");
        };
        assert_eq!(
            (
                row.session_id,
                row.turn_id,
                row.end_time,
                row.spawned_agent_type
                    .as_ref()
                    .map(scry_schema::AgentType::as_str)
            ),
            (
                session(),
                Some(TurnId::derive(
                    OWNER,
                    &[&native("f1a7c000-0000-4000-8000-000000000001")]
                )),
                at(10),
                Some("Explore")
            )
        );
    }

    #[test]
    fn a_subagents_result_with_an_empty_type_names_the_subagent_and_no_type() {
        let body = r#"{"type":"user","uuid":"u-3","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"Found it."}]},"toolUseResult":{"agentId":"a-1","agentType":""}}"#;
        let Some(CoreRow::ToolCallEnd(row)) = map(body).expect("mapped").first().cloned() else {
            panic!("a tool call end");
        };
        assert_eq!(
            (row.spawned_session_id, row.spawned_agent_type),
            (Some(SessionId::derive(OWNER, &[&native("a-1")])), None)
        );
    }

    // Claude Code 2.1.346: a Workflow call returns once its run starts, naming the run and none of
    // the agents it runs.
    #[test]
    fn a_workflows_result_names_its_run_and_no_subagent() {
        let body = r#"{"type":"user","uuid":"u-3","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"Started."}]},"toolUseResult":{"status":"async_launched","taskType":"local_workflow","workflowName":"review","runId":"wf_1"}}"#;
        let Some(CoreRow::ToolCallEnd(row)) = map(body).expect("mapped").first().cloned() else {
            panic!("a tool call end");
        };
        assert_eq!(
            (row.header.attributes, row.spawned_session_id),
            (
                BTreeMap::from([(
                    CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE.to_owned(),
                    "wf_1".to_owned()
                )]),
                None
            )
        );
    }

    // AgentsView #1991: the call that continues a subagent names it as `resumedAgentId`, and the
    // subagent's lines keep its `agentId`, whether in its first transcript or a second one.
    #[test]
    fn a_continued_subagent_joins_both_its_calls_and_both_its_transcripts() {
        let first = r#"{"type":"user","uuid":"u-3","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"Found it."}]},"toolUseResult":{"agentId":"a-1","status":"completed"}}"#;
        let second = r#"{"type":"user","uuid":"u-4","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_2","content":"Done."}]},"toolUseResult":{"resumedAgentId":"a-1","status":"completed"}}"#;
        assert_eq!(
            ends(first),
            Some(vec![end(
                "toolu_1",
                StepStatus::Ok,
                Some("Found it."),
                Some("a-1")
            )])
        );
        assert_eq!(
            ends(second),
            Some(vec![end(
                "toolu_2",
                StepStatus::Ok,
                Some("Done."),
                Some("a-1")
            )])
        );
        // Each transcript's lines place their calls in the subagent's one session.
        for transcript_line in [
            r#"{"type":"assistant","uuid":"u-5","sessionId":"s-1","agentId":"a-1","isSidechain":true,"timestamp":"2026-11-02T17:00:06Z","message":{"content":[{"type":"tool_use","id":"toolu_a","name":"Grep","input":{}}]}}"#,
            r#"{"type":"assistant","uuid":"u-6","sessionId":"s-1","agentId":"a-1","isSidechain":true,"timestamp":"2026-11-02T17:00:09Z","message":{"content":[{"type":"tool_use","id":"toolu_b","name":"Edit","input":{}}]}}"#,
        ] {
            let Some(CoreRow::ToolCall(call)) =
                map(transcript_line).expect("mapped").first().cloned()
            else {
                panic!("a tool call");
            };
            assert_eq!(
                (call.step.session_id, call.step.root_session_id),
                (
                    SessionId::derive(OWNER, &[&native("a-1")]),
                    Some(SessionId::derive(OWNER, &[&native("s-1")]))
                )
            );
        }
    }

    #[test]
    fn each_result_of_a_line_ends_its_own_call_kept_as_written() {
        let body = r#"{"type":"user","uuid":"u-7","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{"content":[{"type":"text","text":"Note."},{"type":"tool_result","tool_use_id":"toolu_a","content":[{"type":"text","text":"a"}]},{"type":"tool_result","tool_use_id":"toolu_b","content":"<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>","is_error":true},{"type":"tool_result","tool_use_id":"toolu_c"}]},"toolUseResult":{"agentId":"a-1"}}"#;
        assert_eq!(
            ends(body),
            Some(vec![
                end(
                    "toolu_a",
                    StepStatus::Ok,
                    Some(r#"[{"type":"text","text":"a"}]"#),
                    None
                ),
                end(
                    "toolu_b",
                    StepStatus::Error,
                    Some(
                        "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>"
                    ),
                    None
                ),
                end("toolu_c", StepStatus::Ok, None, None),
            ])
        );
    }

    // A refused call's line as Claude Code 2.1.312 writes it: the decision's message as the result,
    // `toolUseResult` naming the refusal, and its kind.
    #[test]
    fn a_refused_calls_kind_sets_its_status() {
        const REJECTED: &str = "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). STOP what you are doing and wait for the user to tell you how to proceed.";
        let refused = |kind: &str| {
            let kind = if kind.is_empty() {
                String::new()
            } else {
                format!(r#","toolDenialKind":"{kind}""#)
            };
            format!(
                r#"{{"type":"user","uuid":"u-8","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{{"content":[{{"type":"tool_result","tool_use_id":"toolu_a","content":"{REJECTED}","is_error":true}}]}},"toolUseResult":"User rejected tool use"{kind}}}"#
            )
        };
        for (kind, status) in [
            ("user-rejected", StepStatus::Denied),
            ("permission-rule", StepStatus::Denied),
            ("automode-blocked", StepStatus::Denied),
            ("automode-unavailable", StepStatus::Denied),
            ("automode-parsing-error", StepStatus::Denied),
            ("interrupted", StepStatus::Cancelled),
            ("cancelled", StepStatus::Cancelled),
            // A kind this build doesn't write, or none, falls back to `is_error`.
            ("a-later-kind", StepStatus::Error),
            ("", StepStatus::Error),
        ] {
            assert_eq!(
                ends(&refused(kind)),
                Some(vec![end("toolu_a", status, Some(REJECTED), None)]),
                "{kind}"
            );
        }
        // The kind describes a line's one result, so a line of several keeps each `is_error`.
        let two = r#"{"type":"user","uuid":"u-8","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"a","is_error":true},{"type":"tool_result","tool_use_id":"toolu_b","content":"b"}]},"toolDenialKind":"user-rejected"}"#;
        assert_eq!(
            ends(two),
            Some(vec![
                end("toolu_a", StepStatus::Error, Some("a"), None),
                end("toolu_b", StepStatus::Ok, Some("b"), None),
            ])
        );
    }

    // Claude Code 2.1.325 marks a denial that lands after the tool started with
    // `toolDenialAfterRun`, keeping its kind: a hook's refusal, or its own interruption.
    #[test]
    fn a_refusal_after_the_call_ran_leaves_the_status_to_the_result() {
        let denied = |kind: &str, is_error: bool, after_run: &str| {
            format!(
                r#"{{"type":"user","uuid":"u-8","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{{"content":[{{"type":"tool_result","tool_use_id":"toolu_a","content":"Blocked by hook.","is_error":{is_error}}}]}},"toolDenialKind":"{kind}"{after_run}}}"#
            )
        };
        let after_run = r#","toolDenialAfterRun":true"#;
        for (kind, is_error, after_run, status) in [
            ("permission-rule", true, after_run, StepStatus::Error),
            ("permission-rule", false, after_run, StepStatus::Ok),
            ("permission-rule", true, "", StepStatus::Denied),
            ("interrupted", true, after_run, StepStatus::Cancelled),
            ("cancelled", true, after_run, StepStatus::Cancelled),
        ] {
            assert_eq!(
                ends(&denied(kind, is_error, after_run)),
                Some(vec![end("toolu_a", status, Some("Blocked by hook."), None)]),
                "{kind} {is_error} {after_run}"
            );
        }
    }

    #[test]
    fn a_bash_or_monitor_call_writes_its_category_and_shell_stages() {
        let body = r#"{"type":"assistant","uuid":"u-9","sessionId":"s-1","promptId":"p-1","timestamp":"2026-11-02T17:00:05Z","message":{"content":[{"type":"tool_use","id":"toolu_a","name":"Bash","input":{"command":"cd x && cargo test | tail -5","description":"Test"}},{"type":"tool_use","id":"toolu_b","name":"PowerShell","input":{"command":"Get-Item ."}},{"type":"tool_use","id":"toolu_c","name":"Teleport","input":{}},{"type":"tool_use","id":"toolu_d","name":"Monitor","input":{"command":"tail -f out.log | grep ERROR"}}]}}"#;
        let mapped = map(body).expect("mapped");
        let categories: Vec<_> = mapped
            .iter()
            .filter_map(|row| match row {
                CoreRow::ToolCall(call) => Some((call.native_id.as_str(), call.category)),
                _ => None,
            })
            .collect();
        assert_eq!(
            categories,
            [
                ("toolu_a", Some(ToolCategory::Shell)),
                ("toolu_b", Some(ToolCategory::Shell)),
                ("toolu_c", None),
                ("toolu_d", Some(ToolCategory::Shell)),
            ]
        );
        // Only bash command lines are parsed: PowerShell's isn't.
        let shells: Vec<_> = mapped
            .iter()
            .filter_map(|row| match row {
                CoreRow::ToolCallShell(shell) => Some((
                    shell.header.event_id,
                    shell.parse_status,
                    shell
                        .stages
                        .iter()
                        .map(|stage| {
                            stage.as_ref().map_or((None, None), |stage| {
                                (Some(&*stage.program), stage.subcommand.as_deref())
                            })
                        })
                        .collect::<Vec<_>>(),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            shells,
            [
                (
                    tool_call_id(&native("toolu_a")),
                    ShellParseStatus::Clean,
                    vec![
                        (Some("cd"), None),
                        (Some("cargo"), Some("test")),
                        (Some("tail"), None)
                    ]
                ),
                (
                    tool_call_id(&native("toolu_d")),
                    ShellParseStatus::Clean,
                    vec![(Some("tail"), None), (Some("grep"), None)]
                ),
            ]
        );
    }

    #[test]
    fn a_forks_copy_of_a_line_writes_nothing() {
        let copied = r#""forkedFrom":{"sessionId":"s-1","messageUuid":"u-1"}"#;
        let call = |forked_from: &str| {
            format!(
                r#"{{"type":"assistant","uuid":"u-9","sessionId":"s-2",{forked_from}"timestamp":"2026-11-02T17:00:05Z","message":{{"content":[{{"type":"tool_use","id":"toolu_a","name":"Bash","input":{{"command":"git status"}}}}]}}}}"#
            )
        };
        let result = |forked_from: &str| {
            format!(
                r#"{{"type":"user","uuid":"u-9","sessionId":"s-2",{forked_from}"timestamp":"2026-11-02T17:00:10Z","message":{{"content":[{{"type":"tool_result","tool_use_id":"toolu_a","content":"Exit code 1","is_error":true}}]}}}}"#
            )
        };
        for copy in [call(&format!("{copied},")), result(&format!("{copied},"))] {
            assert_eq!(
                map_outcome(&TranscriptNormalizer::new(), &raw_line(&copy)),
                MapOutcome::Skipped(FORK_COPY)
            );
        }
        for copy in [call(""), result("")] {
            let mut copy = raw_line(&copy);
            copy.resource
                .insert(HEADLESS_FORK_COPY.to_string(), "true".to_owned());
            assert_eq!(
                map_outcome(&TranscriptNormalizer::new(), &copy),
                MapOutcome::Skipped(FORK_COPY)
            );
        }
        // A line that doesn't name the line it copies is the fork's own.
        let own = r#""forkedFrom":{"sessionId":"s-1"},"#;
        assert_eq!(map(&call(own)).map(|rows| rows.len()), Some(3));
        assert_eq!(map(&result(own)).map(|rows| rows.len()), Some(2));
    }

    #[test]
    fn a_failed_results_exit_code_is_read_from_its_first_line() {
        let body = r#"{"type":"user","uuid":"u-9","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"Exit code 2\nerror: no such file","is_error":true},{"type":"tool_result","tool_use_id":"toolu_b","content":"<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>","is_error":true},{"type":"tool_result","tool_use_id":"toolu_c","content":"Exit code 3"},{"type":"tool_result","tool_use_id":"toolu_m","content":"Exit code 7\nboom","is_error":true}]}}"#;
        let exit_codes: Vec<_> = map(body)
            .expect("mapped")
            .iter()
            .filter_map(|row| match row {
                CoreRow::ToolCallEnd(end) => Some(end.exit_code),
                _ => None,
            })
            .collect();
        // A success carries no code, whatever its text says; `toolu_m` may be an MCP call's.
        assert_eq!(exit_codes, [Some(2), None, None, Some(7)]);
    }

    #[test]
    fn a_failed_end_gets_a_fingerprint_and_a_template_only_without_an_exit_code() {
        let body = r#"{"type":"user","uuid":"u-9","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":"Exit code 2\nerror: no such file","is_error":true},{"type":"tool_result","tool_use_id":"toolu_b","content":"<tool_use_error>File /src/lib.rs has not been read yet.</tool_use_error>","is_error":true},{"type":"tool_result","tool_use_id":"toolu_c","content":"Exit code 3"}]}}"#;
        let rows = map(body).expect("mapped");
        let templates: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::ContentErrors(content) => {
                    Some((content.header.event_id, &*content.message_template))
                }
                _ => None,
            })
            .collect();
        let template = "File <path> has not been read yet.";
        let ends: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::ToolCallEnd(end) => Some(end),
                _ => None,
            })
            .collect();
        let fingerprints: Vec<_> = ends
            .iter()
            .map(|end| (end.header.event_id, end.error_fingerprint))
            .collect();
        let fingerprint =
            |end: usize, template| ends[end].fingerprint(&HarnessKind::ClaudeCode, template);
        let id = |tool_use_id| tool_call_id(&native(tool_use_id));
        // An exit code groups a failure, a template one without; a success has none.
        assert_eq!(
            ends.iter().map(|end| end.exit_code).collect::<Vec<_>>(),
            [Some(2), None, None]
        );
        assert_eq!(
            fingerprints,
            [
                (id("toolu_a"), fingerprint(0, None)),
                (id("toolu_b"), fingerprint(1, Some(template))),
                (id("toolu_c"), None),
            ]
        );
        assert!(fingerprints[..2].iter().all(|(_, f)| f.is_some()));
        assert_eq!(templates, [(id("toolu_b"), template)]);
    }

    #[test]
    fn a_failed_result_of_blocks_is_templated_from_its_text() {
        let withheld = |tool: &str, reason: &str| {
            format!(
                r#"{{"type":"user","uuid":"u-9","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{{"content":[{{"type":"tool_result","tool_use_id":"toolu_a","is_error":true,"content":[{{"type":"text","text":"{tool} ran, and a plugin withheld its result: {reason}"}}]}}]}}}}"#
            )
        };
        let failure = |body: &str| {
            let rows = map(body).expect("mapped");
            let [
                CoreRow::ToolCallEnd(end),
                CoreRow::ContentErrors(template),
                CoreRow::ContentToolResults(result),
            ] = rows.as_slice()
            else {
                panic!("an end, its template and its result, got {rows:?}");
            };
            assert_eq!(
                end.error_fingerprint,
                end.fingerprint(&HarnessKind::ClaudeCode, Some(&template.message_template))
            );
            assert!(
                result.result.starts_with(r#"[{"type":"text""#),
                "kept as written"
            );
            (template.message_template.to_string(), end.error_fingerprint)
        };
        let (denied, denied_fingerprint) = failure(&withheld("Bash", "denied"));
        let (blocked, blocked_fingerprint) = failure(&withheld("Bash", "blocked by policy"));
        assert_eq!(
            (denied.as_str(), blocked.as_str()),
            (
                "Bash ran, and a plugin withheld its result: denied",
                "Bash ran, and a plugin withheld its result: blocked by policy"
            )
        );
        assert_ne!(denied_fingerprint, blocked_fingerprint);

        let image =
            r#"{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AA"}}"#;
        for (content, text) in [
            (r#""Exit code 1""#.to_owned(), "Exit code 1"),
            (
                r#"[{"type":"text","text":"a"},{"type":"text","text":"b"}]"#.to_owned(),
                "a",
            ),
            (format!(r#"[{image},{{"type":"text","text":"b"}}]"#), "b"),
            (format!("[{image}]"), &format!("[{image}]")),
            ("{}".to_owned(), "{}"),
        ] {
            let content = RawValue::from_string(content).expect("JSON");
            assert_eq!(failure_text(&content), text, "{content}");
        }
    }

    #[test]
    fn a_hook_attachment_writes_its_run_keyed_on_its_line_and_scrys_own_is_skipped() {
        let run = |marker: &str| {
            let body = line("attachment", marker);
            let uuid: NativeId =
                serde_json::from_str::<serde_json::Value>(body).expect("JSON")["uuid"]
                    .as_str()
                    .and_then(|uuid| uuid.parse().ok())
                    .expect("a uuid");
            let rows = map(body).expect("mapped");
            let Some(CoreRow::HookRun(run)) = rows.first() else {
                panic!("a hook run first, got {rows:?}");
            };
            assert_eq!(
                run.header.event_id,
                EventId::derive_in(CoreTable::HookRun, OWNER, &[&uuid])
            );
            let templates: Vec<_> = rows[1..]
                .iter()
                .map(|row| match row {
                    CoreRow::ContentErrors(content) => {
                        assert_eq!(content.header.event_id, run.header.event_id);
                        content.message_template.to_string()
                    }
                    other => panic!("a template, got {other:?}"),
                })
                .collect();
            ((**run).clone(), templates)
        };

        let (failed, templates) = run("./lint.sh");
        let template = "lint: <path>:<num>: unused import";
        assert_eq!(templates, [template]);
        assert!(failed.error_fingerprint.is_some());
        assert_eq!(
            failed.error_fingerprint,
            failed.fingerprint(&HarnessKind::ClaudeCode, Some(template))
        );
        assert_eq!(
            (
                failed.step.status,
                failed.event.as_str(),
                failed.command.as_deref(),
                failed.exit_code,
                failed.duration_ms,
                failed.step.parent_event_id,
            ),
            (
                StepStatus::Error,
                "PostToolUse",
                Some("./lint.sh"),
                Some(1),
                Some(340),
                Some(tool_call_id(&native("toolu_fixture0001"))),
            )
        );
        assert_eq!(
            failed.step.end_time.map(|end| end - failed.step.start_time),
            Some(chrono::TimeDelta::milliseconds(340))
        );

        // A `Stop` hook's `toolUseID` is a random id, so it names no parent.
        for (marker, status) in [
            ("./notify.sh", StepStatus::Cancelled),
            ("./format.sh", StepStatus::Ok),
        ] {
            let (run, templates) = run(marker);
            assert_eq!(
                (
                    run.step.status,
                    run.error_fingerprint,
                    run.step.parent_event_id,
                    templates.len()
                ),
                (status, None, None, 0),
                "{marker}"
            );
        }

        let scrys = line("attachment", "scry hook claude-code");
        assert!(matches!(
            map_outcome(&TranscriptNormalizer::new(), &raw_line(scrys)),
            MapOutcome::Skipped(rule) if rule == CAPTURE_HOOK_ATTACHMENT
        ));
        let mut copy: serde_json::Value =
            serde_json::from_str(line("attachment", "./lint.sh")).expect("JSON");
        copy["forkedFrom"] = serde_json::json!({ "sessionId": "s-0", "messageUuid": "u-0" });
        assert!(matches!(
            map_outcome(&TranscriptNormalizer::new(), &raw_line(&copy.to_string())),
            MapOutcome::Skipped(rule) if rule == FORK_COPY
        ));
    }

    #[test]
    fn a_blocking_run_and_one_that_failed_around_its_command_are_failures_with_their_text() {
        let cases = [
            // A block's command and text come from its `blockingError`.
            (
                "./guard.sh",
                "[<path>]: lib.rs changed outside the plan",
                None,
            ),
            (
                "./audit.sh",
                "Failed to prepare hook input: tool_response is <num> bytes over the limit",
                Some(3),
            ),
        ];
        for (command, template, duration_ms) in cases {
            let rows = map(line("attachment", command)).expect("mapped");
            let [CoreRow::HookRun(run), CoreRow::ContentErrors(content)] = rows.as_slice() else {
                panic!("a hook run and its template, got {rows:?}");
            };
            assert_eq!(
                (
                    run.step.status,
                    run.command.as_deref(),
                    run.exit_code,
                    run.duration_ms,
                    &*content.message_template,
                ),
                (
                    StepStatus::Error,
                    Some(command),
                    None,
                    duration_ms,
                    template
                ),
                "{command}"
            );
            assert_eq!(
                run.error_fingerprint,
                run.fingerprint(&HarnessKind::ClaudeCode, Some(template)),
                "{command}"
            );
            assert_eq!(
                run.step.parent_event_id,
                Some(tool_call_id(&native("toolu_fixture0001")))
            );
        }
    }

    #[test]
    fn a_stop_summary_writes_only_the_blocks_no_attachment_records() {
        let body = line("system", "stop_hook_summary");
        let summary: serde_json::Value = serde_json::from_str(body).expect("JSON");
        let uuid: NativeId = summary["uuid"]
            .as_str()
            .expect("a uuid")
            .parse()
            .expect("an id");
        let rows = map(body).expect("mapped");
        let [CoreRow::HookRun(run), CoreRow::ContentErrors(content)] = rows.as_slice() else {
            panic!("one hook run and its template, got {rows:?}");
        };
        // `./format.sh`, first, has the duration of the attachment that records it.
        let index: NativeId = "1".parse().expect("an id");
        let template = "[<path>]: step <num> of the plan is open";
        assert_eq!(
            (
                run.header.event_id,
                run.event.as_str(),
                run.command.as_deref(),
                run.exit_code,
                run.duration_ms,
                run.step.status,
                run.step.end_time,
                &*content.message_template,
            ),
            (
                EventId::derive_in(CoreTable::HookRun, OWNER, &[&uuid, &index]),
                "Stop",
                Some("./plan-check.sh"),
                Some(2),
                None,
                StepStatus::Error,
                Some(run.step.start_time),
                template,
            )
        );
        assert_eq!(
            run.error_fingerprint,
            run.fingerprint(&HarnessKind::ClaudeCode, Some(template))
        );

        let summary_of = |infos: serde_json::Value, errors: serde_json::Value, agent: bool| {
            let mut summary = summary.clone();
            summary["hookInfos"] = infos;
            summary["hookErrors"] = errors;
            if agent {
                summary["agentId"] = "a-1".into();
                summary["isSidechain"] = true.into();
            }
            summary.to_string()
        };
        // A prompt hook that wasn't met blocks with no exit code, and a subagent's is `SubagentStop`.
        let prompt = serde_json::json!([{ "command": "Is the plan done?", "promptText": "Is the plan done?" }]);
        let rows = map(&summary_of(
            prompt,
            serde_json::json!(["[Is the plan done?]: no"]),
            true,
        ))
        .expect("mapped");
        let Some(CoreRow::HookRun(run)) = rows.first() else {
            panic!("a hook run first, got {rows:?}");
        };
        assert_eq!((run.event.as_str(), run.exit_code), ("SubagentStop", None));
        // A JSON block has its attachment, and a failure's text names no command.
        let commands =
            serde_json::json!([{ "command": "./plan-check.sh" }, { "command": "./lint.sh" }]);
        let errors = serde_json::json!(["step 2 of the plan is open", "lint failed"]);
        assert!(matches!(
            map_outcome(&TranscriptNormalizer::new(), &raw_line(&summary_of(commands, errors, false))),
            MapOutcome::Skipped(rule) if rule == HOOK_SUMMARY
        ));
        let mut copy = summary.clone();
        copy["forkedFrom"] = serde_json::json!({ "sessionId": "s-0", "messageUuid": "u-0" });
        assert!(matches!(
            map_outcome(&TranscriptNormalizer::new(), &raw_line(&copy.to_string())),
            MapOutcome::Skipped(rule) if rule == FORK_COPY
        ));
    }

    #[test]
    fn only_a_successful_run_of_scrys_hook_command_is_skipped() {
        // scry's command at a path that no longer exists, as the shell reports it.
        let scrys = |kind: &str, exit_code: Option<i32>| {
            let exit_code =
                exit_code.map_or(String::new(), |code| format!(r#","exitCode":{code}"#));
            format!(
                r#"{{"type":"attachment","uuid":"u-1","sessionId":"s-1","timestamp":"2026-11-02T17:00:06Z","attachment":{{"type":"{kind}","hookEvent":"PreToolUse","toolUseID":"toolu_1","command":"/opt/scry/bin/scry hook claude-code --port 14319"{exit_code},"stderr":"/bin/sh: 1: /opt/scry/bin/scry: not found"}}}}"#
            )
        };
        assert!(matches!(
            map_outcome(&TranscriptNormalizer::new(), &raw_line(&scrys("hook_success", Some(0)))),
            MapOutcome::Skipped(rule) if rule == CAPTURE_HOOK_ATTACHMENT
        ));
        let template = "<path>: <num>: <path>: not found";
        for (kind, exit_code, status, template) in [
            (
                "hook_non_blocking_error",
                Some(127),
                StepStatus::Error,
                Some(template),
            ),
            ("hook_cancelled", None, StepStatus::Cancelled, None),
        ] {
            let rows = map(&scrys(kind, exit_code)).expect("mapped");
            let [CoreRow::HookRun(run), content @ ..] = rows.as_slice() else {
                panic!("a hook run, got {rows:?}");
            };
            let templates: Vec<_> = content
                .iter()
                .filter_map(|row| match row {
                    CoreRow::ContentErrors(content) => Some(&*content.message_template),
                    _ => None,
                })
                .collect();
            assert_eq!(
                (run.step.status, run.exit_code, templates),
                (status, exit_code, template.into_iter().collect()),
                "{kind}"
            );
            assert_eq!(
                run.error_fingerprint,
                run.fingerprint(&HarnessKind::ClaudeCode, template),
                "{kind}"
            );
            assert_eq!(
                run.error_fingerprint.is_some(),
                template.is_some(),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_denied_or_cancelled_end_has_no_fingerprint() {
        for kind in ["user-rejected", "interrupted"] {
            let body = format!(
                r#"{{"type":"user","uuid":"u-8","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{{"content":[{{"type":"tool_result","tool_use_id":"toolu_a","content":"User rejected tool use","is_error":true}}]}},"toolDenialKind":"{kind}"}}"#
            );
            let rows = map(&body).expect("mapped");
            assert!(
                rows.iter().all(|row| match row {
                    CoreRow::ToolCallEnd(end) => end.error_fingerprint.is_none(),
                    other => other.table() != CoreTable::ContentErrors,
                }),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_prompt_has_no_results_and_a_broken_result_fails_its_line() {
        assert_eq!(
            ends(line("user", "Rename the helper in lib.rs.")),
            Some(Vec::new())
        );
        for broken in [
            r#"{"type":"user","sessionId":"s-1","timestamp":"2026-11-02T17:00:10Z","message":{"content":[{"type":"tool_result","content":"x"}]}}"#,
            r#"{"type":"user","sessionId":"s-1","message":{"content":"Hi."}}"#,
            r#"{"type":"user","timestamp":"2026-11-02T17:00:10Z","message":{"content":"Hi."}}"#,
        ] {
            assert_eq!(ends(broken), None, "{broken}");
        }
    }

    #[test]
    fn tools_are_kinded_by_name() {
        let kind = |name: &str| {
            let name: ToolName = name.parse().expect("a valid name");
            (tool_kind(&name), mcp_server(&name).map(str::to_owned))
        };
        assert_eq!(kind("Agent"), (ToolKind::Subagent, None));
        assert_eq!(kind("Skill"), (ToolKind::Skill, None));
        assert_eq!(kind("Bash"), (ToolKind::Builtin, None));
        assert_eq!(
            kind("mcp__claude_ai_Linear__list_issues"),
            (ToolKind::Mcp, Some("claude_ai_Linear".to_owned()))
        );
        assert_eq!(kind("mcp____x"), (ToolKind::Builtin, None));
        assert_eq!(kind("mcp__solo"), (ToolKind::Builtin, None));
    }

    #[test]
    fn title_name_and_relocated_lines_write_session_events_of_their_type() {
        let events: Vec<_> = [
            line("ai-title", "aiTitle"),
            line("custom-title", "customTitle"),
            line("agent-name", "agentName"),
            line("relocated", "relocatedCwd"),
        ]
        .into_iter()
        .flat_map(|body| map(body).expect("mapped"))
        .map(|row| match row {
            CoreRow::SessionEvent(event) => (
                event.kind.to_string(),
                event.title.as_deref().map(str::to_owned),
                event.session_id,
                event.header.ts,
            ),
            other => panic!("a session event, got {other:?}"),
        })
        .collect();
        let custom_at = at(13) + chrono::TimeDelta::milliseconds(500);
        assert_eq!(
            events,
            [
                (
                    "ai-title".into(),
                    Some("Rename a helper".into()),
                    session(),
                    at(59)
                ),
                (
                    "custom-title".into(),
                    Some("Helper rename".into()),
                    session(),
                    custom_at
                ),
                (
                    "agent-name".into(),
                    Some("quiet-river".into()),
                    session(),
                    at(59)
                ),
                (
                    "relocated".into(),
                    Some("/work/demo/app".into()),
                    session(),
                    at(59)
                ),
            ]
        );
    }

    #[test]
    fn a_worktree_line_writes_its_path_and_state_and_a_left_worktree_an_untitled_event() {
        let [CoreRow::SessionEvent(entered)] =
            &map(line("worktree-state", "worktreePath")).expect("mapped")[..]
        else {
            panic!("one session event");
        };
        assert_eq!(
            (
                entered.kind.as_str(),
                entered.title.as_deref(),
                entered.session_id,
                entered.header.ts
            ),
            (
                "worktree-state",
                Some("/work/demo/.claude/worktrees/rename"),
                session(),
                at(59)
            )
        );
        assert_eq!(
            entered.header.attributes,
            BTreeMap::from(
                [
                    ("claude-code.entered_existing", "false"),
                    ("claude-code.hook_based", "false"),
                    ("claude-code.made_elsewhere", "true"),
                    ("claude-code.original_branch", "main"),
                    ("claude-code.original_cwd", "/work/demo"),
                    ("claude-code.original_head_commit", "0123abc"),
                    ("claude-code.pre_enter_original_cwd", "/work/demo/app"),
                    ("claude-code.tmux_session_name", "demo-rename"),
                    ("claude-code.worktree_branch", "worktree-rename"),
                    ("claude-code.worktree_name", "rename"),
                    ("claude-code.worktree_session_id", fixture::SESSION_ID),
                ]
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
            )
        );

        // The worktree's own session id is kept as written, even where it isn't the line's.
        let forked = r#"{"type":"worktree-state","sessionId":"s-1","worktreeSession":{"worktreePath":"/w/a","sessionId":"s-parent"}}"#;
        let [CoreRow::SessionEvent(forked)] = &map(forked).expect("mapped")[..] else {
            panic!("one session event");
        };
        assert_eq!(
            (
                forked.session_id,
                forked
                    .header
                    .attributes
                    .get("claude-code.worktree_session_id")
                    .map(String::as_str)
            ),
            (
                SessionId::derive(OWNER, &[&native("s-1")]),
                Some("s-parent")
            )
        );

        let left = r#"{"type":"worktree-state","sessionId":"s-1","worktreeSession":null}"#;
        let [CoreRow::SessionEvent(left)] = &map(left).expect("mapped")[..] else {
            panic!("one session event");
        };
        assert_eq!(
            (left.kind.as_str(), left.title.as_deref()),
            ("worktree-state", None)
        );
        assert!(left.header.attributes.is_empty());
    }

    /// The event id of the first row `body` maps to when the agent reads it at `second`.
    fn event_id_read_at(body: &str, second: u32) -> EventId {
        let raw = record(TRANSCRIPT, body, at(second), &[]);
        rows(&TranscriptNormalizer::new(), &raw).expect("mapped")[0]
            .header()
            .event_id
    }

    #[test]
    fn each_worktree_and_leaving_one_get_an_event_and_a_repeated_state_the_same_one() {
        let worktree = |path: &str, branch: &str| {
            format!(
                r#"{{"type":"worktree-state","sessionId":"s-1","worktreeSession":{{"worktreePath":"{path}","worktreeBranch":"{branch}"}}}}"#
            )
        };
        let left = |session: &str| {
            format!(r#"{{"type":"worktree-state","sessionId":"{session}","worktreeSession":null}}"#)
        };
        let first = event_id_read_at(&worktree("/work/a", "a"), 59);
        // A copy re-appended later, or one whose other fields changed, is the same worktree.
        assert_eq!(first, event_id_read_at(&worktree("/work/a", "a"), 30));
        assert_eq!(first, event_id_read_at(&worktree("/work/a", "b"), 59));
        assert_ne!(first, event_id_read_at(&worktree("/work/b", "a"), 59));
        // Leaving is one event per session, however often the session leaves.
        let exit = event_id_read_at(&left("s-1"), 59);
        assert_ne!(first, exit);
        assert_eq!(exit, event_id_read_at(&left("s-1"), 30));
        assert_ne!(exit, event_id_read_at(&left("s-2"), 59));
    }

    #[test]
    fn a_moved_session_gets_an_event_per_folder_and_a_repeated_folder_the_same_one() {
        let relocated = |session: &str, folder: &str| {
            format!(r#"{{"type":"relocated","sessionId":"{session}","relocatedCwd":"{folder}"}}"#)
        };
        let first = event_id_read_at(&relocated("s-1", "/work/a"), 59);
        assert_eq!(first, event_id_read_at(&relocated("s-1", "/work/a"), 30));
        assert_ne!(first, event_id_read_at(&relocated("s-1", "/work/b"), 59));
        assert_ne!(first, event_id_read_at(&relocated("s-2", "/work/a"), 59));
    }

    #[test]
    fn a_renamed_session_gets_a_second_event_and_a_repeated_title_the_same_one() {
        let first = r#"{"type":"ai-title","sessionId":"s-1","aiTitle":"One"}"#;
        let renamed = r#"{"type":"ai-title","sessionId":"s-1","aiTitle":"Two"}"#;
        let other_session = r#"{"type":"ai-title","sessionId":"s-2","aiTitle":"One"}"#;
        let id = event_id_read_at(first, 59);
        assert_eq!(id, event_id_read_at(first, 30));
        assert_ne!(id, event_id_read_at(renamed, 59));
        assert_ne!(id, event_id_read_at(other_session, 59));
    }

    #[test]
    fn link_lines_write_the_pull_request_and_frame_the_session_published_and_its_count() {
        let [CoreRow::Artifact(pull_request)] = &map(line("pr-link", "prUrl")).expect("mapped")[..]
        else {
            panic!("one artifact");
        };
        let [CoreRow::Artifact(frame), CoreRow::SessionEvent(count)] =
            &map(line("frame-link", "frameUrl")).expect("mapped")[..]
        else {
            panic!("an artifact and its count");
        };
        assert_eq!(
            (
                pull_request.session_id,
                &pull_request.artifact,
                &*pull_request.url,
                pull_request.title.as_deref(),
            ),
            (
                session(),
                &Artifact::PullRequest {
                    repository: "example/demo".into(),
                    number: 7,
                },
                "https://example.com/example/demo/pull/7",
                None,
            )
        );
        assert_eq!(
            (
                count.kind.as_str(),
                count.title.as_deref(),
                count.session_id
            ),
            ("artifacts_published", Some("1"), session())
        );
        assert_eq!(
            (
                frame.session_id,
                &frame.artifact,
                &*frame.url,
                frame.title.as_deref(),
                frame.header.attributes.get(FRAME_PATH).map(String::as_str),
            ),
            (
                session(),
                &Artifact::Frame,
                "https://frames.example/f-1",
                Some("Helper rename"),
                Some("/work/demo/notes.html"),
            )
        );
    }

    #[test]
    fn a_frame_link_without_a_frame_writes_its_count_as_a_session_event() {
        let body = r#"{"type":"frame-link","sessionId":"s-1","timestamp":"2026-11-02T17:00:20Z","artifactCount":3}"#;
        let [CoreRow::SessionEvent(event)] = &map(body).expect("mapped")[..] else {
            panic!("one session event");
        };
        assert_eq!(
            (
                event.kind.as_str(),
                event.title.as_deref(),
                event.session_id,
                event.header.ts
            ),
            (
                "artifacts_published",
                Some("3"),
                SessionId::derive(OWNER, &[&native("s-1")]),
                at(20)
            )
        );
    }

    #[test]
    fn a_repeated_link_line_keys_one_row_and_another_session_url_or_time_its_own() {
        let id = |body: &str| map(body).expect("mapped")[0].header().event_id;
        let pr = |session: &str, url: &str, at: &str| {
            format!(
                r#"{{"type":"pr-link","sessionId":"{session}","prNumber":7,"prRepository":"o/r","prUrl":"{url}","timestamp":"{at}"}}"#
            )
        };
        let frame = |session: &str, url: &str, at: &str| {
            format!(
                r#"{{"type":"frame-link","sessionId":"{session}","frameUrl":"{url}","timestamp":"{at}"}}"#
            )
        };
        let (first, later) = ("2026-11-02T17:00:20Z", "2026-11-02T17:00:21Z");
        let (url, other_url) = (
            "https://example.com/o/r/pull/7",
            "https://example.com/o/r/pull/8",
        );
        for line in [pr, frame] {
            let original = id(&line("s-1", url, first));
            assert_eq!(original, id(&line("s-1", url, first)));
            for other in [
                line("s-1", url, later),
                line("s-1", other_url, first),
                line("s-2", url, first),
            ] {
                assert_ne!(original, id(&other), "{other}");
            }
        }

        // A count is the session's, so only its session and time key it.
        let count = |session: &str, at: &str| {
            format!(
                r#"{{"type":"frame-link","sessionId":"{session}","artifactCount":1,"timestamp":"{at}"}}"#
            )
        };
        let original = id(&count("s-1", first));
        assert_eq!(original, id(&count("s-1", first)));
        assert_ne!(original, id(&count("s-1", later)));
        assert_ne!(original, id(&count("s-2", first)));
    }

    #[test]
    fn lines_without_tool_blocks_are_skipped_and_lines_that_dont_parse_malformed() {
        let outcome = |body: &str| map_outcome(&TranscriptNormalizer::new(), &raw_line(body));
        assert_eq!(
            outcome(line("user", "Rename the helper in lib.rs.")),
            MapOutcome::Skipped(NO_TOOL_BLOCK)
        );
        assert_eq!(
            outcome(r#"{"type":"ai-title","sessionId":"s-1","aiTitle":""}"#),
            MapOutcome::Skipped(EMPTY_TITLE)
        );
        for broken in [
            "not json",
            r#"{"no":"type"}"#,
            // The fork placeholder still needs a tool_use_id.
            r#"{"type":"user","uuid":"directive","parentUuid":"launch","sessionId":"s-1","agentId":"child",
                "isSidechain":true,"timestamp":"2026-11-02T17:00:05Z","message":{"content":[
                {"type":"tool_result","content":[{"type":"text","text":"Fork started — that fork is you."}]},
                {"type":"text","text":"Read the file."}]}}"#,
            r#"{"type":{"queue-operation":null}}"#,
            r#"{"type":{"assistant":null},"sessionId":"s-1","timestamp":"2026-11-02T17:00:05Z","message":{"content":[]}}"#,
            r#"{"type":"assistant","sessionId":"s-1","timestamp":"2026-11-02T17:00:05Z","message":{"content":[{"type":{"tool_use":null},"id":"toolu_a","name":"Read","input":{}}]}}"#,
            r#"{"type":"assistant","sessionId":"s-1","timestamp":"2026-11-02T17:00:05Z","message":{"content":[{"type":"tool_use","name":"Read","input":{}}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-02T17:00:05Z","message":{"content":[]}}"#,
            r#"{"type":"ai-title","sessionId":"s-1"}"#,
            "{\"type\":\"ai-title\",\"sessionId\":\"s-1\",\"aiTitle\":\"a\\u001fb\"}",
            r#"{"type":"pr-link","sessionId":"s-1","prNumber":7,"prRepository":"o/r","timestamp":"2026-11-02T17:00:20Z"}"#,
            r#"{"type":"pr-link","sessionId":"s-1","prNumber":"7","prRepository":"o/r","prUrl":"https://example.com/o/r/pull/7","timestamp":"2026-11-02T17:00:20Z"}"#,
            r#"{"type":"pr-link","prNumber":7,"prRepository":"o/r","prUrl":"https://example.com/o/r/pull/7","timestamp":"2026-11-02T17:00:20Z"}"#,
            r#"{"type":"frame-link","sessionId":"s-1","artifactCount":1}"#,
            r#"{"type":"frame-link","sessionId":"s-1","timestamp":"2026-11-02T17:00:20Z"}"#,
            r#"{"type":"relocated","sessionId":"s-1"}"#,
            r#"{"type":"relocated","sessionId":"s-1","relocatedCwd":""}"#,
            r#"{"type":"relocated","relocatedCwd":"/work/a"}"#,
            r#"{"type":"worktree-state","sessionId":"s-1"}"#,
            r#"{"type":"worktree-state","sessionId":"s-1","worktreeSession":{}}"#,
            r#"{"type":"worktree-state","sessionId":"s-1","worktreeSession":{"worktreePath":""}}"#,
            r#"{"type":"worktree-state","sessionId":"s-1","worktreeSession":{"worktreePath":"/w/a","hookBased":"yes"}}"#,
            r#"{"type":"worktree-state","worktreeSession":null}"#,
        ] {
            assert_eq!(outcome(broken), MapOutcome::Malformed, "{broken}");
        }
    }

    proptest! {
        #[test]
        fn map_never_panics(body in any::<String>()) {
            let _ = map(&body);
        }

        #[test]
        fn map_never_panics_on_line_shaped_input(
            kind in prop::sample::select(vec!["assistant", "ai-title", "custom-title", "agent-name", "relocated", "worktree-state", "user", "pr-link", "frame-link"]),
            field in "[a-zA-Z_]{0,12}",
            text in any::<String>(),
        ) {
            let body = serde_json::json!({
                "type": kind,
                "sessionId": "s-1",
                "timestamp": "2026-11-02T17:00:05Z",
                field: text,
                "message": {"content": [{"type": "tool_use", "id": text, "name": text, "input": text}]},
            });
            let _ = map(&body.to_string());
        }
    }
}
