//! `core_session`, its end fact `core_session_end`, its facets `core_session_billing`,
//! `core_session_orchestrator` and `core_session_hook`, and its lifecycle rows
//! `core_session_event`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{FastModeState, RowHeader, StepStatus};
use crate::class::Column;
use crate::name::check_non_empty;
use crate::{EventId, ExtId, HarnessKind, ModelId, NativeId, SessionId, TurnId};

string_enum! {
    /// How a session relates to its parent session.
    pub enum Relation {
        /// Started by a tool call of the parent as a subagent.
        Subagent => "subagent",
        /// Copied from the parent's history and continued apart.
        Fork => "fork",
        /// The parent continued under a new id.
        Resume => "resume",
        /// Handed to another harness or thread by an orchestrator.
        Delegate => "delegate",
    }
}

string_newtype! {
    /// The wrapper that ran a harness's engine (`cli`, `sdk-ts`, `codex-tui`, `T3 Code`), as
    /// the record states it.
    pub struct Entrypoint, checked by check_non_empty;
}

string_newtype! {
    /// A path on the host that ran a harness, as the record states it; identity data.
    pub struct HostPath, checked by check_non_empty;
}

string_newtype! {
    /// A subagent's type, as the harness spells it (Claude Code `general-purpose`, `Explore`;
    /// Codex `explorer`, `worker`).
    pub struct AgentType, checked by check_non_empty;
}

/// A `core_session` row. Its `harness_version` (row header) is the version at the
/// session's start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The harness's own session id.
    pub native_id: NativeId,
    /// The harness.
    pub harness: HarnessKind,
    /// The wrapper that ran the engine, when the record names it.
    pub entrypoint: Option<Entrypoint>,
    /// The working directory, from which a project is resolved at query time.
    pub cwd: Option<HostPath>,
    /// The git branch checked out at the session's start, when the record names it.
    pub git_branch: Option<Box<str>>,
    /// The commit checked out at the session's start (Codex `git.commit_hash`).
    pub codex_git_commit: Option<Box<str>>,
    /// The repository's remote URL without its credentials (Codex's `git.repository_url`); a
    /// Claude Code session's is a [`GIT_REPOSITORY_URL_EVENT_KIND`] session event.
    pub git_repository_url: Option<Box<str>>,
    /// The parent session, when the record names it.
    pub parent_session_id: Option<SessionId>,
    /// The session tree's root, only when the record names it; else the linking stage
    /// resolves it through `parent_session_id`.
    pub root_session_id: Option<SessionId>,
    /// How the session relates to its parent.
    pub relation: Option<Relation>,
    /// The tool call that spawned the session, when the record names it; the stored session facts
    /// find a Claude Code Workflow agent's by [`CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE`]. A call
    /// whose record names its child instead keeps the child as its `spawned_session_id`.
    pub spawned_by: Option<EventId>,
    /// A subagent's type, as written (Codex `session_meta.agent_role`); null for a session that
    /// isn't one, or whose record names none.
    pub agent_type: Option<AgentType>,
}

impl SessionRow {
    /// The session's id: its row's `event_id`.
    pub const fn id(&self) -> SessionId {
        self.header.event_id.retype()
    }
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("native_id"),
    Column::meta("harness"),
    Column::meta("entrypoint"),
    Column::identity("cwd"),
    Column::identity("git_branch"),
    Column::identity("codex_git_commit"),
    Column::identity("git_repository_url"),
    Column::meta("parent_session_id"),
    Column::meta("root_session_id"),
    Column::meta("relation"),
    Column::meta("spawned_by"),
    Column::meta("agent_type"),
];

/// A `core_session_end` row: one report of a session's end. A session the harness resumes
/// ends once per run, and its end is its latest report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEndRow {
    /// The row header; `event_id` is the end report's own.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session that ended.
    pub session_id: SessionId,
    /// When the session ended.
    pub end_time: DateTime<Utc>,
    /// How it ended.
    pub status: StepStatus,
    /// The harness's stated reason (Claude Code `SessionEnd.reason`).
    pub reason: Option<Box<str>>,
}

pub(super) const END_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("end_time"),
    Column::meta("status"),
    Column::meta("reason"),
];

string_newtype! {
    /// The model provider a session bills through, as the harness spells it (`anthropic`,
    /// `openai`, `bedrock`).
    pub struct Provider, checked by check_non_empty;
}

string_newtype! {
    /// How a session signed in, as the harness spells it (Claude Code `apiKeySource`, Codex
    /// `auth_mode`).
    pub struct AuthMode, checked by check_non_empty;
}

/// A `core_session_billing` row: what a session's records say about how it bills, under the
/// session's `event_id`; `billing_kind` reads it at query time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionBillingRow {
    /// The row header; `event_id` is the session's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The provider.
    pub provider: Option<Provider>,
    /// How the session signed in.
    pub auth_mode: Option<AuthMode>,
    /// Claude Code's fast-mode state at the session's start.
    pub claude_code_fast_mode_state: Option<FastModeState>,
    /// Why Claude Code turned fast mode off, as it states it.
    pub claude_code_fast_mode_disabled_reason: Option<Box<str>>,
}

pub(super) const BILLING_COLUMNS: &[Column] = &[
    Column::meta("provider"),
    Column::meta("auth_mode"),
    Column::meta("claude_code_fast_mode_state"),
    Column::meta("claude_code_fast_mode_disabled_reason"),
];

/// A `core_session_orchestrator` row: what a wrapper's own store said about a session it ran
/// (T3 Code's thread), at one point of the wrapper's history.
///
/// Each row has an `event_id` of its own, so a later change to the thread writes another row; a
/// reader takes each session's newest row by `ts`, then by raw block and offset among rows of one
/// time. Never tokens or content, which the harness's own records hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOrchestratorRow {
    /// The row header; `ts` is when the wrapper last changed the thread.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session the wrapper ran.
    pub session_id: SessionId,
    /// The connector that read the wrapper's store (`t3code`).
    pub orchestrator: ExtId,
    /// The wrapper, as the session's entrypoint (`T3 Code`).
    pub entrypoint: Entrypoint,
    /// The wrapper's title for the thread.
    pub thread_title: Option<Box<str>>,
    /// The worktree the thread ran in.
    pub worktree: Option<HostPath>,
    /// The branch the thread ran on.
    pub git_branch: Option<Box<str>>,
    /// The model the thread asks its harness for.
    pub requested_model: Option<ModelId>,
    /// How the thread relates to the thread above it in the wrapper.
    pub relation: Option<Relation>,
    /// The session whose agent delegated the thread to this session's harness.
    pub delegated_by: Option<SessionId>,
    /// When the thread was archived.
    pub archived_at: Option<DateTime<Utc>>,
    /// When the thread was deleted.
    pub deleted_at: Option<DateTime<Utc>>,
    /// T3 Code's provider instance the thread runs on (`claudeAgent`, `codex`, or one a person
    /// added).
    pub t3code_provider_instance: Option<Box<str>>,
    /// T3 Code's runtime mode (`full-access`, `approval-required`).
    pub t3code_runtime_mode: Option<Box<str>>,
    /// T3 Code's interaction mode (`default`, `plan`).
    pub t3code_interaction_mode: Option<Box<str>>,
    /// Who created the thread (`user`, `agent`, `system`).
    pub t3code_created_by: Option<Box<str>>,
    /// Where the thread was created (`web`, `mobile`, `mcp`, `provider`, `server`).
    pub t3code_creation_source: Option<Box<str>>,
    /// Whether the thread is a side chat beside its parent.
    pub t3code_is_side_chat: bool,
    /// When the thread was pinned.
    pub t3code_pinned_at: Option<DateTime<Utc>>,
    /// A person's settle override (`settled`, `active`).
    pub t3code_settled_override: Option<Box<str>>,
    /// When the thread settled.
    pub t3code_settled_at: Option<DateTime<Utc>>,
    /// When a snoozed thread wakes.
    pub t3code_snoozed_until: Option<DateTime<Utc>>,
}

pub(super) const ORCHESTRATOR_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("orchestrator"),
    Column::meta("entrypoint"),
    Column::identity("thread_title"),
    Column::identity("worktree"),
    Column::identity("git_branch"),
    Column::meta("requested_model"),
    Column::meta("relation"),
    Column::meta("delegated_by"),
    Column::meta("archived_at"),
    Column::meta("deleted_at"),
    Column::meta("t3code_provider_instance"),
    Column::meta("t3code_runtime_mode"),
    Column::meta("t3code_interaction_mode"),
    Column::meta("t3code_created_by"),
    Column::meta("t3code_creation_source"),
    Column::meta("t3code_is_side_chat"),
    Column::meta("t3code_pinned_at"),
    Column::meta("t3code_settled_override"),
    Column::meta("t3code_settled_at"),
    Column::meta("t3code_snoozed_until"),
];

/// A `core_session_hook` row: what a session's hooks state about it, under the session's
/// `event_id`; the only folder a session that keeps no transcript has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHookRow {
    /// The row header; `event_id` is the session's.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The working directory, as the hook states it.
    pub cwd: HostPath,
}

pub(super) const HOOK_COLUMNS: &[Column] = &[Column::identity("cwd")];

string_newtype! {
    /// A rare session lifecycle kind, as the harness names it (`mcp_connect`, `mode_change`,
    /// `rewind`, `title`), or as scry names one the harness records without a kind of its own
    /// (`git_branch`, `artifacts_published`).
    pub struct SessionEventKind, checked by check_non_empty;
}

/// The [`SessionEventKind`] whose `title` holds a session's repository remote.
///
/// Claude Code writes one per prompt that carries `vcs.repository.url.full`, without its
/// credentials; a session's facts read its remote from its `core_session` row, else from the
/// earliest of these.
pub const GIT_REPOSITORY_URL_EVENT_KIND: &str = "git_repository_url";

/// The [`SessionEventKind`] whose `title` names a branch a session ran on, and its key part.
///
/// Claude Code writes one per (session, branch), from the first line stored that names it. While a
/// file's lines are stored in order, the earliest is the branch the session started on and each
/// later one a change; a return to an earlier branch keeps that branch's one row.
pub const GIT_BRANCH_EVENT_KIND: &str = "git_branch";

/// The [`SessionEventKind`]s whose `title` is a name for a Claude Code session, lowest rank first.
/// Grok Build's titles are of the first too. Others, such as `git_branch`, never name the session.
pub const TITLE_EVENT_KINDS: [&str; 3] = ["ai-title", "custom-title", "agent-name"];

/// The explicit Antigravity conversation title. A null value clears a previous title.
pub const ANTIGRAVITY_TITLE_EVENT_KIND: &str = "antigravity.title";

/// The single local Antigravity workspace. A null value clears the previous folder.
pub const ANTIGRAVITY_WORKSPACE_EVENT_KIND: &str = "antigravity.workspace";

/// The id of a Claude Code Workflow run: on the end of the tool call that started it, and on the
/// session of each agent it ran.
pub const CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE: &str = "claude-code.workflow_run_id";

/// When the agent observed an Antigravity summary, in Unix nanoseconds.
/// Orders edits sharing a CLI modification time even when delivery is out of order.
pub const ANTIGRAVITY_OBSERVED_NS_ATTRIBUTE: &str = "antigravity.observed_ns";

/// A `core_session_event` row: one lifecycle event, keyed on its own native ids.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEventRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session.
    pub session_id: SessionId,
    /// The turn, when the record names it.
    pub turn_id: Option<TurnId>,
    /// What happened.
    pub kind: SessionEventKind,
    /// The event's text: the session's title on a title event (Claude Code `ai-title`, a
    /// session name), the branch on a `git_branch` event, the remote on a `git_repository_url`
    /// event, the count on `artifacts_published`, the folder the session moved to on
    /// `relocated`, and the worktree's path on `worktree-state`, where `None` means the session
    /// left its worktree. For Antigravity's title and workspace, `None` clears the value.
    pub title: Option<Box<str>>,
}

impl SessionEventRow {
    /// Whether its `title` is a session's title or a branch, not a folder, a remote or a count.
    pub(super) fn names_title_or_branch(&self) -> bool {
        let kind = self.kind.as_str();
        TITLE_EVENT_KINDS.contains(&kind)
            || [GIT_BRANCH_EVENT_KIND, ANTIGRAVITY_TITLE_EVENT_KIND].contains(&kind)
    }
}

pub(super) const EVENT_COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("turn_id"),
    Column::meta("kind"),
    Column::identity("title"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, id, time};

    pub(crate) fn session_row() -> SessionRow {
        SessionRow {
            header: header(CoreTable::Session, "s-2"),
            native_id: "s-2".parse().expect("valid id"),
            harness: "synthetic".parse().expect("valid kind"),
            entrypoint: Some("cli".parse().expect("valid entrypoint")),
            cwd: Some("/work/repo".parse().expect("valid path")),
            git_branch: Some("fix/parser".into()),
            codex_git_commit: Some("0123abc".into()),
            git_repository_url: Some("https://example.com/org/repo.git".into()),
            parent_session_id: Some(id("s-1")),
            root_session_id: None,
            relation: Some(Relation::Subagent),
            spawned_by: None,
            agent_type: Some("explorer".parse().expect("a valid agent type")),
        }
    }

    #[test]
    fn session_round_trip() {
        assert_round_trip(CoreTable::Session, &session_row());
    }

    pub(crate) fn session_end_row() -> SessionEndRow {
        SessionEndRow {
            header: header(CoreTable::SessionEnd, "s-2"),
            session_id: id("s-2"),
            end_time: time(9),
            status: StepStatus::Cancelled,
            reason: Some("logout".into()),
        }
    }

    #[test]
    fn session_end_round_trip() {
        assert_round_trip(CoreTable::SessionEnd, &session_end_row());
    }

    pub(crate) fn session_billing_row() -> SessionBillingRow {
        SessionBillingRow {
            header: header(CoreTable::Session, "s-2"),
            provider: Some("openai".parse().expect("valid provider")),
            auth_mode: Some("chatgpt".parse().expect("valid mode")),
            claude_code_fast_mode_state: None,
            claude_code_fast_mode_disabled_reason: None,
        }
    }

    #[test]
    fn session_billing_round_trip() {
        assert_round_trip(CoreTable::SessionBilling, &session_billing_row());
    }

    pub(crate) fn session_orchestrator_row() -> SessionOrchestratorRow {
        SessionOrchestratorRow {
            header: header(CoreTable::SessionOrchestrator, "o-1"),
            session_id: id("s-2"),
            orchestrator: "t3code".parse().expect("valid id"),
            entrypoint: "T3 Code".parse().expect("valid entrypoint"),
            thread_title: Some("Fix the parser".into()),
            worktree: Some("/work/repo-wt".parse().expect("valid path")),
            git_branch: Some("fix/parser".into()),
            requested_model: Some("gpt-5.5".parse().expect("valid model")),
            relation: Some(Relation::Delegate),
            delegated_by: Some(id("s-1")),
            archived_at: None,
            deleted_at: None,
            t3code_provider_instance: Some("codex".into()),
            t3code_runtime_mode: Some("full-access".into()),
            t3code_interaction_mode: Some("default".into()),
            t3code_created_by: Some("agent".into()),
            t3code_creation_source: Some("mcp".into()),
            t3code_is_side_chat: false,
            t3code_pinned_at: Some(time(5)),
            t3code_settled_override: None,
            t3code_settled_at: Some(time(9)),
            t3code_snoozed_until: None,
        }
    }

    #[test]
    fn session_orchestrator_round_trip() {
        assert_round_trip(CoreTable::SessionOrchestrator, &session_orchestrator_row());
    }

    #[test]
    fn an_orchestrator_row_belongs_to_its_session_not_its_own_id() {
        // The linking stage and the session facts queue the row's session through this.
        let row = session_orchestrator_row();
        assert_ne!(row.header.event_id, row.session_id.into());
        let session = row.session_id;
        assert_eq!(
            crate::CoreRow::SessionOrchestrator(Box::new(row)).session_id(),
            Some(session)
        );
    }

    pub(crate) fn session_hook_row() -> SessionHookRow {
        SessionHookRow {
            header: header(CoreTable::Session, "s-2"),
            cwd: "/work/repo".parse().expect("valid path"),
        }
    }

    #[test]
    fn session_hook_round_trip() {
        assert_round_trip(CoreTable::SessionHook, &session_hook_row());
    }

    pub(crate) fn session_event_row() -> SessionEventRow {
        SessionEventRow {
            header: header(CoreTable::SessionEvent, "e-1"),
            session_id: id("s-2"),
            turn_id: None,
            kind: "title".parse().expect("valid kind"),
            title: Some("Fix the parser".into()),
        }
    }

    #[test]
    fn session_event_round_trip() {
        assert_round_trip(CoreTable::SessionEvent, &session_event_row());
    }
}
