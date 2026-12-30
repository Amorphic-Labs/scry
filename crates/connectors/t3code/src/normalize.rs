//! T3 Code's threads to the facts it alone knows about the sessions it ran: one
//! `core_session_orchestrator` row per session per change to its thread, and a `core_artifact`
//! row per session per change per pull request linked to the thread.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use chrono::{DateTime, Utc};
use scry_pipeline::{
    Field, KindDeclaration, MapOutcome, MappedRows, Normalizer, RawInput, RawSignal, RowContext,
    RuleName, SkipRule, SkippedRecord, StreamInventory,
};
use scry_schema::{
    ARTIFACT_ROLE_ATTRIBUTE, Artifact, ArtifactRole, ArtifactRow, CoreRow, CoreTable, Entrypoint,
    EventId, HarnessKind, NativeId, NormalizerId, Owner, RawTable, Relation, SessionId,
    SessionOrchestratorRow,
};

use crate::thread::{ProviderThread, RelatedThread, ThreadRecord};
use crate::{CONNECTOR_ID, STATE};

/// The normalizer's id.
const NORMALIZER_ID: &str = "t3code.threads";

/// The one kind of record on `t3code.state`.
const THREAD_KIND: &str = "thread";

/// The entrypoint T3 Code's sessions get, as T3 Code names itself to Codex.
const ENTRYPOINT: &str = "T3 Code";

/// A thread that ran on no harness scry captures, or hasn't started its harness thread yet.
const NO_CAPTURED_SESSION: SkipRule = SkipRule {
    name: RuleName::new("no_captured_session"),
    source: "t3code packages/contracts/src/orchestrationV2.ts:1081 (nativeThreadRef is null until \
             the provider starts) and :895 (a thread's driver may be any provider) \
             @ v0.1.7-nightly.20261103.4138",
    record: SkippedRecord::NothingToWrite,
};

/// The title T3 Code gives a thread until its generator names it, and keeps when the generator
/// fails or returns it (`ThreadTitleRegenerationService.ts:173` @ v0.1.7-nightly.20261103.4138):
/// no title at all.
const PLACEHOLDER_TITLE: &str = "New thread";

/// The pull request link source T3 Code writes for a stack member a person dismissed, which it
/// keeps only so a sync doesn't add it back (`threadPullRequest.ts:27`).
const DISMISSED: &str = "stack-dismissed";

/// The pull request link source T3 Code writes for a pull request the thread created; every
/// other source (`manual`, `agent`, `stack`) links one the thread only referenced.
const CREATED: &str = "created";

/// Why a field holding one of T3 Code's own ids is dropped.
const RANDOM_ID_REASON: &str = "T3 Code's own random id; the sessions the thread ran key its rows";

/// The fields of a thread record, as the source writes them.
const FIELDS: &[Field] = &[
    Field::column("sequence", "core_session_orchestrator.event_id"),
    Field::dropped("thread.id", RANDOM_ID_REASON),
    Field::column("thread.title", "core_session_orchestrator.thread_title"),
    Field::column(
        "thread.provider_instance_id",
        "core_session_orchestrator.t3code_provider_instance",
    ),
    Field::column(
        "thread.runtime_mode",
        "core_session_orchestrator.t3code_runtime_mode",
    ),
    Field::column(
        "thread.interaction_mode",
        "core_session_orchestrator.t3code_interaction_mode",
    ),
    Field::dropped(
        "thread.created_at",
        "the session's own rows start it; the thread's creation precedes its harness thread",
    ),
    Field::column("thread.updated_at", "core_session_orchestrator.ts"),
    Field::column(
        "thread.archived_at",
        "core_session_orchestrator.archived_at",
    ),
    Field::column("thread.deleted_at", "core_session_orchestrator.deleted_at"),
    Field::column(
        "thread.created_by",
        "core_session_orchestrator.t3code_created_by",
    ),
    Field::column(
        "thread.creation_source",
        "core_session_orchestrator.t3code_creation_source",
    ),
    Field::column("thread.model", "core_session_orchestrator.requested_model"),
    Field::column("thread.branch", "core_session_orchestrator.git_branch"),
    Field::column("thread.worktree_path", "core_session_orchestrator.worktree"),
    Field::column(
        "thread.parent_thread_id",
        "core_session_orchestrator.delegated_by",
    ),
    Field::column(
        "thread.relationship_to_parent",
        "core_session_orchestrator.relation",
    ),
    Field::dropped(
        "thread.root_thread_id",
        "the session tree's root comes from the sessions' own parents and delegate links",
    ),
    Field::column(
        "thread.side_chat",
        "core_session_orchestrator.t3code_is_side_chat",
    ),
    Field::column(
        "thread.pinned_at",
        "core_session_orchestrator.t3code_pinned_at",
    ),
    Field::column(
        "thread.settled_override",
        "core_session_orchestrator.t3code_settled_override",
    ),
    Field::column(
        "thread.settled_at",
        "core_session_orchestrator.t3code_settled_at",
    ),
    Field::column(
        "thread.snoozed_until",
        "core_session_orchestrator.t3code_snoozed_until",
    ),
    // Each list's elements are declared below it; the list itself, empty or not, keys the rows.
    Field::column("provider_threads", "core_session_orchestrator.session_id"),
    Field::dropped("provider_threads[].id", RANDOM_ID_REASON),
    Field::column(
        "provider_threads[].driver",
        "core_session_orchestrator.session_id",
    ),
    Field::column(
        "provider_threads[].native_id",
        "core_session_orchestrator.session_id",
    ),
    Field::column("subagent.origin", "core_session_orchestrator.session_id"),
    Field::column("subagent.driver", "core_session_orchestrator.session_id"),
    Field::column(
        "subagent.native_task_id",
        "core_session_orchestrator.session_id",
    ),
    Field::column("pull_requests", "core_artifact.url"),
    Field::column("pull_requests[].url", "core_artifact.url"),
    Field::column("pull_requests[].repository", "core_artifact.repository"),
    Field::column("pull_requests[].number", "core_artifact.number"),
    Field::column("pull_requests[].title", "core_artifact.title"),
    // As the `artifact.role` attribute; a dismissed stack member writes no row.
    Field::column("pull_requests[].source", "core_artifact.attributes"),
    Field::column("pull_requests[].linked_at", "core_artifact.ts"),
    Field::dropped("parent.id", RANDOM_ID_REASON),
    Field::dropped(
        "parent.active_provider_thread_id",
        "picks the parent's session, which delegated_by holds",
    ),
    Field::column(
        "parent.provider_threads",
        "core_session_orchestrator.delegated_by",
    ),
    Field::dropped("parent.provider_threads[].id", RANDOM_ID_REASON),
    Field::column(
        "parent.provider_threads[].driver",
        "core_session_orchestrator.delegated_by",
    ),
    Field::column(
        "parent.provider_threads[].native_id",
        "core_session_orchestrator.delegated_by",
    ),
    Field::dropped("sender.id", RANDOM_ID_REASON),
    Field::dropped(
        "sender.active_provider_thread_id",
        "picks the sender's session, which delegated_by holds",
    ),
    Field::column(
        "sender.provider_threads",
        "core_session_orchestrator.delegated_by",
    ),
    Field::dropped("sender.provider_threads[].id", RANDOM_ID_REASON),
    Field::column(
        "sender.provider_threads[].driver",
        "core_session_orchestrator.delegated_by",
    ),
    Field::column(
        "sender.provider_threads[].native_id",
        "core_session_orchestrator.delegated_by",
    ),
];

static THREAD_KINDS: LazyLock<Arc<StreamInventory>> = LazyLock::new(|| {
    let id = normalizer_id();
    Arc::new(StreamInventory::new(
        RawTable::Logs,
        STATE.parse().expect("a valid stream"),
        |_| THREAD_KIND.parse().ok(),
        id.clone(),
        [(
            THREAD_KIND.parse().expect("a valid kind"),
            KindDeclaration::read(id, [], FIELDS.into()),
        )],
    ))
});

fn normalizer_id() -> NormalizerId {
    NORMALIZER_ID.parse().expect("a valid normalizer id")
}

/// Maps each thread record to its sessions' orchestrator facets and its pull requests.
pub(crate) struct ThreadNormalizer {
    id: NormalizerId,
    inputs: Box<[RawInput]>,
}

impl ThreadNormalizer {
    pub(crate) fn new() -> Self {
        Self {
            id: normalizer_id(),
            inputs: Box::new([RawInput {
                inventory: Arc::clone(&THREAD_KINDS),
            }]),
        }
    }
}

impl Normalizer for ThreadNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.id
    }

    fn version(&self) -> u32 {
        4
    }

    fn inputs(&self) -> &[RawInput] {
        &self.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let Ok(thread_record) = serde_json::from_str::<ThreadRecord>(&log.body) else {
            return MapOutcome::Malformed;
        };
        let Some(rows) = rows(&record, &thread_record) else {
            return MapOutcome::Malformed;
        };
        MappedRows::new(rows).map_or(MapOutcome::Skipped(NO_CAPTURED_SESSION), MapOutcome::Mapped)
    }
}

/// The rows of `record`'s thread; `None` when a time or name breaks T3 Code's schema.
fn rows(record: &RowContext<'_>, thread_record: &ThreadRecord) -> Option<Vec<CoreRow>> {
    let ThreadRecord {
        sequence,
        thread,
        pull_requests,
        ..
    } = thread_record;
    let ts = time(&thread.updated_at)?;
    let optional_time = |at: &Option<Box<str>>| match at {
        Some(at) => time(at).map(Some),
        None => Some(None),
    };
    let archived_at = optional_time(&thread.archived_at)?;
    let deleted_at = optional_time(&thread.deleted_at)?;
    let pinned_at = optional_time(&thread.pinned_at)?;
    let settled_at = optional_time(&thread.settled_at)?;
    let snoozed_until = optional_time(&thread.snoozed_until)?;
    let worktree = match &thread.worktree_path {
        Some(path) => Some(path.parse().ok()?),
        None => None,
    };

    let (relation, delegated_by) = delegation(thread_record);
    let sessions = sessions(thread_record);

    let orchestrator = Owner::Connector(&CONNECTOR_ID);
    let entrypoint: Entrypoint = ENTRYPOINT.parse().expect("a valid entrypoint");
    // A log T3 Code restarted reuses sequences, so the state's change time keys it too.
    let version: NativeId = sequence
        .to_string()
        .parse()
        .expect("a number is a valid id");
    let changed: NativeId = thread.updated_at.parse().ok()?;
    let mut rows = Vec::new();
    for session in sessions {
        let key: NativeId = session.to_string().parse().expect("an id is a valid key");
        rows.push(CoreRow::SessionOrchestrator(Box::new(
            SessionOrchestratorRow {
                header: record.header(
                    EventId::derive_in(
                        CoreTable::SessionOrchestrator,
                        orchestrator,
                        &[&key, &version, &changed],
                    ),
                    ts,
                    BTreeMap::new(),
                ),
                session_id: session,
                orchestrator: CONNECTOR_ID.clone(),
                entrypoint: entrypoint.clone(),
                thread_title: (thread.title.as_ref() != PLACEHOLDER_TITLE)
                    .then(|| thread.title.clone()),
                worktree: worktree.clone(),
                git_branch: thread.branch.clone(),
                requested_model: thread.model.as_deref().and_then(|model| model.parse().ok()),
                relation,
                delegated_by,
                archived_at,
                deleted_at,
                t3code_provider_instance: thread.provider_instance_id.clone(),
                t3code_runtime_mode: Some(thread.runtime_mode.clone()),
                t3code_interaction_mode: Some(thread.interaction_mode.clone()),
                t3code_created_by: thread.created_by.clone(),
                t3code_creation_source: thread.creation_source.clone(),
                t3code_is_side_chat: thread.side_chat.unwrap_or(false),
                t3code_pinned_at: pinned_at,
                t3code_settled_override: thread.settled_override.clone(),
                t3code_settled_at: settled_at,
                t3code_snoozed_until: snoozed_until,
            },
        )));
        for pull_request in pull_requests {
            if pull_request.source.as_ref() == DISMISSED {
                continue;
            }
            let url: NativeId = pull_request.url.parse().ok()?;
            // Keyed on the thread's state, as the facet row is: every state of a link carries
            // the same `linkedAt`, so each state's title lands as a row of its own, readers take
            // the newest by raw position, and a reread lands on the stored row.
            rows.push(CoreRow::Artifact(Box::new(ArtifactRow {
                header: record.header(
                    EventId::derive_in(
                        CoreTable::Artifact,
                        orchestrator,
                        &[&key, &url, &version, &changed],
                    ),
                    time(&pull_request.linked_at)?,
                    BTreeMap::from([(
                        ARTIFACT_ROLE_ATTRIBUTE.to_owned(),
                        role(&pull_request.source).as_str().to_owned(),
                    )]),
                ),
                session_id: session,
                artifact: Artifact::PullRequest {
                    repository: pull_request.repository.clone(),
                    number: u64::try_from(pull_request.number).ok()?,
                },
                url: pull_request.url.clone(),
                title: pull_request.title.clone(),
            })));
        }
    }
    Some(rows)
}

/// The role of a pull request T3 Code linked with `source`: the thread opened the ones it created.
fn role(source: &str) -> ArtifactRole {
    if source == CREATED {
        ArtifactRole::Opened
    } else {
        ArtifactRole::Referenced
    }
}

/// How the thread relates to the thread above it, and the session that delegated it.
///
/// A harness's subagent sits below its parent in the harness's own records; T3 Code adds only
/// who delegated the threads an agent started through its MCP tools: a `delegate_task` child
/// below its lineage parent, and a launched root below the thread whose agent sent its first
/// message (`create_threads`, `t3_thread_launch`; OrchestratorMcpService.ts:2848,
/// toolkits/project/handlers.ts:239).
fn delegation(thread_record: &ThreadRecord) -> (Option<Relation>, Option<SessionId>) {
    let ThreadRecord {
        thread,
        parent,
        sender,
        ..
    } = thread_record;
    let is_mcp = thread.creation_source.as_deref() == Some("mcp");
    let (relation, delegator) = match thread.relationship_to_parent.as_deref() {
        Some("subagent") if is_mcp => (Some(Relation::Delegate), parent.as_ref()),
        Some("subagent") => (Some(Relation::Subagent), None),
        Some("fork") => (Some(Relation::Fork), None),
        None if is_mcp && sender.is_some() => (Some(Relation::Delegate), sender.as_ref()),
        _ => (None, None),
    };
    (relation, delegator.and_then(active_session))
}

/// The captured sessions the thread ran: its provider threads' and, for a Claude Code subagent,
/// which has no provider thread, its task's. Its task id is the `agentId` its session is keyed on
/// (ClaudeAdapterV2.ts:5936-5940); a Codex task id names an item, and a Codex subagent's own
/// provider thread names its session (CodexAdapterV2.ts:2893-2922).
fn sessions(thread_record: &ThreadRecord) -> Vec<SessionId> {
    let subagent_session = thread_record.subagent.as_ref().and_then(|subagent| {
        let is_claude_code = subagent.origin.as_ref() == "provider_native"
            && harness(&subagent.driver) == Some(HarnessKind::ClaudeCode);
        is_claude_code
            .then(|| {
                session_of(
                    &HarnessKind::ClaudeCode,
                    subagent.native_task_id.as_deref()?,
                )
            })
            .flatten()
    });
    thread_record
        .provider_threads
        .iter()
        .filter_map(provider_session)
        .chain(subagent_session)
        .collect()
}

/// The harness T3 Code's `driver` names; `None` for a driver of no harness scry captures.
fn harness(driver: &str) -> Option<HarnessKind> {
    match driver {
        "claudeAgent" => Some(HarnessKind::ClaudeCode),
        "codex" => Some(HarnessKind::Codex),
        "antigravity" => Some(HarnessKind::Antigravity),
        // T3 Code's cursor driver stores the Grok Build SDK's agent id as its native thread id.
        "cursor" | "grok" => Some(HarnessKind::GrokBuild),
        _ => None,
    }
}

/// The session of `kind`'s harness thread `native_id`.
fn session_of(kind: &HarnessKind, native_id: &str) -> Option<SessionId> {
    Some(SessionId::derive(
        Owner::Harness(kind),
        &[&native_id.parse().ok()?],
    ))
}

fn provider_session(provider_thread: &ProviderThread) -> Option<SessionId> {
    session_of(
        &harness(&provider_thread.driver)?,
        provider_thread.native_id.as_deref()?,
    )
}

/// The session a delegating thread's agent ran in: its active provider thread's, else its only
/// one's.
fn active_session(thread: &RelatedThread) -> Option<SessionId> {
    let active = thread.active_provider_thread_id.as_deref();
    let provider_thread = match thread.provider_threads.as_slice() {
        [only] => only,
        many => many
            .iter()
            .find(|candidate| Some(candidate.id.as_ref()) == active)?,
    };
    provider_session(provider_thread)
}

/// A time as T3 Code writes it, ISO 8601 in UTC.
fn time(at: &str) -> Option<DateTime<Utc>> {
    at.parse().ok()
}
