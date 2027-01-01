//! The connector against synthetic T3 Code state databases built from T3 Code's own schema
//! (`tests/fixtures/state-schema.sql`): the source's reads, the normalizer's rows and the
//! delegation links of a small thread tree. The fixture pins T3 Code's tables and columns, and
//! the payloads written here use T3 Code's keys; a read fails when a table, a column or a key T3
//! Code's schema requires is missing.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use proptest::prelude::*;
use rusqlite::{Connection, params};
use scry_pipeline::test_util::{check_fields, check_inventories, outcome, rows};
use scry_pipeline::{
    AgentCursor, Captured, Connector, DatabaseCursor, LinkInput, Normalizer, Position, RawLog,
    RawRecord, RawSignal, RecordOutcome, Roots, SourceCtx,
};
use scry_schema::{
    ARTIFACT_ROLE_ATTRIBUTE, Artifact, CoreRow, EdgeKind, HarnessKind, Link, ModelId, Owner,
    Relation, SessionId, SessionOrchestratorRow, TenantId, Unit,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::source::{StateSource, ThreadPoll, Watermark, read_threads};
use crate::thread::ThreadRecord;
use crate::{CONNECTOR_ID, HOME, STATE, STATE_DATABASE, T3Code};

const SCHEMA: &str = include_str!("../tests/fixtures/state-schema.sql");

/// A T3 Code state database in a temporary folder.
struct State {
    _folder: tempfile::TempDir,
    path: PathBuf,
    connection: Connection,
}

impl State {
    fn new() -> Self {
        let folder = tempfile::tempdir().expect("a temporary folder");
        let path = folder.path().join("statev2.sqlite");
        let connection = Connection::open(&path).expect("opens");
        connection.execute_batch(SCHEMA).expect("T3 Code's schema");
        connection
            .pragma_update(None, "journal_mode", "wal")
            .expect("WAL, as T3 Code runs it");
        Self {
            _folder: folder,
            path,
            connection,
        }
    }

    /// Thread `id`, titled `title`, with `payload` merged over a web root's payload.
    fn thread(&self, id: &str, title: &str, payload: Value) {
        let mut thread = json!({
            "id": id,
            "projectId": "project-1",
            "title": title,
            "providerInstanceId": "claudeAgent",
            "modelSelection": {"instanceId": "claudeAgent", "model": "claude-opus-5-5"},
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "branch": "feat/parser",
            "worktreePath": "/work/repo-parser",
            "createdBy": "user",
            "creationSource": "web",
            "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": id},
            "createdAt": "2026-01-02T03:04:00.000Z",
            "updatedAt": "2026-01-02T03:05:00.000Z",
            "archivedAt": null,
            "deletedAt": null,
            "pullRequests": [],
        });
        merge(&mut thread, payload);
        self.connection
            .execute(
                "INSERT OR REPLACE INTO orchestration_v2_projection_threads (thread_id, \
                    project_id, title, default_provider, provider_instance_id, runtime_mode, \
                    interaction_mode, active_provider_thread_id, created_at, updated_at, \
                    archived_at, deleted_at, payload_json) \
                 VALUES (?1, 'project-1', ?2, 'claudeAgent', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    id,
                    thread["title"].as_str(),
                    thread["providerInstanceId"].as_str(),
                    thread["runtimeMode"].as_str(),
                    thread["interactionMode"].as_str(),
                    thread["activeProviderThreadId"].as_str(),
                    thread["createdAt"].as_str(),
                    thread["updatedAt"].as_str(),
                    thread["archivedAt"].as_str(),
                    thread["deletedAt"].as_str(),
                    thread.to_string(),
                ],
            )
            .expect("inserts the thread");
    }

    /// Provider thread `id` of `thread` on `driver`, whose native id is `native`.
    fn provider_thread(&self, id: &str, thread: &str, driver: &str, native: Option<&str>) {
        let payload = json!({
            "id": id,
            "driver": driver,
            "appThreadId": thread,
            "nativeThreadRef": native.map(|native| json!({
                "driver": driver, "nativeId": native, "strength": "strong",
            })),
        });
        self.connection
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_threads (provider_thread_id, \
                    thread_id, provider, status, updated_at, payload_json, driver, \
                    provider_instance_id) \
                 VALUES (?1, ?2, ?3, 'idle', '2026-01-02T03:04:00.000Z', ?4, ?3, ?3)",
                params![id, thread, driver, payload.to_string()],
            )
            .expect("inserts the provider thread");
    }

    /// The subagent row whose child is `child`, a subagent of `parent`.
    fn subagent(&self, child: &str, parent: &str, origin: &str, driver: &str, task: &str) {
        let payload = json!({
            "origin": origin,
            "driver": driver,
            "nativeTaskRef": {"driver": driver, "nativeId": task, "strength": "strong"},
            "prompt": "",
        });
        self.connection
            .execute(
                "INSERT INTO orchestration_v2_projection_subagents (subagent_id, thread_id, \
                    parent_node_id, provider, child_thread_id, origin, status, updated_at, \
                    payload_json, driver) \
                 VALUES (?1, ?2, 'node-1', ?3, ?4, ?5, 'completed', \
                    '2026-01-02T03:04:00.000Z', ?6, ?3)",
                params![
                    format!("subagent-{child}"),
                    parent,
                    driver,
                    child,
                    origin,
                    payload.to_string()
                ],
            )
            .expect("inserts the subagent");
    }

    /// `thread`'s message `id`, sent by `sender`'s agent when given.
    fn message(&self, id: &str, thread: &str, at: &str, sender: Option<&str>) {
        let payload =
            json!({"id": id, "text": "content the source never reads", "senderThreadId": sender});
        self.connection
            .execute(
                "INSERT INTO orchestration_v2_projection_messages (message_id, thread_id, role, \
                    streaming, created_at, updated_at, payload_json) \
                 VALUES (?1, ?2, 'user', 0, ?3, ?3, ?4)",
                params![id, thread, at, payload.to_string()],
            )
            .expect("inserts the message");
    }

    /// An event of `thread`, applied to the thread tables in the same transaction, as T3 Code's
    /// event sink applies it (`EventSink.ts:276-277`); returns its sequence.
    fn event(&self, thread: &str) -> i64 {
        self.connection
            .execute_batch("SAVEPOINT event")
            .expect("begins");
        self.connection
            .execute(
                "INSERT INTO orchestration_events (event_id, aggregate_kind, stream_id, \
                    stream_version, event_type, occurred_at, command_id, causation_event_id, \
                    correlation_id, actor_kind, payload_json, metadata_json, \
                    application_event_version) \
                 VALUES (lower(hex(randomblob(16))), 'thread', ?1, \
                    (SELECT count(*) FROM orchestration_events WHERE stream_id = ?1), \
                    'thread.metadata-updated', '2026-01-02T03:05:00.000Z', NULL, NULL, NULL, \
                    'server', '{}', '{}', 2)",
                [thread],
            )
            .expect("inserts the event");
        let sequence = self.connection.last_insert_rowid();
        self.connection
            .execute(
                "INSERT OR REPLACE INTO orchestration_v2_projection_metadata (projection_name, \
                    schema_version, last_sequence, updated_at) \
                 VALUES ('thread-projections', 1, ?1, '2026-01-02T03:05:00.000Z')",
                [sequence],
            )
            .expect("moves the projection");
        self.connection
            .execute_batch("RELEASE event")
            .expect("commits");
        sequence
    }

    /// Thread `id`'s change to `title` and `payload` and the event that made it, in one
    /// transaction, as T3 Code writes them; returns the event's sequence.
    fn change(&self, id: &str, title: &str, payload: Value) -> i64 {
        self.connection
            .execute_batch("SAVEPOINT change")
            .expect("begins");
        self.thread(id, title, payload);
        let sequence = self.event(id);
        self.connection
            .execute_batch("RELEASE change")
            .expect("commits");
        sequence
    }

    /// The watermark at the event `sequence`.
    fn watermark(&self, sequence: i64) -> Watermark {
        let event_id = self
            .connection
            .query_row(
                "SELECT event_id FROM orchestration_events WHERE sequence = ?1",
                [sequence],
                |row| row.get(0),
            )
            .expect("the event");
        Watermark {
            sequence,
            event_id: Some(event_id),
        }
    }
}

fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                merge(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (base, over) => *base = over,
    }
}

/// Root `root` (Claude Code session `s-root`, active, after Codex thread `t-root`, whose provider
/// thread's id sorts first), a `delegate_task` child `child` on Codex (`t-child`), a root `launched` that `root`'s agent started with `t3_thread_launch` (Claude
/// Code `s-launched`), a Claude Code subagent `helper` of `root` (agent `a-helper`), and an
/// unsupported provider's thread, each with one event in that order.
fn tree() -> State {
    let state = State::new();
    state.thread(
        "root",
        "Fix the parser",
        json!({
            "activeProviderThreadId": "pt-root",
            "pinnedAt": "2026-01-02T03:06:00.000Z",
            "pullRequests": [
                {"host": "github.com", "repository": "org/repo", "number": 7,
                 "url": "https://github.com/org/repo/pull/7", "source": "created",
                 "linkedAt": "2026-01-02T03:07:00.000Z",
                 "snapshot": {"title": "Fix the parser", "state": "open"}},
                {"host": "github.com", "repository": "org/repo", "number": 6,
                 "url": "https://github.com/org/repo/pull/6", "source": "stack-dismissed",
                 "linkedAt": "2026-01-02T03:07:00.000Z", "snapshot": null},
            ],
        }),
    );
    state.provider_thread("pt-root", "root", "claudeAgent", Some("s-root"));
    state.provider_thread("pt-codex-root", "root", "codex", Some("t-root"));
    state.thread(
        "child",
        "Write the tests",
        child("2026-01-02T03:05:00.000Z"),
    );
    state.provider_thread("pt-child", "child", "codex", Some("t-child"));
    state.subagent("child", "root", "app_owned", "codex", "item-1");
    state.thread(
        "launched",
        "Review the branch",
        json!({
            "createdBy": "agent",
            "creationSource": "mcp",
            "settledOverride": "settled",
            "settledAt": "2026-01-02T04:00:00.000Z",
        }),
    );
    state.provider_thread("pt-launched", "launched", "claudeAgent", Some("s-launched"));
    // The first message's id sorts after the later one's, so only its time makes it first.
    state.message("m-1", "launched", "2026-01-02T03:05:00.000Z", None);
    state.message("m-2", "launched", "2026-01-02T03:04:30.000Z", Some("root"));
    state.thread("helper", "Explore the grammar", json!({
        "createdBy": "agent",
        "creationSource": "provider",
        "lineage": {"parentThreadId": "root", "relationshipToParent": "subagent", "rootThreadId": "root"},
    }));
    state.subagent(
        "helper",
        "root",
        "provider_native",
        "claudeAgent",
        "a-helper",
    );
    state.thread(
        "other",
        "Rename the module",
        json!({
            "providerInstanceId": "other",
            "modelSelection": {"instanceId": "other", "model": "grok-4"},
        }),
    );
    state.provider_thread("pt-other", "other", "other", Some("agent-other"));
    for thread in ["root", "child", "launched", "helper", "other"] {
        state.event(thread);
    }
    state
}

/// The payload of `tree()`'s `delegate_task` child as of `updated_at`.
fn child(updated_at: &str) -> Value {
    json!({
        "providerInstanceId": "codex",
        "modelSelection": {"instanceId": "codex", "model": "gpt-5.5"},
        "createdBy": "agent",
        "creationSource": "mcp",
        "lineage": {"parentThreadId": "root", "relationshipToParent": "subagent", "rootThreadId": "root"},
        "updatedAt": updated_at,
    })
}

fn session(kind: &str, native: &str) -> SessionId {
    let kind: HarnessKind = kind.parse().expect("a valid kind");
    SessionId::derive(
        Owner::Harness(&kind),
        &[&native.parse().expect("a valid id")],
    )
}

/// `record` as the agent sends it and the store reads it back.
fn raw(record: &ThreadRecord, offset: u64) -> RawRecord {
    RawRecord {
        block: 1,
        offset,
        tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
        stream: STATE.parse().expect("a valid stream"),
        resource: BTreeMap::new(),
        host: None,
        harness_version: None,
        signal: RawSignal::Log(RawLog {
            timestamp: DateTime::UNIX_EPOCH,
            event_name: String::new(),
            body: serde_json::to_string(record).expect("serializes"),
            attributes: BTreeMap::new(),
            trace_id: None,
            span_id: None,
        }),
    }
}

fn normalizers() -> Vec<Box<dyn Normalizer>> {
    T3Code.normalizers()
}

/// The threads a read of `path` after `after` finds.
fn poll(path: &Path, after: Option<&Watermark>) -> ThreadPoll {
    read_threads(path, after, &CancellationToken::new())
        .expect("reads")
        .expect("not cancelled")
}

fn records(path: &Path, after: Option<&Watermark>) -> Vec<RawRecord> {
    let read = poll(path, after);
    read.records
        .iter()
        .zip(0..)
        .map(|(record, offset)| raw(record, offset))
        .collect()
}

/// The orchestrator rows `records` map to, by session.
fn facets(records: &[RawRecord]) -> BTreeMap<SessionId, SessionOrchestratorRow> {
    records
        .iter()
        .flat_map(|record| rows(&normalizers(), record))
        .filter_map(|row| match row {
            CoreRow::SessionOrchestrator(row) => Some((row.session_id, *row)),
            _ => None,
        })
        .collect()
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("a valid time")
}

#[test]
fn the_state_stream_is_owned_by_the_connector() {
    assert!(T3Code.id().writes(&STATE.parse().expect("a valid stream")));
}

#[test]
fn only_scrys_own_variable_moves_t3_codes_home() {
    let worktree = PathBuf::from("/work/repo/.context/roots");
    // T3 Code exports `T3CODE_HOME` into every terminal and agent it starts.
    let ambient = Roots::new(
        PathBuf::from("/srv/person"),
        |name| (name == "T3CODE_HOME").then(|| "/srv/person/.t3".into()),
        Some(worktree.clone()),
    );
    assert_eq!(
        ambient.resolve(&CONNECTOR_ID, &HOME),
        worktree.join("t3code")
    );
    let chosen = Roots::new(
        PathBuf::from("/srv/person"),
        |name| (name == "SCRY_T3CODE_DIR").then(|| "/srv/t3".into()),
        Some(worktree),
    );
    assert_eq!(
        chosen.resolve(&CONNECTOR_ID, &HOME),
        PathBuf::from("/srv/t3")
    );
}

#[test]
fn antigravity_provider_threads_join_by_conversation_id() {
    let state = tree();
    state.provider_thread("pt-agy", "root", "antigravity", Some("conversation"));
    let facets = facets(&records(&state.path, None));
    let facet = &facets[&session("antigravity", "conversation")];
    assert_eq!(facet.thread_title.as_deref(), Some("Fix the parser"));
}

#[test]
fn cursor_and_grok_join_grok_build_by_native_id_independently_of_the_requested_model() {
    let state = State::new();
    for (driver, native) in [("cursor", "agent-parser"), ("grok", "session-review")] {
        state.thread(
            driver,
            "Check the parser",
            json!({
                "providerInstanceId": driver,
                "modelSelection": {"instanceId": driver, "model": "gpt-5.5"},
            }),
        );
        state.provider_thread(driver, driver, driver, Some(native));
        state.event(driver);
    }
    let facets = facets(&records(&state.path, None));
    let cursor = &facets[&session("grok-build", "agent-parser")];
    assert_eq!(cursor.t3code_provider_instance.as_deref(), Some("cursor"));
    assert_eq!(
        cursor.requested_model.as_ref().map(ModelId::as_str),
        Some("gpt-5.5")
    );
    let grok = &facets[&session("grok-build", "session-review")];
    assert_eq!(grok.t3code_provider_instance.as_deref(), Some("grok"));
}

#[test]
fn a_thread_tree_maps_every_captured_session_and_who_delegated_it() {
    let state = tree();
    let records = records(&state.path, None);
    check_inventories(&normalizers());
    check_fields(&normalizers(), &records);
    let facets = facets(&records);

    let (root, codex_root, child, launched, helper) = (
        session("claude-code", "s-root"),
        session("codex", "t-root"),
        session("codex", "t-child"),
        session("claude-code", "s-launched"),
        session("claude-code", "a-helper"),
    );
    assert_eq!(
        facets.keys().copied().collect::<Vec<_>>(),
        {
            let mut sessions = vec![root, codex_root, child, launched, helper];
            sessions.sort();
            sessions
        },
        "only threads on supported drivers name captured sessions"
    );

    let facet = &facets[&root];
    assert_eq!(facet.header.normalizer_version, 4);
    assert_eq!(facet.thread_title.as_deref(), Some("Fix the parser"));
    assert_eq!(facet.entrypoint.as_str(), "T3 Code");
    assert_eq!(facet.orchestrator.as_str(), "t3code");
    assert_eq!(facet.git_branch.as_deref(), Some("feat/parser"));
    assert_eq!(
        facet.worktree.as_ref().map(scry_schema::HostPath::as_str),
        Some("/work/repo-parser")
    );
    assert_eq!(
        facet.requested_model.as_ref().map(ModelId::as_str),
        Some("claude-opus-5-5")
    );
    assert_eq!(facet.t3code_creation_source.as_deref(), Some("web"));
    assert_eq!(facet.t3code_pinned_at, Some(at("2026-01-02T03:06:00Z")));
    assert_eq!(facet.header.ts, at("2026-01-02T03:05:00Z"));
    assert_eq!((facet.relation, facet.delegated_by), (None, None));

    assert_eq!(
        (facets[&child].relation, facets[&child].delegated_by),
        (Some(Relation::Delegate), Some(root)),
        "a delegate_task child sits below its lineage parent"
    );
    assert_eq!(
        facets[&child].requested_model.as_ref().map(ModelId::as_str),
        Some("gpt-5.5")
    );
    assert_eq!(
        (facets[&launched].relation, facets[&launched].delegated_by),
        (Some(Relation::Delegate), Some(root)),
        "a launched root sits below the thread that sent its first message"
    );
    assert_eq!(
        facets[&launched].t3code_settled_override.as_deref(),
        Some("settled")
    );
    assert_eq!(
        (facets[&helper].relation, facets[&helper].delegated_by),
        (Some(Relation::Subagent), None),
        "a harness subagent keeps its harness's own parent"
    );
}

#[test]
fn each_thread_setting_lands_in_its_own_column() {
    let state = tree();
    // `launched` with every setting set, each to a value no other setting holds.
    state.change(
        "launched",
        "Review the branch",
        json!({
            "runtimeMode": "approval-required",
            "interactionMode": "plan",
            "createdBy": "agent",
            "creationSource": "mcp",
            "lineage": {"parentThreadId": null, "relationshipToParent": null,
                        "rootThreadId": "launched", "sideChat": true},
            "pinnedAt": "2026-01-02T04:05:00.000Z",
            "settledOverride": "settled",
            "settledAt": "2026-01-02T04:00:00.000Z",
            "snoozedUntil": "2026-01-02T05:00:00.000Z",
            "archivedAt": "2026-01-02T04:10:00.000Z",
            "deletedAt": "2026-01-02T04:20:00.000Z",
        }),
    );
    // A fork a person made of `root` in the web app.
    state.thread(
        "fork",
        "Try another parser",
        json!({
            "lineage": {"parentThreadId": "root", "relationshipToParent": "fork",
                        "rootThreadId": "root"},
        }),
    );
    state.provider_thread("pt-fork", "fork", "claudeAgent", Some("s-fork"));
    state.event("fork");
    let mut facets = facets(&records(&state.path, None));

    let launched = facets
        .remove(&session("claude-code", "s-launched"))
        .expect("the launched thread's row");
    assert_eq!(
        launched,
        SessionOrchestratorRow {
            header: launched.header.clone(),
            session_id: session("claude-code", "s-launched"),
            orchestrator: "t3code".parse().expect("a valid id"),
            entrypoint: "T3 Code".parse().expect("a valid entrypoint"),
            thread_title: Some("Review the branch".into()),
            worktree: Some("/work/repo-parser".parse().expect("a valid path")),
            git_branch: Some("feat/parser".into()),
            requested_model: Some("claude-opus-5-5".parse().expect("a valid model")),
            relation: Some(Relation::Delegate),
            delegated_by: Some(session("claude-code", "s-root")),
            archived_at: Some(at("2026-01-02T04:10:00Z")),
            deleted_at: Some(at("2026-01-02T04:20:00Z")),
            t3code_provider_instance: Some("claudeAgent".into()),
            t3code_runtime_mode: Some("approval-required".into()),
            t3code_interaction_mode: Some("plan".into()),
            t3code_created_by: Some("agent".into()),
            t3code_creation_source: Some("mcp".into()),
            t3code_is_side_chat: true,
            t3code_pinned_at: Some(at("2026-01-02T04:05:00Z")),
            t3code_settled_override: Some("settled".into()),
            t3code_settled_at: Some(at("2026-01-02T04:00:00Z")),
            t3code_snoozed_until: Some(at("2026-01-02T05:00:00Z")),
        }
    );
    let fork = &facets[&session("claude-code", "s-fork")];
    assert_eq!(
        (fork.relation, fork.delegated_by),
        (Some(Relation::Fork), None),
        "a fork keeps only its relation; the harness records its own"
    );
}

#[test]
fn the_linker_links_each_delegated_session_to_its_delegator() {
    let records = records(&tree().path, None);
    let linker = &T3Code.linkers()[0];
    let links = |session: SessionId| {
        let rows: Vec<CoreRow> = records
            .iter()
            .flat_map(|record| rows(&normalizers(), record))
            .filter(|row| {
                matches!(row, CoreRow::SessionOrchestrator(_)) && row.session_id() == Some(session)
            })
            .collect();
        linker.link(&LinkInput {
            unit: Unit::Session(session),
            rows: &rows,
            related: &[],
            raw: scry_pipeline::RawLines::Read(&[]),
        })
    };
    let root = session("claude-code", "s-root");
    for delegated in [
        session("codex", "t-child"),
        session("claude-code", "s-launched"),
    ] {
        assert_eq!(
            links(delegated),
            [Link::Edge {
                kind: EdgeKind::Delegate,
                child: delegated.into(),
                parent: root.into(),
            }]
        );
    }
    assert_eq!(links(root), []);
    assert_eq!(links(session("claude-code", "a-helper")), []);
}

#[test]
fn the_linker_follows_each_sessions_newest_row_by_time_then_raw_position() {
    let child = session("codex", "t-child");
    let mut delegated = facets(&records(&tree().path, None))
        .remove(&child)
        .expect("the child's row");
    delegated.header.raw_ref.offset = 5;
    let undelegated = |ts: &str, offset: u64| {
        let mut row = delegated.clone();
        row.delegated_by = None;
        row.header.ts = at(ts);
        row.header.raw_ref.offset = offset;
        row
    };
    let (before, after, read_before, read_after) = (
        undelegated("2026-01-02T03:00:00Z", 9),
        undelegated("2026-01-02T03:10:00Z", 1),
        undelegated("2026-01-02T03:05:00Z", 4),
        undelegated("2026-01-02T03:05:00Z", 6),
    );
    let edge = [Link::Edge {
        kind: EdgeKind::Delegate,
        child: child.into(),
        parent: session("claude-code", "s-root").into(),
    }];
    // (rows in input order, whether the newest names the delegator)
    let cases = [
        (vec![&before, &delegated], true),
        (vec![&delegated, &before], true),
        (vec![&after, &delegated], false),
        (vec![&delegated, &after], false),
        (vec![&read_before, &delegated], true),
        (vec![&delegated, &read_after], false),
    ];
    let linker = &T3Code.linkers()[0];
    for (index, (rows, is_delegated)) in cases.into_iter().enumerate() {
        let rows: Vec<CoreRow> = rows
            .into_iter()
            .map(|row| CoreRow::SessionOrchestrator(Box::new(row.clone())))
            .collect();
        let links = linker.link(&LinkInput {
            unit: Unit::Session(child),
            rows: &rows,
            related: &[],
            raw: scry_pipeline::RawLines::Read(&[]),
        });
        let expected: &[Link] = if is_delegated { &edge } else { &[] };
        assert_eq!(links, expected, "case {index}");
    }
}

#[test]
fn a_linked_pull_request_is_an_artifact_of_each_session_unless_dismissed() {
    let records = records(&tree().path, None);
    let artifacts: Vec<_> = records
        .iter()
        .flat_map(|record| rows(&normalizers(), record))
        .filter_map(|row| match row {
            CoreRow::Artifact(row) => Some(*row),
            _ => None,
        })
        .collect();
    let [first, second] = artifacts.as_slice() else {
        panic!("one artifact per session of the thread: {artifacts:?}");
    };
    assert_eq!(
        [first.session_id, second.session_id],
        [session("codex", "t-root"), session("claude-code", "s-root")]
    );
    assert_ne!(first.header.event_id, second.header.event_id);
    for artifact in [first, second] {
        assert_eq!(artifact.url.as_ref(), "https://github.com/org/repo/pull/7");
        assert_eq!(
            artifact.artifact,
            Artifact::PullRequest {
                repository: "org/repo".into(),
                number: 7
            }
        );
        assert_eq!(artifact.title.as_deref(), Some("Fix the parser"));
        assert_eq!(artifact.header.ts, at("2026-01-02T03:07:00Z"));
    }
}

#[test]
fn each_state_of_a_linked_pull_request_is_a_row_of_its_own() {
    let linked = poll(&tree().path, None)
        .records
        .into_iter()
        .find(|record| record.thread.id.as_ref() == "root")
        .expect("the root thread is read");
    let artifact_ids = |record: &ThreadRecord| -> Vec<_> {
        rows(&normalizers(), &raw(record, 0))
            .into_iter()
            .filter_map(|row| match row {
                CoreRow::Artifact(row) => Some(row.header.event_id),
                _ => None,
            })
            .collect()
    };
    // T3 Code links it with no snapshot and syncs the title a few events later; the title is
    // then renamed on the host and back. Every state carries the link's `linkedAt`, so only a
    // row per state lets readers take the newest title by raw position.
    let state = |events: i64, title: Option<&str>| {
        let mut state = linked.clone();
        state.sequence += events;
        state.thread.updated_at = format!("2026-01-02T03:{:02}:00.000Z", 10 + events).into();
        state.pull_requests[0].title = title.map(Into::into);
        state
    };
    let states = [
        state(0, None),
        state(3, Some("Fix the parser")),
        state(5, Some("WIP: Fix the parser")),
        state(7, Some("Fix the parser")),
    ];
    let ids: Vec<Vec<_>> = states.iter().map(artifact_ids).collect();
    for (index, state_ids) in ids.iter().enumerate() {
        assert_eq!(state_ids.len(), 2, "one per session: {state_ids:?}");
        for (other, other_ids) in ids.iter().enumerate().skip(index + 1) {
            assert!(
                state_ids.iter().all(|id| !other_ids.contains(id)),
                "states {index} and {other} share a row"
            );
        }
    }
    assert_eq!(
        artifact_ids(&states[3]),
        ids[3],
        "a reread of a state is the same row"
    );
}

#[test]
fn a_pull_request_the_thread_created_is_opened_and_any_other_referenced() {
    let roles = |source: &str| -> Vec<String> {
        // The fixture's second link is a dismissed stack member, which writes no row.
        let mut record = ROOT.clone();
        record.pull_requests.truncate(1);
        record.pull_requests[0].source = source.into();
        rows(&normalizers(), &raw(&record, 0))
            .into_iter()
            .filter_map(|row| match row {
                CoreRow::Artifact(row) => {
                    row.header.attributes.get(ARTIFACT_ROLE_ATTRIBUTE).cloned()
                }
                _ => None,
            })
            .collect()
    };
    assert_eq!(roles("created"), ["opened"; 2]);
    for source in ["manual", "agent", "stack"] {
        assert_eq!(roles(source), ["referenced"; 2], "{source}");
    }
}

/// `tree()`'s root thread, read once for the properties below.
static ROOT: LazyLock<ThreadRecord> = LazyLock::new(|| {
    poll(&tree().path, None)
        .records
        .into_iter()
        .find(|record| record.thread.id.as_ref() == "root")
        .expect("the root thread is read")
});

proptest! {
    #[test]
    fn map_never_panics_on_any_body(body in any::<String>()) {
        let mut record = raw(&ROOT, 0);
        if let RawSignal::Log(log) = &mut record.signal {
            log.body = body;
        }
        let _ = outcome(&normalizers(), &record);
    }

    #[test]
    fn map_never_panics_on_any_thread_record(
        text in any::<String>(),
        sequence in any::<i64>(),
        number in any::<i64>(),
        is_side_chat in any::<bool>(),
    ) {
        let mut record = ROOT.clone();
        let text: Box<str> = text.into();
        record.sequence = sequence;
        let thread = &mut record.thread;
        thread.title = text.clone();
        thread.updated_at = text.clone();
        thread.archived_at = Some(text.clone());
        thread.pinned_at = Some(text.clone());
        thread.model = Some(text.clone());
        thread.branch = Some(text.clone());
        thread.worktree_path = Some(text.clone());
        thread.creation_source = Some(text.clone());
        thread.relationship_to_parent = Some(text.clone());
        thread.side_chat = Some(is_side_chat);
        for provider_thread in &mut record.provider_threads {
            provider_thread.driver = text.clone();
            provider_thread.native_id = Some(text.clone());
        }
        for pull_request in &mut record.pull_requests {
            pull_request.url = text.clone();
            pull_request.title = Some(text.clone());
            pull_request.source = text.clone();
            pull_request.linked_at = text.clone();
            pull_request.number = number;
        }
        let _ = outcome(&normalizers(), &raw(&record, 0));
    }
}

#[test]
fn a_thread_with_no_captured_session_is_skipped_and_a_broken_one_is_malformed() {
    let state = tree();
    let read = poll(&state.path, None);
    let unsupported = read
        .records
        .iter()
        .find(|record| record.thread.id.as_ref() == "other")
        .expect("the unsupported provider's thread is read");
    assert!(matches!(
        outcome(&normalizers(), &raw(unsupported, 0)),
        RecordOutcome::Skipped(rule) if rule.name.as_str() == "no_captured_session"
    ));

    let mut broken = unsupported.clone();
    broken.provider_threads[0].driver = "claudeAgent".into();
    broken.thread.updated_at = "yesterday".into();
    assert_eq!(
        outcome(&normalizers(), &raw(&broken, 0)),
        RecordOutcome::Malformed
    );
}

#[test]
fn t3_codes_placeholder_title_is_no_title() {
    let state = tree();
    state.change(
        "root",
        "New thread",
        json!({"activeProviderThreadId": "pt-root"}),
    );
    let root = session("claude-code", "s-root");
    assert_eq!(
        facets(&records(&state.path, None))[&root].thread_title,
        None
    );
}

#[test]
fn a_model_that_is_no_model_name_leaves_the_requested_model_null() {
    let mut record = poll(&tree().path, None)
        .records
        .into_iter()
        .find(|record| record.thread.id.as_ref() == "root")
        .expect("the root thread is read");
    record.thread.model = Some("".into());
    let root = session("claude-code", "s-root");
    assert_eq!(facets(&[raw(&record, 0)])[&root].requested_model, None);
}

#[test]
fn each_state_of_a_thread_is_its_own_row_and_a_reread_is_the_same_row() {
    let state = tree();
    let first = records(&state.path, None);
    let renamed = state.change(
        "root",
        "Fix the parser's errors",
        json!({
            "activeProviderThreadId": "pt-root",
            "updatedAt": "2026-01-02T05:00:00.000Z",
        }),
    );
    let watermark = state.watermark(renamed - 1);
    let later = records(&state.path, Some(&watermark));
    assert_eq!(later.len(), 1, "only the thread with a newer event is read");

    let root = session("claude-code", "s-root");
    let (before, after) = (&facets(&first)[&root], &facets(&later)[&root]);
    assert_ne!(before.header.event_id, after.header.event_id);
    assert_eq!(
        after.thread_title.as_deref(),
        Some("Fix the parser's errors")
    );
    assert_eq!(after.header.ts, at("2026-01-02T05:00:00Z"));

    let reread = records(&state.path, Some(&watermark));
    assert_eq!(
        facets(&reread)[&root].header.event_id,
        after.header.event_id
    );
}

#[test]
fn a_read_waits_for_the_thread_tables_and_reads_no_event_they_have_not_applied() {
    let state = tree();
    let read = poll(&state.path, None);
    assert_eq!(read.watermark, state.watermark(5));
    assert_eq!(
        read.records
            .iter()
            .map(|record| record.sequence)
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5],
        "in watermark order"
    );
    // An event the thread tables haven't applied yet stays for a later read.
    state.event("child");
    state
        .connection
        .execute(
            "UPDATE orchestration_v2_projection_metadata SET last_sequence = 5",
            [],
        )
        .expect("holds the projection back");
    let read = poll(&state.path, Some(&state.watermark(5)));
    assert_eq!(
        (read.records.len(), read.watermark),
        (0, state.watermark(5))
    );
}

#[test]
fn a_log_that_restarted_is_read_from_the_start() {
    let read_before = poll(&tree().path, None);
    let state = tree();
    // (a watermark read before, the threads T3 Code wrote events of since, the threads read,
    // whether the read is a full one)
    let cases = [
        // The same log: only threads with newer events.
        (state.watermark(5), vec!["child"], 1, false),
        // A restored backup whose log ends at 5, below the watermark 9 already read.
        (
            Watermark {
                sequence: 9,
                event_id: Some("event-of-the-abandoned-log".into()),
            },
            vec![],
            5,
            true,
        ),
        // A recreated file whose log has climbed past the watermark of the one read before.
        (read_before.watermark, vec!["child", "root"], 5, true),
    ];
    for (index, (after, events, threads, is_full_read)) in cases.into_iter().enumerate() {
        for thread in events {
            state.event(thread);
        }
        let read = poll(&state.path, Some(&after));
        assert_eq!(
            (read.records.len(), read.is_full_read),
            (threads, is_full_read),
            "case {index}"
        );
        assert_eq!(
            read.watermark,
            state.watermark(read.watermark.sequence),
            "case {index}"
        );
        // The next poll reads after the watermark it returned, which names this log's event.
        let next = poll(&state.path, Some(&read.watermark));
        assert_eq!(
            (next.records.len(), next.is_full_read),
            (0, false),
            "case {index}"
        );
    }
}

#[test]
fn a_watermark_whose_event_compaction_deleted_is_read_after() {
    let state = tree();
    let after = state.watermark(5);
    // T3 Code's compaction deletes a superseded event; the log never reuses its sequence.
    state
        .connection
        .execute("DELETE FROM orchestration_events WHERE sequence = 5", [])
        .expect("deletes the event");
    state.event("child");
    let read = poll(&state.path, Some(&after));
    assert_eq!((read.records.len(), read.is_full_read), (1, false));
}

#[test]
fn a_cancelled_read_stops_before_its_next_chunk() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let read = read_threads(&tree().path, None, &cancel).expect("reads");
    assert!(read.is_none(), "{read:?}");
}

#[test]
fn a_reused_sequence_with_another_state_is_a_new_row() {
    let read = poll(&tree().path, None);
    let restored = read
        .records
        .iter()
        .find(|record| record.thread.id.as_ref() == "root")
        .expect("the root thread is read");
    // A restarted log's next event of the thread reuses the sequence an abandoned one had.
    let mut reused = restored.clone();
    reused.thread.title = "Fix the lexer".into();
    reused.thread.updated_at = "2026-01-02T06:00:00.000Z".into();
    let root = session("claude-code", "s-root");
    let (before, after) = (
        &facets(&[raw(restored, 0)])[&root],
        &facets(&[raw(&reused, 1)])[&root],
    );
    assert_ne!(before.header.event_id, after.header.event_id);
}

#[test]
fn a_thread_missing_a_key_t3_codes_schema_requires_fails_the_read() {
    let (threads, provider_threads, subagents) = (
        "orchestration_v2_projection_threads",
        "orchestration_v2_projection_provider_threads",
        "orchestration_v2_projection_subagents",
    );
    // (table, the `thread_id` of the rows whose payload loses the path, the path, the key the
    // read names); a subagent row's `thread_id` is its parent's.
    let cases = [
        (threads, "child", "$.createdBy", "$.createdBy"),
        (threads, "child", "$.creationSource", "$.creationSource"),
        (
            threads,
            "child",
            "$.modelSelection",
            "$.modelSelection.model",
        ),
        (
            threads,
            "child",
            "$.modelSelection.model",
            "$.modelSelection.model",
        ),
        (threads, "child", "$.branch", "$.branch"),
        (threads, "child", "$.worktreePath", "$.worktreePath"),
        (threads, "child", "$.lineage", "$.lineage.parentThreadId"),
        (
            threads,
            "root",
            "$.lineage.relationshipToParent",
            "$.lineage.relationshipToParent",
        ),
        (
            threads,
            "root",
            "$.pullRequests[0].snapshot",
            "$.pullRequests[].snapshot",
        ),
        (
            threads,
            "root",
            "$.pullRequests[0].snapshot.title",
            "$.pullRequests[].snapshot",
        ),
        (
            provider_threads,
            "child",
            "$.nativeThreadRef",
            "$.nativeThreadRef",
        ),
        (
            provider_threads,
            "child",
            "$.nativeThreadRef.nativeId",
            "$.nativeThreadRef",
        ),
        (subagents, "root", "$.nativeTaskRef", "$.nativeTaskRef"),
        (
            subagents,
            "root",
            "$.nativeTaskRef.nativeId",
            "$.nativeTaskRef",
        ),
    ];
    for (table, thread, path, key) in cases {
        let state = tree();
        state
            .connection
            .execute(
                &format!(
                    "UPDATE {table} SET payload_json = json_remove(payload_json, ?1) \
                     WHERE thread_id = ?2"
                ),
                params![path, thread],
            )
            .expect("removes the key");
        let error = read_threads(&state.path, None, &CancellationToken::new())
            .expect_err(&format!("a row of {table} without {path} fails the read"));
        assert!(
            matches!(&error, rusqlite::Error::InvalidColumnType(_, name, _) if name == key),
            "{table} {path}: {error:?}"
        );
    }

    // Required keys that hold null read: `tree()`'s roots' lineage parents and a pull request's
    // snapshot, and here a provider thread's native ref and the subagents' tasks' native ids.
    let state = tree();
    state
        .connection
        .execute_batch(
            "UPDATE orchestration_v2_projection_provider_threads \
                 SET payload_json = json_set(payload_json, '$.nativeThreadRef', json('null')) \
                 WHERE thread_id = 'child'; \
             UPDATE orchestration_v2_projection_subagents \
                 SET payload_json = json_set(payload_json, '$.nativeTaskRef.nativeId', json('null'))",
        )
        .expect("sets the keys to null");
    assert_eq!(poll(&state.path, None).records.len(), 5);
}

#[test]
fn a_database_t3_code_has_not_set_up_reads_nothing() {
    // T3 Code mid-setup: a thread row, but no projection metadata declaring what it applied.
    let state = State::new();
    state.thread("root", "Fix the parser", json!({}));
    let read = poll(&state.path, None);
    assert_eq!(
        (read.records, read.watermark),
        (vec![], Watermark::default())
    );
    let five = Watermark {
        sequence: 5,
        event_id: Some("event-5".into()),
    };
    let read = poll(&state.path, Some(&five));
    assert_eq!((read.records, read.watermark), (vec![], five));
}

#[tokio::test]
async fn the_source_emits_each_change_once_and_resumes_after_its_watermark() {
    let state = tree();
    let (sink, mut received) = mpsc::channel(16);
    let cancel = CancellationToken::new();
    let source = StateSource::new(
        state.path.clone(),
        Duration::from_millis(10),
        STATE.parse().expect("a valid stream"),
    );
    let ctx = SourceCtx::new(Box::new([]), sink, cancel.clone());
    let run = tokio::spawn(async move { scry_pipeline::Source::run(&source, ctx).await });

    let mut first = Vec::new();
    for _ in 0..5 {
        first.push(next_record(&mut received, "a thread").await);
    }
    let watermarks: Vec<_> = first.iter().map(watermark).collect();
    let events: Vec<_> = (1..=5).map(|sequence| state.watermark(sequence)).collect();
    assert_eq!(watermarks, events);

    // An event that moves only `updatedAt`, as most of T3 Code's do, emits nothing within many
    // polls; a rename does.
    state.change(
        "child",
        "Write the tests",
        child("2026-01-02T03:06:00.000Z"),
    );
    let quiet = tokio::time::timeout(Duration::from_millis(200), received.recv()).await;
    assert!(quiet.is_err(), "{quiet:?}");
    state.change(
        "child",
        "Write the parser tests",
        child("2026-01-02T03:07:00.000Z"),
    );
    let renamed = next_record(&mut received, "the rename").await;
    let record: ThreadRecord = serde_json::from_slice(&renamed.body).expect("a thread record");
    assert_eq!(record.thread.title.as_ref(), "Write the parser tests");
    // A poll may pair the renamed thread with the event before the rename's, since it reads the
    // thread after the log; the exact sequence is pinned through `read_threads` above.
    assert!(record.sequence > 5, "{}", record.sequence);
    cancel.cancel();
    run.await.expect("joins").expect("stops cleanly");
    assert!(received.try_recv().is_err(), "nothing else changed");
}

fn watermark(captured: &Captured) -> Watermark {
    match &captured.position {
        Position::Database {
            watermark,
            partition: None,
        } => watermark.parse().expect("a watermark"),
        other => panic!("a database position: {other:?}"),
    }
}

/// The watermarks a source started on the state database at `path` with the agent's cursors
/// `resume` emits before it goes quiet.
async fn resumed_watermarks(path: &Path, resume: Box<[AgentCursor]>) -> Vec<Watermark> {
    let (sink, mut received) = mpsc::channel(16);
    let cancel = CancellationToken::new();
    let source = StateSource::new(
        path.to_owned(),
        Duration::from_millis(10),
        STATE.parse().expect("a valid stream"),
    );
    let ctx = SourceCtx::new(resume, sink, cancel.clone());
    let run = tokio::spawn(async move { scry_pipeline::Source::run(&source, ctx).await });
    let first = next_record(&mut received, "a thread").await;
    let mut watermarks = vec![watermark(&first)];
    while let Ok(Some(captured)) =
        tokio::time::timeout(Duration::from_millis(200), received.recv()).await
    {
        watermarks.push(watermark(&captured));
    }
    cancel.cancel();
    run.await.expect("joins").expect("stops cleanly");
    watermarks
}

#[tokio::test]
async fn a_restart_resumes_after_its_own_streams_acknowledged_watermark() {
    let cursor = |stream: &str, watermark: &Watermark| {
        AgentCursor::Database(DatabaseCursor {
            stream: stream.parse().expect("a valid stream"),
            partition: None,
            watermark: watermark.to_string().into(),
        })
    };
    let state = tree();
    let every: Vec<_> = (1..=5).map(|sequence| state.watermark(sequence)).collect();
    assert_eq!(
        resumed_watermarks(&state.path, Box::new([cursor(STATE, &every[2])])).await,
        every[3..]
    );
    assert_eq!(
        resumed_watermarks(
            &state.path,
            Box::new([cursor("synthetic.state", &every[2])])
        )
        .await,
        every,
        "another stream's cursor"
    );
    assert_eq!(
        resumed_watermarks(
            &state.path,
            Box::new([cursor(STATE, &Watermark::default())])
        )
        .await,
        every,
        "watermark 0 is a first start's"
    );
    let recreated = tree();
    assert_eq!(
        resumed_watermarks(&recreated.path, Box::new([cursor(STATE, &every[2])])).await,
        (1..=5)
            .map(|sequence| recreated.watermark(sequence))
            .collect::<Vec<_>>(),
        "a cursor acknowledged on a log T3 Code has since recreated"
    );
}

/// The next record the source emits, failing the test when none comes within 10 s.
async fn next_record(received: &mut mpsc::Receiver<Captured>, what: &str) -> Captured {
    tokio::time::timeout(Duration::from_secs(10), received.recv())
        .await
        .unwrap_or_else(|_| panic!("{what} within 10 s"))
        .unwrap_or_else(|| panic!("{what} before the source stopped"))
}

/// The lines `log` holds of a failed read, once `is_logged` holds for them; fails the test when
/// that takes over 10 s.
async fn failed_reads(log: &Path, is_logged: impl Fn(&[String]) -> bool + Send) -> Vec<String> {
    let wait = async move {
        loop {
            let lines: Vec<String> = std::fs::read_to_string(log)
                .expect("reads the log")
                .lines()
                .filter(|line| line.contains("cannot read T3 Code's state"))
                .map(str::to_owned)
                .collect();
            if is_logged(&lines) {
                return lines;
            }
            // test-wait: poll the fake reader's log until the deadline.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), wait)
        .await
        .expect("the failed reads are logged within 10 s")
}

#[tokio::test]
async fn a_read_failure_warns_once_and_logs_its_repeats_at_debug() {
    let state = tree();
    let log = tempfile::NamedTempFile::new().expect("a log file");
    let _logs = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(std::sync::Mutex::new(log.reopen().expect("reopens")))
            .finish(),
    );
    let (sink, mut received) = mpsc::channel(16);
    let cancel = CancellationToken::new();
    let source = StateSource::new(
        state.path.clone(),
        Duration::from_millis(10),
        STATE.parse().expect("a valid stream"),
    );
    let ctx = SourceCtx::new(Box::new([]), sink, cancel.clone());
    let run = tokio::spawn(async move { scry_pipeline::Source::run(&source, ctx).await });
    for _ in 0..5 {
        next_record(&mut received, "a thread").await;
    }
    let level = |line: &String| {
        ["WARN", "DEBUG"]
            .into_iter()
            .find(|level| line.contains(&format!(" {level} ")))
            .unwrap_or("another level")
    };
    let rename = |from: &str, to: &str| {
        state
            .connection
            .execute_batch(&format!("ALTER TABLE {from} RENAME TO {to}"))
            .expect("renames the table");
    };
    let (events, metadata) = (
        "orchestration_events",
        "orchestration_v2_projection_metadata",
    );

    // A first failure warns, and its repeats log at debug.
    rename(events, "events_gone");
    let lines = failed_reads(log.path(), |lines| lines.len() >= 2).await;
    assert_eq!(
        lines[..2].iter().map(level).collect::<Vec<_>>(),
        ["WARN", "DEBUG"],
        "{lines:#?}"
    );
    assert!(lines[0].contains(events), "{}", lines[0]);

    // Another failure warns again.
    rename(metadata, "metadata_gone");
    let lines = failed_reads(log.path(), |lines| {
        lines.iter().filter(|line| line.contains(metadata)).count() >= 2
    })
    .await;
    let metadata_failures: Vec<_> = lines
        .iter()
        .filter(|line| line.contains(metadata))
        .collect();
    assert_eq!(
        metadata_failures[..2]
            .iter()
            .copied()
            .map(level)
            .collect::<Vec<_>>(),
        ["WARN", "DEBUG"],
        "{lines:#?}"
    );

    // The same failure after a read that succeeded warns again.
    state
        .connection
        .execute_batch(&format!(
            "BEGIN; ALTER TABLE events_gone RENAME TO {events}; \
             ALTER TABLE metadata_gone RENAME TO {metadata}; COMMIT"
        ))
        .expect("restores the tables");
    state.change(
        "child",
        "Write the parser tests",
        child("2026-01-02T03:07:00.000Z"),
    );
    next_record(&mut received, "the rename after the tables came back").await;
    let before = failed_reads(log.path(), |_| true).await.len();
    rename(metadata, "metadata_gone");
    let lines = failed_reads(log.path(), |lines| lines.len() > before).await;
    assert_eq!(level(&lines[before]), "WARN", "{lines:#?}");
    assert!(lines[before].contains(metadata), "{}", lines[before]);

    cancel.cancel();
    run.await.expect("joins").expect("stops cleanly");
}

/// The real-data check: every thread of this machine's T3 Code state, read and normalized as
/// the module does, counted by outcome, driver and relation, or nothing on a machine without T3
/// Code's state. It prints counts, rule names and field paths only, never a title. Run it with
/// `cargo test -p scry-connector-t3code real -- --ignored --nocapture`; it reads T3 Code's state
/// database where the connector finds it. With
/// `SCRY_T3CODE_SESSIONS` set to a file path, it also writes the id of each matched session whose
/// thread has a title there, one per line, to count against the install's titles.
#[test]
#[ignore = "reads this machine's T3 Code state"]
#[expect(
    clippy::print_stdout,
    reason = "the check's report: counts, rule names and field paths only"
)]
#[expect(clippy::disallowed_methods, reason = "the report times the first read")]
fn real_state_counts() {
    let path = Roots::new(
        PathBuf::from(std::env::var_os("HOME").expect("HOME is set")),
        |name| std::env::var_os(name),
        None,
    )
    .resolve(&CONNECTOR_ID, &HOME)
    .join(STATE_DATABASE);
    // A machine without T3 Code, such as CI's, which runs every ignored test, has nothing to check.
    if !path.exists() {
        println!("no T3 Code state database");
        return;
    }
    let started = std::time::Instant::now();
    let read = poll(&path, None);
    println!(
        "read {} threads in {:?}",
        read.records.len(),
        started.elapsed()
    );

    let inventory = Arc::clone(&T3Code.normalizers()[0].inputs()[0].inventory);
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut sessions = std::collections::BTreeSet::new();
    let mut titled = std::collections::BTreeSet::new();
    let mut count = |key: String| *counts.entry(key).or_default() += 1;
    for (record, offset) in read.records.iter().zip(0..) {
        let raw = raw(record, offset);
        let drivers: Vec<&str> = record
            .provider_threads
            .iter()
            .map(|provider| provider.driver.as_ref())
            .chain(
                record
                    .subagent
                    .as_ref()
                    .filter(|_| record.provider_threads.is_empty())
                    .map(|subagent| subagent.driver.as_ref()),
            )
            .collect();
        let outcome = match outcome(&normalizers(), &raw) {
            RecordOutcome::Mapped => "mapped".to_owned(),
            RecordOutcome::Skipped(rule) => format!("skipped {}", rule.name.as_str()),
            other => format!("{other:?}"),
        };
        count(format!("threads {outcome} by {drivers:?}"));
        for path in scry_pipeline::test_util::undeclared_fields(&inventory, &raw) {
            count(format!("undeclared {path}"));
        }
        for row in rows(&normalizers(), &raw) {
            match row {
                CoreRow::SessionOrchestrator(row) => {
                    sessions.insert(row.session_id);
                    if row.thread_title.is_some() {
                        titled.insert(row.session_id);
                    }
                    count(format!(
                        "facets relation {:?} delegated {}",
                        row.relation.map(Relation::as_str),
                        row.delegated_by.is_some()
                    ));
                }
                CoreRow::Artifact(_) => count("artifacts".to_owned()),
                _ => count("other rows".to_owned()),
            }
        }
    }
    for (key, value) in &counts {
        println!("{value:>6}  {key}");
    }
    println!("{:>6}  distinct sessions", sessions.len());
    println!(
        "{:>6}  distinct sessions whose thread has a title",
        titled.len()
    );
    if let Some(out) = std::env::var_os("SCRY_T3CODE_SESSIONS") {
        let ids = titled.iter().fold(String::new(), |mut ids, id| {
            writeln!(ids, "{id}").expect("writes to a string");
            ids
        });
        std::fs::write(out, ids).expect("writes the session ids");
    }
}
