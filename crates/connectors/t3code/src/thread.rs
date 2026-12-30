//! The record the source writes for one T3 Code thread and the normalizer reads: the thread's
//! allowlisted columns and payload fields, the native ids of the sessions it ran, and the
//! threads that started it. Times and T3 Code's names stay as T3 Code wrote them.

use serde::{Deserialize, Serialize};

/// One T3 Code thread as of `sequence`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ThreadRecord {
    /// The thread's latest event in T3 Code's `orchestration_events` log at the read, or 0 for
    /// a thread with none; the source's watermark.
    pub(crate) sequence: i64,
    /// The `event_id` of the event at `sequence`, `None` at 0. The source's position carries it,
    /// to tell a restarted log from this one; the record it writes leaves it out.
    #[serde(skip)]
    pub(crate) event_id: Option<Box<str>>,
    /// The thread.
    pub(crate) thread: Thread,
    /// Its provider threads: one per harness thread T3 Code ran it on.
    pub(crate) provider_threads: Vec<ProviderThread>,
    /// The subagent row whose child the thread is, when a provider's subagent or another
    /// thread's `delegate_task` started it.
    pub(crate) subagent: Option<Subagent>,
    /// The pull requests linked to it.
    pub(crate) pull_requests: Vec<PullRequest>,
    /// The thread its lineage names as its parent.
    pub(crate) parent: Option<RelatedThread>,
    /// The thread whose agent sent its first message, through T3 Code's MCP tools.
    pub(crate) sender: Option<RelatedThread>,
}

/// A thread's own columns and payload fields (`orchestration_v2_projection_threads`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Thread {
    pub(crate) id: Box<str>,
    pub(crate) title: Box<str>,
    pub(crate) provider_instance_id: Option<Box<str>>,
    pub(crate) runtime_mode: Box<str>,
    pub(crate) interaction_mode: Box<str>,
    pub(crate) created_at: Box<str>,
    pub(crate) updated_at: Box<str>,
    pub(crate) archived_at: Option<Box<str>>,
    pub(crate) deleted_at: Option<Box<str>>,
    pub(crate) created_by: Option<Box<str>>,
    pub(crate) creation_source: Option<Box<str>>,
    pub(crate) model: Option<Box<str>>,
    pub(crate) branch: Option<Box<str>>,
    pub(crate) worktree_path: Option<Box<str>>,
    pub(crate) parent_thread_id: Option<Box<str>>,
    pub(crate) relationship_to_parent: Option<Box<str>>,
    pub(crate) root_thread_id: Option<Box<str>>,
    pub(crate) side_chat: Option<bool>,
    pub(crate) pinned_at: Option<Box<str>>,
    pub(crate) settled_override: Option<Box<str>>,
    pub(crate) settled_at: Option<Box<str>>,
    pub(crate) snoozed_until: Option<Box<str>>,
}

/// One harness thread a T3 Code thread ran on (`orchestration_v2_projection_provider_threads`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProviderThread {
    pub(crate) id: Box<str>,
    /// T3 Code's driver (`claudeAgent`, `codex`, `cursor`).
    pub(crate) driver: Box<str>,
    /// The harness's own thread id: Claude Code's session id, Codex's thread id.
    pub(crate) native_id: Option<Box<str>>,
}

/// The subagent row whose child a thread is (`orchestration_v2_projection_subagents`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Subagent {
    /// `provider_native` for a harness's own subagent, `app_owned` for `delegate_task`'s.
    pub(crate) origin: Box<str>,
    pub(crate) driver: Box<str>,
    /// The harness's id for the task: Claude Code's `agentId`, a Codex item id.
    pub(crate) native_task_id: Option<Box<str>>,
}

/// A pull request linked to a thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PullRequest {
    pub(crate) url: Box<str>,
    pub(crate) repository: Box<str>,
    pub(crate) number: i64,
    pub(crate) title: Option<Box<str>>,
    /// How it was linked (`manual`, `created`, `agent`, `stack`, `stack-dismissed`).
    pub(crate) source: Box<str>,
    pub(crate) linked_at: Box<str>,
}

/// Another thread a thread names, with the harness threads it ran on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RelatedThread {
    pub(crate) id: Box<str>,
    pub(crate) active_provider_thread_id: Option<Box<str>>,
    pub(crate) provider_threads: Vec<ProviderThread>,
}
