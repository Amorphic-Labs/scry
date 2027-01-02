//! Integration tests against the dev ClickHouse and Postgres, run with `just test-int scry-store`.
//! Each test uses this worktree's `_test` databases and its own random tenant and consumer names;
//! tests that change the migration state get databases of their own and drop them at the end.
#![expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, SubsecRound, TimeDelta, TimeZone, Utc};
use scry_query::{CompiledQuery, MetricRow, Param, ParamValue, Statement};
use scry_schema::test_util::sha256_hash as hash;
use scry_schema::{
    CoreRow, CoreTable, CountedIn, EdgeKind, EventId, ExtId, HarnessKind, HostPath, Link, LinkRow,
    LinkerId, LlmCallOtelRow, LlmCallRow, Migration, MigrationSet, NormalizerId, PipelineRangeRow,
    RangeCountKey, RawRef, RawTable, RecordKind, Relation, RowHeader, SessionEndRow, SessionId,
    SessionRow, StepHeader, StepStatus, StreamName, TableRows, TenantId, TokenBuckets, TokenCheck,
    TurnEndRow, TurnId, TurnRow, TurnStarter, Unit,
};
use scry_store::server::monitors::{COLLECTOR_QUEUE_MONITOR_ID, FenceGeneration, MatchRunStatus};
use scry_store::server::pipeline_health::{IngestLag, LagHeads, TableLayer};
use scry_store::server::purge::{
    MatchPlace, PartitionRewrite, PurgeMatch, PurgeReach, PurgeTarget, PurgedTable, RawPlace,
    RawScan, ReaderStep, RecordReader, RecordTextView, ScannedRecord, SecretMatches, SecretPurge,
};
use scry_store::server::replay::{
    BlockRefresh, Bump, IndexedStream, OwnerStart, QueuedStep, ReplayKey, ReplayRun, ReplayScope,
    ReplayStall, ReplayStallKind, ReplayStep, ReplayTrigger, ReplayTriggerKind, RunningNormalizer,
    SessionReplay, SessionReplayState, StartedReplay,
};
use scry_store::server::secrets::SecretsRow;
use scry_store::test_util::{
    DedicatedDatabase, LogLines, OwnQueries, TestStores, add_tenant, begin_one, begin_sessions,
    begin_steps, block_max, clickhouse_config, content_revision, core_statements, drop_databases,
    execute_as_owner, head, head_up_to, header, id_literal, kept_match_sessions, key_conditions,
    lock, lock_idle, match_run, normalizer_id, plan_cursor, postgres_config, query_log, random,
    scan_key, site_tenant, sorts_by_session, store_call_lines_on, store_scan_versions,
    test_database, test_database_for, time_column, wait_for_blocked_advisory_lock,
    wait_for_no_waiting_lock_request,
};
use scry_store::{
    BackfillStart, BlockRange, CheckInstallIdError, ClickHouse, ClickHouseQueryError, CursorKey,
    CursorPass, CursorRow, DatabaseName, DrawSessionsSettlePassError, Enqueue, FileRange,
    FileWindow, IDS_PER_QUERY, InstallId, LockedCursor, LockedLinkerCursor, MigrateError,
    PendingMigration, Plan, PlannedCursor, Postgres, PostgresQueryError, QueueEntry, RawPosition,
    ReadTimes, SessionInputs, SessionRule, SettleRule, SourceTable, StoredInstallId, TableHead,
    core_migrations, migrate_clickhouse, prepare_migrations,
};
use sqlx::Connection;
use uuid::Uuid;

/// A plain connection to `database`, for statements the store has no method for.
async fn pg_connection(database: &str) -> sqlx::PgConnection {
    let config = postgres_config();
    let options = sqlx::postgres::PgConnectOptions::new()
        .host(&config.host)
        .port(config.port)
        .username(&config.user)
        .password(config.password.expose())
        .database(database);
    sqlx::PgConnection::connect_with(&options)
        .await
        .expect("connects")
}

fn random_bytes() -> [u8; 16] {
    random().to_be_bytes()
}

/// A random owner-prefixed name, `test.<prefix><hex>`.
fn random_name<T: std::str::FromStr<Err: std::fmt::Debug>>(prefix: &str) -> T {
    format!("test.{prefix}{:08x}", random() >> 96)
        .parse()
        .expect("a valid name")
}

struct Stores {
    ch: ClickHouse,
    pg: Postgres,
}

/// Both stores on `database`, with Postgres migrated.
async fn connect(database: DatabaseName) -> Stores {
    let ch = ClickHouse::new(&clickhouse_config(), database.clone());
    let pg = Postgres::connect(&postgres_config(), database)
        .await
        .expect("connects");
    pg.migrate().await.expect("Postgres migrates");
    Stores { ch, pg }
}

/// This worktree's test databases, both migrated.
async fn stores() -> Stores {
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated_for(&[core_migrations()]).await;
    Stores {
        ch: clickhouse,
        pg: postgres,
    }
}

/// A plain client, for statements the store has no method for.
fn raw_client(database: Option<&DatabaseName>) -> clickhouse::Client {
    let config = clickhouse_config();
    let client = clickhouse::Client::default()
        .with_url(config.url)
        .with_user(config.user)
        .with_password(config.password.expose());
    match database {
        Some(database) => client.with_database(database.as_str()),
        None => client,
    }
}

fn time(second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, second)
        .single()
        .expect("a valid time")
        + TimeDelta::nanoseconds(123_456_789)
}

fn root_session(tenant: TenantId, id: SessionId, stream: &str) -> SessionRow {
    SessionRow {
        header: header(tenant, id.into(), stream),
        native_id: "s-1".parse().expect("valid id"),
        harness: "synthetic".parse().expect("valid kind"),
        entrypoint: Some("cli".parse().expect("valid entrypoint")),
        cwd: None,
        git_branch: Some("main".into()),
        codex_git_commit: Some("0123abc".into()),
        git_repository_url: Some("https://example.com/org/repo.git".into()),
        parent_session_id: None,
        root_session_id: None,
        relation: None,
        spawned_by: None,
        agent_type: Some("explorer".parse().expect("a valid agent type")),
    }
}

fn root_session_row(tenant: TenantId, id: SessionId, stream: &str) -> CoreRow {
    CoreRow::Session(Box::new(root_session(tenant, id, stream)))
}

/// A session `parent` delegated to.
fn child_session_row(tenant: TenantId, id: SessionId, parent: SessionId, stream: &str) -> CoreRow {
    CoreRow::Session(Box::new(SessionRow {
        parent_session_id: Some(parent),
        relation: Some(Relation::Delegate),
        ..root_session(tenant, id, stream)
    }))
}

fn step(session: SessionId, turn: Option<TurnId>) -> StepHeader {
    StepHeader {
        session_id: session,
        root_session_id: Some(session),
        turn_id: turn,
        parent_event_id: None,
        start_time: time(1),
        end_time: Some(time(4)),
        status: StepStatus::Ok,
        trace_id: Some(
            "0af7651916cd43dd8448eb211c80319c"
                .parse()
                .expect("valid trace id"),
        ),
        span_id: Some("b7ad6b7169203331".parse().expect("valid span id")),
    }
}

fn llm_call(tenant: TenantId, session: SessionId, turn: TurnId, output: u64) -> CoreRow {
    CoreRow::LlmCall(Box::new(LlmCallRow {
        header: header(
            tenant,
            EventId::from_bytes(random_bytes()),
            "synthetic.transcript",
        ),
        step: step(session, Some(turn)),
        request_id: "req-1".parse().expect("valid id"),
        claude_code_api_request_id: Some(EventId::from_bytes(random_bytes())),
        claude_code_agent_id: Some("agent-1".parse().expect("valid id")),
        claude_code_agent_name: Some("Explore".parse().expect("a valid agent type")),
        source_offset: Some(4096),
        requested_model: Some("model-a".parse().expect("valid model")),
        served_model: Some("model-a".parse().expect("valid model")),
        reasoning_effort: Some("high".parse().expect("valid effort")),
        tokens: TokenBuckets {
            input_uncached: Some(10),
            cache_read: Some(20),
            cache_write_5m: None,
            cache_write_1h: Some(0),
            output: Some(output),
        },
        output_reasoning: Some(output / 2),
        service_tier: Some("standard".parse().expect("valid tier")),
        claude_code_inference_geo: None,
        speed: Some(scry_schema::Speed::Fast),
        requested_speed: None,
    }))
}

/// A unit and its rows.
struct UnitRows {
    unit: Unit,
    rows: Vec<CoreRow>,
}

/// One row of every core table, all in one session and turn.
fn every_table(tenant: TenantId) -> UnitRows {
    let session = SessionId::from_bytes(random_bytes());
    let turn = TurnId::from_bytes(random_bytes());
    let rows = vec![
        root_session_row(tenant, session, "synthetic.transcript"),
        CoreRow::SessionEnd(Box::new(SessionEndRow {
            header: header(
                tenant,
                EventId::from_bytes(random_bytes()),
                "synthetic.transcript",
            ),
            session_id: session,
            end_time: time(9),
            status: StepStatus::Cancelled,
            reason: Some("logout".into()),
        })),
        CoreRow::Turn(Box::new(TurnRow {
            header: header(tenant, turn.into(), "synthetic.transcript"),
            step: step(session, None),
            native_id: "t-1".parse().expect("valid id"),
            started_by: Some(TurnStarter::Person),
            codex_model_context_window: Some(258_400),
        })),
        CoreRow::TurnEnd(Box::new(TurnEndRow {
            header: header(
                tenant,
                EventId::from_bytes(random_bytes()),
                "synthetic.transcript",
            ),
            session_id: session,
            turn_id: Some(turn),
            end_time: time(8),
            status: StepStatus::Error,
            claude_code_fast_mode_state: Some(scry_schema::FastModeState::Cooldown),
            codex_ttft_ms: Some(840),
        })),
        llm_call(tenant, session, turn, 7),
        CoreRow::LlmCallOtel(Box::new(LlmCallOtelRow {
            header: header(
                tenant,
                EventId::from_bytes(random_bytes()),
                "synthetic.otel",
            ),
            session_id: session,
            turn_id: Some(turn),
            duration_ms: Some(1500),
            ttft_ms: Some(300),
            http_status: Some(200),
            requested_model: Some("model-a".parse().expect("valid model")),
            reasoning_effort: Some("low".parse().expect("valid effort")),
            output_reasoning: Some(3),
            cost_reported_nano_usd: Some(12_345),
            service_tier: None,
            requested_speed: Some(scry_schema::Speed::Standard),
            account: Some("someone".into()),
            user_email: Some("someone@example.com".into()),
            claude_code_organization_id: Some("organization-1".into()),
            claude_code_user_id: Some("install-1".into()),
            person: Some("person-1".into()),
            claude_code_attribution: scry_schema::ClaudeCodeAttribution {
                skill: Some("review".into()),
                mcp_server: Some("linear".into()),
                mcp_tool: Some("get_issue".into()),
                agent: Some("Explore".parse().expect("a valid agent type")),
                plugin: Some("third-party".into()),
            },
            check: TokenCheck {
                input_uncached: Some(10),
                cache_read: None,
                cache_write_5m: None,
                cache_write_1h: None,
                output: Some(7),
            },
        })),
    ];
    let mut rows = rows;
    rows.extend(other_table_rows(tenant, session, turn));
    UnitRows {
        unit: Unit::Turn { session, turn },
        rows,
    }
}

/// `text` parsed as `T`, for fixture values.
fn parsed<T: std::str::FromStr<Err: std::fmt::Debug>>(text: &str) -> T {
    text.parse().expect("a valid fixture value")
}

/// The largest fingerprint, read as the store reads one, for the rows that carry one.
fn fingerprint() -> scry_schema::ErrorFingerprint {
    serde_json::from_value(serde_json::json!((1_u64 << 53) - 1)).expect("a fingerprint")
}

/// One row of each core table [`every_table`] doesn't fill itself, in `session` and `turn`, in
/// `CoreTable::ALL` order, with every optional column set, so a column whose row struct and DDL
/// disagree fails the round trip.
fn other_table_rows(tenant: TenantId, session: SessionId, turn: TurnId) -> Vec<CoreRow> {
    let fixture = Fixture {
        tenant,
        session,
        turn,
        call: EventId::from_bytes(random_bytes()),
    };
    let mut rows = fixture.call_rows();
    rows.extend(fixture.session_rows());
    rows.extend(fixture.step_rows());
    rows.extend(fixture.stepless_rows());
    rows.extend(fixture.tool_call_facet_rows());
    rows.extend(fixture.claude_code_facet_rows());
    rows.extend(fixture.claude_code_request_rows());
    // The stores read a unit's rows back in table order.
    rows.sort_by_key(CoreRow::table);
    rows
}

/// What every row of [`other_table_rows`] shares.
struct Fixture {
    tenant: TenantId,
    session: SessionId,
    turn: TurnId,
    call: scry_schema::LlmCallId,
}

impl Fixture {
    fn at(&self, stream: &str) -> RowHeader {
        header(self.tenant, EventId::from_bytes(random_bytes()), stream)
    }

    /// Claude Code's span row, hook event run and tool hook time.
    fn claude_code_facet_rows(&self) -> Vec<CoreRow> {
        let Self {
            session,
            turn,
            call,
            ..
        } = *self;
        vec![
            CoreRow::ClaudeCodeSpan(Box::new(scry_schema::ClaudeCodeSpanRow {
                header: self.at("synthetic.otel"),
                session_id: session,
                kind: scry_schema::ClaudeCodeSpanKind::Tool,
                trace_id: parsed("0af7651916cd43dd8448eb211c80319c"),
                span_id: parsed("a1b2c3d4e5f60718"),
                parent_span_id: Some(parsed("00f067aa0c902b17")),
                start_time: time(1),
                end_time: time(2),
                step_event_id: Some(call.into()),
                provider: Some(parsed("anthropic")),
                bash_command_class: Some(parsed("vcs")),
                permission_decision: Some(parsed("accept")),
                decision_source: Some(parsed("config")),
                interaction_sequence: Some(2),
                queued_send_count: Some(1),
                trace_parent_source: Some(parsed("env")),
            })),
            CoreRow::ClaudeCodeHookEventRun(Box::new(scry_schema::ClaudeCodeHookEventRunRow {
                header: self.at("synthetic.otel"),
                session_id: session,
                turn_id: Some(turn),
                event: parsed("PostToolUse"),
                match_query: Some("Bash".into()),
                end_time: time(3),
                duration_ms: Some(518),
                hook_count: Some(5),
                success_count: Some(3),
                blocking_count: Some(1),
                non_blocking_error_count: Some(1),
                cancelled_count: Some(0),
                stdout_chars: Some(40),
                additional_context_chars: Some(12),
                system_message_chars: Some(7),
                initial_user_message_chars: Some(0),
                persisted_output_count: Some(1),
                is_managed_only: Some(false),
                is_safe_mode: Some(true),
            })),
            CoreRow::ClaudeCodeToolHook(Box::new(scry_schema::ClaudeCodeToolHookRow {
                header: self.at("synthetic.hook"),
                session_id: session,
                turn_id: Some(turn),
                tool_call_id: call.into(),
                event: parsed("PreToolUse"),
                fired_at: time(1),
            })),
            CoreRow::CodexToolHook(Box::new(scry_schema::CodexToolHookRow {
                header: self.at("synthetic.hook"),
                session_id: session,
                turn_id: Some(turn),
                tool_call_id: call.into(),
            })),
        ]
    }

    /// Claude Code's request attempt with its request replay record.
    fn claude_code_request_rows(&self) -> Vec<CoreRow> {
        let part = scry_schema::ClaudeCodeRequestPartRow {
            header: self.at("synthetic.transcript"),
            session_id: self.session,
            kind: scry_schema::ClaudeCodeRequestPartKind::Shape,
            hash: hash(3),
        };
        let mut rows = vec![
            CoreRow::ClaudeCodeApiRequest(Box::new(scry_schema::ClaudeCodeApiRequestRow {
                header: self.at("synthetic.transcript"),
                session_id: self.session,
                agent_id: Some(parsed("agent-1")),
                source_offset: 512,
                request_digest: Some(parsed("digest-1")),
                requested_speed: Some(scry_schema::Speed::Fast),
                query_source: Some("repl_main_thread".into()),
                base: Some(scry_schema::RequestBase {
                    attempt: EventId::from_bytes(random_bytes()),
                    keep: std::num::NonZeroU32::new(2).expect("above 0"),
                }),
                tail: Box::new([hash(1), hash(2)]),
                shape_hash: Some(hash(3)),
                withheld: Box::new(["metadata".into()]),
            })),
            CoreRow::ContentClaudeCodeRequests(Box::new(
                scry_schema::ContentClaudeCodeRequestRow {
                    header: self.at("synthetic.transcript"),
                    session_id: self.session,
                    params: r#"{"model":"model-a"}"#.into(),
                    cache_control: r#"[{"path":["system",0],"value":{"type":"ephemeral"}}]"#.into(),
                    secrets: Box::new(["secret-1".into()]),
                },
            )),
        ];
        rows.extend(part.rows(r#"{"tools":[]}"#.into()));
        rows
    }

    /// The harness-named facets of calls, turns and tool calls.
    fn call_rows(&self) -> Vec<CoreRow> {
        let Self {
            session,
            turn,
            call,
            ..
        } = *self;
        let tokens = TokenBuckets {
            input_uncached: Some(1),
            cache_read: Some(2),
            cache_write_5m: Some(3),
            cache_write_1h: Some(4),
            output: Some(5),
        };
        let check = TokenCheck {
            input_uncached: Some(1),
            cache_read: Some(2),
            cache_write_5m: Some(3),
            cache_write_1h: Some(4),
            output: Some(5),
        };
        vec![
            CoreRow::ClaudeCodeLlmCallEnd(Box::new(scry_schema::ClaudeCodeLlmCallEndRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                turn_id: Some(turn),
                stop_reason: "end_turn".into(),
                output: Some(42),
                output_reasoning: Some(21),
            })),
            CoreRow::ClaudeCodeLlmCallIteration(Box::new(
                scry_schema::ClaudeCodeLlmCallIterationRow {
                    header: self.at("synthetic.transcript"),
                    session_id: session,
                    turn_id: Some(turn),
                    parent_event_id: call,
                    iteration: 2,
                    model: Some(parsed("model-b")),
                    tokens,
                },
            )),
            CoreRow::ClaudeCodeModelFallback(Box::new(scry_schema::ClaudeCodeModelFallbackRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                turn_id: Some(turn),
                scope: scry_schema::ModelFallbackScope::Session,
                original_model: Some(parsed("model-a")),
                fallback_model: parsed("model-b"),
            })),
            CoreRow::CodexLlmCallSpan(Box::new(scry_schema::CodexLlmCallSpanRow {
                header: self.at("synthetic.otel"),
                session_id: Some(session),
                turn_id: Some(turn),
                kind: scry_schema::CodexSpanKind::Sampling,
                trace_id: parsed("0af7651916cd43dd8448eb211c80319c"),
                span_id: parsed("b7ad6b7169203331"),
                parent_span_id: Some(parsed("00f067aa0c902b17")),
                start_time: time(1),
                end_time: time(2),
                check,
            })),
            CoreRow::AntigravityGeneration(Box::new(scry_schema::AntigravityGenerationRow {
                header: self.at("antigravity.metadata"),
                session_id: session,
                llm_call_id: call,
                start_time: time(1),
                end_time: time(2),
                ttft_ms: Some(125),
                output_reasoning: Some(2),
                response_model: Some(parsed("gemini-test")),
            })),
            CoreRow::CodexTurnCost(Box::new(scry_schema::CodexTurnCostRow {
                header: self.at("synthetic.otel"),
                session_id: session,
                turn_id: turn,
                cost_reported_nano_usd: 1_234_567,
                speed: Some(scry_schema::Speed::Fast),
            })),
            CoreRow::CodexToolCallItem(Box::new(scry_schema::CodexToolCallItemRow {
                header: self.at("synthetic.rollout"),
                session_id: session,
                turn_id: Some(turn),
                end_time: time(2),
                status: Some(StepStatus::Error),
                exit_code: Some(1),
                duration_ms: Some(1500),
                error_fingerprint: Some(fingerprint()),
                connector_id: Some("connector-1".into()),
                plugin_id: Some("plugin-1".into()),
                app_name: Some("Linear".into()),
                action_name: Some("get".into()),
                link_id: Some("link-1".into()),
                read_only_hint: Some(true),
                spawned_session_id: Some(session),
                result_size_bytes: Some(512),
            })),
        ]
    }

    /// The session facets, events and messages.
    fn session_rows(&self) -> Vec<CoreRow> {
        let Self {
            tenant,
            session,
            turn,
            ..
        } = *self;
        vec![
            CoreRow::SessionBilling(Box::new(scry_schema::SessionBillingRow {
                header: header(tenant, session.into(), "synthetic.transcript"),
                provider: Some(parsed("anthropic")),
                auth_mode: Some(parsed("none")),
                claude_code_fast_mode_state: Some(scry_schema::FastModeState::Cooldown),
                claude_code_fast_mode_disabled_reason: Some("preference".into()),
            })),
            CoreRow::SessionOrchestrator(Box::new(scry_schema::SessionOrchestratorRow {
                header: self.at("synthetic.state"),
                session_id: session,
                orchestrator: parsed("t3code"),
                entrypoint: parsed("T3 Code"),
                thread_title: Some("A thread".into()),
                worktree: Some(parsed("/work/tree")),
                git_branch: Some("feat/x".into()),
                requested_model: Some(parsed("gpt-5.5")),
                relation: Some(scry_schema::Relation::Delegate),
                delegated_by: Some(session),
                archived_at: None,
                deleted_at: Some(time(3)),
                t3code_provider_instance: Some("codex".into()),
                t3code_runtime_mode: Some("full-access".into()),
                t3code_interaction_mode: Some("plan".into()),
                t3code_created_by: Some("agent".into()),
                t3code_creation_source: Some("mcp".into()),
                t3code_is_side_chat: true,
                t3code_pinned_at: Some(time(4)),
                t3code_settled_override: Some("settled".into()),
                t3code_settled_at: None,
                t3code_snoozed_until: Some(time(5)),
            })),
            CoreRow::SessionHook(Box::new(scry_schema::SessionHookRow {
                header: header(tenant, session.into(), "synthetic.hooks"),
                cwd: parsed("/work/tree"),
            })),
            CoreRow::SessionEvent(Box::new(scry_schema::SessionEventRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                turn_id: Some(turn),
                kind: parsed("title"),
                title: Some("A title".into()),
            })),
            CoreRow::Message(Box::new(scry_schema::MessageRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                turn_id: Some(turn),
                native_id: parsed("m-1"),
                parent_event_id: Some(EventId::from_bytes(random_bytes())),
                role: scry_schema::MessageRole::Assistant,
                is_injected: Some(true),
                claude_code_is_sidechain: Some(true),
                claude_code_is_api_error: Some(false),
                claude_code_agent_id: Some(parsed("agent-1")),
                source_offset: Some(512),
                llm_call_id: Some(scry_schema::LlmCallId::from_bytes(random_bytes())),
                withheld: Some(scry_schema::Withheld {
                    by: parsed("otel.log_user_prompt"),
                    length: 18,
                }),
            })),
            CoreRow::ContentMessages(Box::new(scry_schema::ContentMessageRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                blocks: "[]".into(),
                text: "hello there".into(),
                secrets: Box::new(["tok-synthetic-value".into()]),
            })),
        ]
    }

    /// A tool call's end, its OTel facet and its shell stages.
    fn tool_call_facet_rows(&self) -> Vec<CoreRow> {
        let Self { session, turn, .. } = *self;
        vec![
            CoreRow::ToolCallEnd(Box::new(scry_schema::ToolCallEndRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                turn_id: Some(turn),
                end_time: time(2),
                status: StepStatus::Error,
                result_size_bytes: Some(2048),
                spawned_session_id: Some(session),
                spawned_agent_type: Some("general-purpose".parse().expect("a valid agent type")),
                exit_code: Some(2),
                error_fingerprint: Some(fingerprint()),
            })),
            CoreRow::ToolCallOtel(Box::new(scry_schema::ToolCallOtelRow {
                header: self.at("synthetic.otel"),
                session_id: session,
                turn_id: None,
                duration_ms: Some(150),
                codex_has_run: Some(true),
                claude_code_error_type: Some("ShellError".parse().expect("a class")),
            })),
            CoreRow::ToolCallShell(Box::new(scry_schema::ToolCallShellRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                parse_status: scry_schema::ShellParseStatus::Recovered,
                stages: Box::new([
                    Some(scry_schema::ShellStage {
                        program: "git".into(),
                        subcommand: Some("status".into()),
                    }),
                    None,
                ]),
            })),
            CoreRow::CodexToolCallCell(Box::new(scry_schema::CodexToolCallCellRow {
                header: self.at("synthetic.otel"),
                session_id: session,
                turn_id: turn,
                cell_id: parsed("cell-1"),
                role: scry_schema::CodexCellRole::Wait,
                status: Some(StepStatus::Cancelled),
            })),
        ]
    }

    /// The tool, wait, hook, compaction and error rows.
    fn step_rows(&self) -> Vec<CoreRow> {
        let Self {
            session,
            turn,
            call,
            ..
        } = *self;
        let decision = || Some(parsed("accept"));
        let decision_source = || Some(parsed("config"));
        vec![
            CoreRow::ToolCall(Box::new(scry_schema::ToolCallRow {
                header: self.at("synthetic.transcript"),
                step: step(session, Some(turn)),
                native_id: parsed("tool-1"),
                name: parsed("Bash"),
                kind: scry_schema::ToolKind::Mcp,
                category: Some(scry_schema::ToolCategory::Shell),
                server: Some("linear".into()),
                codex_namespace: Some("collaboration".into()),
                skill_name: Some(parsed("pdf")),
                requested_agent_type: Some(parsed("explorer")),
                arguments_size_bytes: Some(42),
                arguments_digest: Some(scry_schema::ArgumentsDigest::of("{}")),
            })),
            CoreRow::ToolCallDecision(Box::new(scry_schema::ToolCallDecisionRow {
                header: self.at("synthetic.otel"),
                session_id: session,
                turn_id: Some(turn),
                tool_call_id: call.into(),
                permission_decision: parsed("accept"),
                decision_source: parsed("config"),
            })),
            CoreRow::ContentToolIo(Box::new(scry_schema::ContentToolIoRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                arguments: r#"{"command":"ls"}"#.into(),
                secrets: Box::default(),
            })),
            CoreRow::ContentToolResults(Box::new(scry_schema::ContentToolResultRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                result: "a\nb".into(),
                secrets: Box::default(),
            })),
            CoreRow::Wait(Box::new(scry_schema::WaitRow {
                header: self.at("synthetic.hook"),
                step: step(session, Some(turn)),
                kind: scry_schema::WaitKind::Permission,
            })),
            CoreRow::WaitEnd(Box::new(scry_schema::WaitEndRow {
                header: self.at("synthetic.hook"),
                session_id: session,
                turn_id: Some(turn),
                end_time: time(3),
                status: StepStatus::Ok,
                permission_decision: decision(),
                decision_source: decision_source(),
            })),
            CoreRow::HookRun(Box::new(scry_schema::HookRunRow {
                header: self.at("synthetic.hook"),
                step: step(session, Some(turn)),
                event: parsed("PreToolUse"),
                command: Some("./check.sh".into()),
                exit_code: Some(-2),
                duration_ms: Some(15),
                error_fingerprint: Some(fingerprint()),
            })),
            CoreRow::Compaction(Box::new(scry_schema::CompactionRow {
                header: self.at("synthetic.transcript"),
                step: step(session, Some(turn)),
                trigger: Some(scry_schema::CompactionTrigger::Auto),
                llm_call_id: Some(call),
                tokens_before: Some(150_000),
                tokens_after: Some(20_000),
                tokens_after_estimated: Some(21_000),
            })),
            CoreRow::Error(Box::new(scry_schema::ErrorRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                turn_id: Some(turn),
                llm_call_id: Some(call),
                class: Some(parsed("overloaded_error")),
                http_status: Some(529),
                api_error_code: Some(parsed("overloaded")),
                error_fingerprint: Some(fingerprint()),
                provider: Some(parsed("anthropic")),
                is_retryable: Some(true),
                requested_speed: Some(scry_schema::Speed::Fast),
                is_cost_unknown: true,
                claude_code_agent_id: Some(parsed("agent-1")),
                source_offset: Some(1024),
            })),
            CoreRow::ContentErrors(Box::new(scry_schema::ContentErrorRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                message_template: "cat: <path>: No such file or directory".into(),
                secrets: Box::default(),
            })),
        ]
    }

    fn call_copy(&self) -> CoreRow {
        let header = self.at("synthetic.transcript");
        CoreRow::CallCopy(Box::new(scry_schema::CallCopyRow {
            source_id: header.event_id,
            header,
            session_id: self.session,
            kind: scry_schema::CallCopyKind::RunningTotal,
            call_id: Some(self.call.into()),
            message_key: 0,
            line_key: 0,
            source_offset: Some(1 << 34),
            part: 0,
            model: Some(parsed("demo")),
            input_uncached: Some(1),
            cache_read: Some(2),
            cache_write_5m: Some(0),
            cache_write_1h: Some(4),
            output: Some(5),
            cache_write_unspecified: Some(3),
            output_reasoning: 2,
            source: scry_schema::UsageSource::Recorded,
            origin: scry_schema::CallOrigin::Retimed,
            is_finished: true,
            copied_from: Some(SessionId::from_bytes(random_bytes())),
            speed: Some(scry_schema::Speed::Fast),
            service_tier: Some(parsed("priority")),
            region: Some(parsed("us")),
        }))
    }

    /// The rows of the session that belong to no step: a quota sample, scry's own and a harness's
    /// metric points, a host's name, an artifact and an extra field. scry's own point and host name
    /// never name a session, but their columns hold one as a quota sample's does.
    fn stepless_rows(&self) -> Vec<CoreRow> {
        let session = self.session;
        vec![
            CoreRow::QuotaSample(Box::new(scry_schema::QuotaSampleRow {
                header: self.at("synthetic.quota"),
                harness: parsed("synthetic"),
                session_id: Some(session),
                account: Some("someone".into()),
                window: parsed("five_hour"),
                window_minutes: Some(300),
                used_basis_points: Some(4_250),
                resets_at: Some(time(30)),
                fetched_at: time(6),
                source: scry_schema::QuotaSource::CachedUsage,
                claude_code_extra_usage_used_cents: Some(300),
                claude_code_extra_usage_is_enabled: Some(true),
                claude_code_extra_usage_disabled_reason: Some("org_disabled".into()),
                claude_code_extra_usage_is_spend_limit_reached: Some(false),
                claude_code_extra_usage_is_user_disabled: Some(true),
                claude_code_extra_usage_monthly_limit_cents: Some(5_000),
                claude_code_extra_usage_currency: Some("USD".into()),
                codex_is_ordinary_usage_allowed: Some(false),
                codex_has_credits: Some(true),
                codex_plan_type: Some(parsed("pro")),
            })),
            CoreRow::ScryMetric(Box::new(scry_schema::ScryMetricRow {
                header: self.at("scry.agent"),
                session_id: Some(session),
                metric: parsed("scry.agent.dropped_records"),
                unit: "{record}".into(),
                point: scry_schema::MetricPoint::Sum {
                    start: time(1),
                    temporality: scry_schema::Temporality::Cumulative,
                    is_monotonic: true,
                },
                value: scry_schema::PointValue(2.5),
                metric_attributes: BTreeMap::from([("reason".to_owned(), "too_large".to_owned())]),
            })),
            CoreRow::Host(Box::new(scry_schema::HostRow {
                header: self.at("scry.agent"),
                session_id: Some(session),
                name: parsed("host-a"),
            })),
            CoreRow::SessionMetric(Box::new(scry_schema::SessionMetricRow {
                header: self.at("synthetic.otel"),
                session_id: session,
                metric: parsed("synthetic.latency"),
                point: scry_schema::MetricPoint::Histogram {
                    start: time(1),
                    temporality: scry_schema::Temporality::Delta,
                    count: 4,
                },
                value: scry_schema::PointValue(250.0),
                metric_attributes: BTreeMap::from([("phase".to_owned(), "start".to_owned())]),
            })),
            CoreRow::Artifact(Box::new(scry_schema::ArtifactRow {
                header: self.at("synthetic.transcript"),
                session_id: session,
                artifact: scry_schema::Artifact::PullRequest {
                    repository: "org/repo".into(),
                    number: 7,
                },
                url: "https://example.com/org/repo/pull/7".into(),
                title: Some("Fix the parser".into()),
            })),
            CoreRow::ContentExtraFields(Box::new(scry_schema::ContentExtraFieldRow::new(
                self.at("synthetic.transcript"),
                Some(session),
                parsed("line"),
                "message.brand_new[].text".to_owned(),
                r#"["héllo"]"#.to_owned(),
            ))),
            self.call_copy(),
            CoreRow::UncountedRecord(Box::new(scry_schema::UncountedRecordRow {
                header: self.at("synthetic.transcript"),
                session_id: Some(session),
                record_kind: Some(parsed("line")),
                llm_call_id: None,
                reason: scry_schema::UncountedReason::Damaged,
                file: Some(parsed("/work/s-1.jsonl")),
                line: Some(7),
                source_offset: Some(4_096),
            })),
        ]
    }
}

fn cap(blocks: u64) -> NonZeroU64 {
    NonZeroU64::new(blocks).expect("non-zero")
}

/// Writes `rows` through the normalize path, each table under a cursor of its own, and returns
/// how many weren't stored yet.
async fn write_rows(s: &Stores, rows: Vec<CoreRow>) -> usize {
    let uuid = head(&s.ch, SourceTable::Raw(RawTable::Logs)).await.uuid;
    let mut written = 0;
    for group in TableRows::group(rows) {
        let plan = plan_cursor(&s.pg, scan_key(), uuid, 1).await;
        written +=
            s.ch.insert_new_core(group, &plan, &BTreeSet::new())
                .await
                .expect("inserts")
                .row_count;
        plan.finish()
            .await
            .expect("finishes")
            .release()
            .await
            .expect("releases");
    }
    written
}

/// Swaps `scope`'s staged rows in, under a lock of a new scan cursor and of the monitor runs.
async fn swap(s: &Stores, scope: &ReplayScope) {
    let cursors = s.pg.lock_cursors(&[scan_key()]).await.expect("locks");
    let monitor_runs = s.pg.exclude_monitor_runs().await.expect("locks");
    let staged = s.ch.read_staged_swap(scope).await.expect("reads tables");
    s.ch.swap_staged(staged, u64::MAX, &cursors, &monitor_runs)
        .await
        .expect("swaps");
    monitor_runs.release().await.expect("releases");
    cursors.release().await.expect("releases");
}

#[derive(Debug, PartialEq, clickhouse::Row, serde::Deserialize)]
struct TableShape {
    name: String,
    engine_full: String,
    sorting_key: String,
}

#[derive(Debug, PartialEq, clickhouse::Row, serde::Deserialize)]
struct ColumnShape {
    table: String,
    name: String,
    r#type: String,
    position: u64,
    default_kind: String,
    default_expression: String,
}

#[derive(Debug, PartialEq)]
struct Schema {
    tables: Vec<TableShape>,
    columns: Vec<ColumnShape>,
}

async fn schema(client: &clickhouse::Client) -> Schema {
    let tables = client
        .query("SELECT name, engine_full, sorting_key FROM system.tables WHERE database = currentDatabase() ORDER BY name")
        .fetch_all()
        .await
        .expect("reads tables");
    let columns = client
        .query(
            "SELECT table, name, type, position, default_kind, default_expression FROM system.columns \
             WHERE database = currentDatabase() ORDER BY table, position",
        )
        .fetch_all()
        .await
        .expect("reads columns");
    Schema { tables, columns }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn every_core_statement_runs_twice_without_changing_the_schema() {
    let database = DedicatedDatabase::new("twice");
    raw_client(None)
        .query(&format!("CREATE DATABASE {}", *database))
        .execute()
        .await
        .expect("creates the database");
    let client = raw_client(Some(&database));
    let statements = core_statements(&database);

    for sql in &statements {
        client.query_raw(sql).execute().await.expect("first run");
    }
    let first = schema(&client).await;
    for sql in &statements {
        client.query_raw(sql).execute().await.expect("second run");
    }
    assert_eq!(schema(&client).await, first);
    assert_eq!(
        first.tables.len(),
        77,
        "7 raw tables, 50 core tables, core_link, core_pipeline_range, core_session_block, \
         core_monitor_run, core_llm_call_line, core_session_fact, core_session_step, \
         core_slow_threshold, 4 dictionaries, the monitor_runs view and 7 records views"
    );
}

fn leak(migrations: Vec<Migration>) -> &'static [Migration] {
    Box::leak(migrations.into_boxed_slice())
}

fn migration_set(owner: &str, migrations: Vec<Migration>) -> MigrationSet {
    MigrationSet::new(owner.parse().expect("valid owner"), leak(migrations))
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_run_resumes_at_the_failed_statement() {
    let database = DedicatedDatabase::new("resume");
    let s = connect(database.clone()).await;
    // The first statement fails when run twice, so a rerun that repeated it would fail.
    let sets = [migration_set(
        "resume",
        vec![Migration {
            name: "20260101000000_three",
            sql: "CREATE TABLE r0 (x UInt8) ENGINE = Memory;\n\
                  CREATE TABLE IF NOT EXISTS r1 AS r_missing;\n\
                  CREATE TABLE IF NOT EXISTS r2 (x UInt8) ENGINE = Memory",
        }],
    )];

    let error = migrate_clickhouse(&s.ch, &s.pg, &sets, site_tenant())
        .await
        .expect_err("r_missing is missing");
    assert!(
        matches!(
            error,
            MigrateError::Statement {
                ref name,
                statement: 1,
                ..
            } if &**name == "20260101000000_three"
        ),
        "{error:?}"
    );

    raw_client(Some(&database))
        .query("CREATE TABLE r_missing (x UInt8) ENGINE = Memory")
        .execute()
        .await
        .expect("creates r_missing");
    migrate_clickhouse(&s.ch, &s.pg, &sets, site_tenant())
        .await
        .expect("resumes at statement 1");
    migrate_clickhouse(&s.ch, &s.pg, &sets, site_tenant())
        .await
        .expect("a finished migration is skipped");
}

// A core or feature table without tenant_id would be granted to both readers with no row policy.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_readable_table_without_a_tenant_is_refused_before_any_grant() {
    for (table, sql) in [
        (
            "feat_x",
            "CREATE TABLE IF NOT EXISTS feat_x (a UInt8) ENGINE = MergeTree ORDER BY a",
        ),
        (
            "core_x",
            "CREATE TABLE IF NOT EXISTS core_x (a UInt8) ENGINE = MergeTree ORDER BY a",
        ),
    ] {
        let database = DedicatedDatabase::new("untenanted");
        let s = connect(database.clone()).await;
        let sets = [migration_set(
            "untenanted",
            vec![Migration {
                name: "20260101000000_x",
                sql,
            }],
        )];
        let error = migrate_clickhouse(&s.ch, &s.pg, &sets, site_tenant())
            .await
            .expect_err("the table has no tenant_id");
        assert!(
            matches!(&error, MigrateError::UntenantedTable { table: refused } if **refused == *table),
            "{error:?}"
        );
    }
}

// A lookup names any tenant's key, and no row policy binds a dictionary.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_dictionary_holding_a_tenant_is_refused_before_any_grant() {
    for sql in [
        "CREATE DICTIONARY IF NOT EXISTS dict_x (tenant_id UUID, v String) PRIMARY KEY tenant_id \
         SOURCE(NULL()) LAYOUT(COMPLEX_KEY_HASHED()) LIFETIME(0)",
        "CREATE DICTIONARY IF NOT EXISTS dict_x (k String, tenant_id UUID) PRIMARY KEY k \
         SOURCE(NULL()) LAYOUT(COMPLEX_KEY_HASHED()) LIFETIME(0)",
    ] {
        let database = DedicatedDatabase::new("tenant-dictionary");
        let s = connect(database.clone()).await;
        let sets = [migration_set(
            "tenanted",
            vec![Migration {
                name: "20260101000000_x",
                sql,
            }],
        )];
        let error = migrate_clickhouse(&s.ch, &s.pg, &sets, site_tenant())
            .await
            .expect_err(sql);
        assert!(
            matches!(&error, MigrateError::TenantDictionary { dictionary } if &**dictionary == "dict_x"),
            "{error:?}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn two_runners_started_together_run_one_after_the_other() {
    let database = DedicatedDatabase::new("together");
    let (a, b) = (
        connect(database.clone()).await,
        connect(database.clone()).await,
    );
    // Not safe to run twice: two runners at once would both create the table.
    let sets = [migration_set(
        "together",
        vec![Migration {
            name: "20260101000000_once",
            sql: "CREATE TABLE once (x UInt8) ENGINE = Memory",
        }],
    )];
    let (first, second) = tokio::join!(
        migrate_clickhouse(&a.ch, &a.pg, &sets, site_tenant()),
        migrate_clickhouse(&b.ch, &b.pg, &sets, site_tenant())
    );
    first.expect("first runner");
    second.expect("second runner waits, then finds the migration done");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn changed_and_unknown_migrations_are_refused() {
    let database = DedicatedDatabase::new("refuse");
    let s = connect(database.clone()).await;
    let one = Migration {
        name: "20260101000001_one",
        sql: "CREATE TABLE IF NOT EXISTS one (x UInt8) ENGINE = Memory",
    };
    let two = Migration {
        name: "20260101000002_two",
        sql: "CREATE TABLE IF NOT EXISTS two (x UInt8) ENGINE = Memory",
    };
    migrate_clickhouse(
        &s.ch,
        &s.pg,
        &[migration_set("refuse", vec![one, two])],
        site_tenant(),
    )
    .await
    .expect("applies both");

    let changed = Migration {
        name: "20260101000001_one",
        sql: "CREATE TABLE IF NOT EXISTS one (y UInt8) ENGINE = Memory",
    };
    let error = migrate_clickhouse(
        &s.ch,
        &s.pg,
        &[migration_set("refuse", vec![changed, two])],
        site_tenant(),
    )
    .await
    .expect_err("a changed file");
    assert!(
        matches!(&error, MigrateError::ChecksumChanged { name, .. } if &**name == "20260101000001_one"),
        "{error:?}"
    );

    let error = migrate_clickhouse(
        &s.ch,
        &s.pg,
        &[migration_set("refuse", vec![one])],
        site_tenant(),
    )
    .await
    .expect_err("migration two is unknown");
    assert!(
        matches!(&error, MigrateError::Unknown { owner, names } if owner.as_str() == "refuse" && **names == ["20260101000002_two".into()]),
        "{error:?}"
    );

    let error = migrate_clickhouse(&s.ch, &s.pg, &[], site_tenant())
        .await
        .expect_err("the owner is unknown");
    assert!(
        matches!(&error, MigrateError::Unknown { owner, names } if owner.as_str() == "refuse" && **names == ["20260101000001_one".into(), "20260101000002_two".into()]),
        "{error:?}"
    );
}

// A migration that drops a core table no declaration names is refused before anything is
// applied, its set's earlier migration included.
#[tokio::test]
#[ignore = "needs the services"]
async fn an_undeclared_core_table_drop_is_refused_before_anything_is_applied() {
    let database = DedicatedDatabase::new("undeclared-drop");
    let s = connect(database.clone()).await;
    let marker = Migration {
        name: "20260101000000_marker",
        sql: "CREATE TABLE IF NOT EXISTS marker (x UInt8) ENGINE = Memory",
    };
    let retire = Migration {
        name: "20260101000001_retire",
        sql: "-- Retire it.\nDROP TABLE IF EXISTS core_x",
    };
    let error = migrate_clickhouse(
        &s.ch,
        &s.pg,
        &[migration_set("retiring", vec![marker, retire])],
        site_tenant(),
    )
    .await
    .expect_err("an undeclared drop");
    assert!(
        matches!(&error, MigrateError::UndeclaredTableDrop { owner, name, table } if owner.as_str() == "retiring" && &**name == "20260101000001_retire" && &**table == "core_x"),
        "{error:?}"
    );
    let applied: u8 = raw_client(Some(&database))
        .query("EXISTS TABLE marker")
        .fetch_one()
        .await
        .expect("reads");
    assert_eq!(applied, 0, "a migration ran before the refusal");

    drop(s);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_changed_migration_in_a_later_set_stops_an_earlier_sets_pending_one() {
    let database = DedicatedDatabase::new("preflight");
    let s = connect(database.clone()).await;
    let one = Migration {
        name: "20260101000001_one",
        sql: "CREATE TABLE IF NOT EXISTS one (x UInt8) ENGINE = Memory",
    };
    let late = Migration {
        name: "20260101000000_late",
        sql: "CREATE TABLE IF NOT EXISTS late (x UInt8) ENGINE = Memory",
    };
    migrate_clickhouse(
        &s.ch,
        &s.pg,
        &[
            migration_set("early", vec![one]),
            migration_set("late", vec![late]),
        ],
        site_tenant(),
    )
    .await
    .expect("applies both sets");

    let two = Migration {
        name: "20260101000002_two",
        sql: "CREATE TABLE IF NOT EXISTS two (x UInt8) ENGINE = Memory",
    };
    let changed = Migration {
        name: "20260101000000_late",
        sql: "CREATE TABLE IF NOT EXISTS late (y UInt8) ENGINE = Memory",
    };
    let error = migrate_clickhouse(
        &s.ch,
        &s.pg,
        &[
            migration_set("early", vec![one, two]),
            migration_set("late", vec![changed]),
        ],
        site_tenant(),
    )
    .await
    .expect_err("a changed file");
    assert!(
        matches!(&error, MigrateError::ChecksumChanged { owner, name } if owner.as_str() == "late" && &**name == "20260101000000_late"),
        "{error:?}"
    );
    let applied: u8 = raw_client(Some(&database))
        .query("EXISTS TABLE two")
        .fetch_one()
        .await
        .expect("reads");
    assert_eq!(applied, 0, "the pending migration ran before the refusal");

    drop(s);
}

// The record lives beside what it records, so a ClickHouse that comes back empty also comes back
// with nothing recorded, and every migration runs again.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_clickhouse_that_comes_back_empty_migrates_from_the_start() {
    let database = DedicatedDatabase::new("emptied");
    let s = connect(database.clone()).await;
    let sets = [migration_set(
        "emptied",
        vec![Migration {
            name: "20260101000000_kept",
            sql: "CREATE TABLE IF NOT EXISTS kept (x UInt8) ENGINE = Memory",
        }],
    )];
    migrate_clickhouse(&s.ch, &s.pg, &sets, site_tenant())
        .await
        .expect("migrates");
    ClickHouse::drop_database(&clickhouse_config(), &database)
        .await
        .expect("drops the database");

    migrate_clickhouse(&s.ch, &s.pg, &sets, site_tenant())
        .await
        .expect("migrates again");
    let exists: u8 = raw_client(Some(&database))
        .query("EXISTS TABLE kept")
        .fetch_one()
        .await
        .expect("reads");
    assert_eq!(exists, 1);
}

// A start migrates what a store's record lacks or holds unfinished; a first start has nothing
// migrated.
#[tokio::test]
#[ignore = "needs the services"]
async fn pending_migrations_are_those_a_store_lacks_or_left_unfinished() {
    let database = DedicatedDatabase::new("pending");
    let ch = ClickHouse::new(&clickhouse_config(), (*database).clone());
    let pg = Postgres::connect(&postgres_config(), (*database).clone())
        .await
        .expect("connects");
    let sets = [core_migrations()];
    let pending = async |sets: &[MigrationSet]| {
        prepare_migrations(&ch, &pg, sets)
            .await
            .expect("reads the records")
    };
    let owners = |pending: &[PendingMigration]| -> BTreeSet<String> {
        pending.iter().map(|m| m.owner.to_string()).collect()
    };
    assert!(!pg.has_migrated().await.expect("reads"));
    assert_eq!(
        owners(&pending(&sets).await),
        ["core", "postgres"].map(String::from).into()
    );

    pg.migrate().await.expect("Postgres migrates");
    assert!(pg.has_migrated().await.expect("reads"));
    assert_eq!(
        owners(&pending(&sets).await),
        ["core"].map(String::from).into(),
        "ClickHouse hasn't migrated"
    );
    migrate_clickhouse(&ch, &pg, &sets, site_tenant())
        .await
        .expect("migrates");
    assert_eq!(pending(&sets).await, []);

    // Postgres alone lacking its newest file.
    let mut conn = pg_connection(database.as_str()).await;
    let newest: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(&mut conn)
        .await
        .expect("reads");
    sqlx::query("UPDATE _sqlx_migrations SET version = -version WHERE version = $1")
        .bind(newest)
        .execute(&mut conn)
        .await
        .expect("hides the newest file's record");
    let lacking = pending(&sets).await;
    assert_eq!(owners(&lacking), ["postgres"].map(String::from).into());
    assert_eq!(lacking.len(), 1);
    assert!(
        lacking[0].name.starts_with(&newest.to_string()),
        "{lacking:?}"
    );
    sqlx::query("UPDATE _sqlx_migrations SET version = -version WHERE version = $1")
        .bind(-newest)
        .execute(&mut conn)
        .await
        .expect("puts the record back");
    assert_eq!(pending(&sets).await, []);

    // A record marked partly applied is the runner's to refuse, not a file to apply.
    let set_success = async |success: bool| {
        sqlx::query("UPDATE _sqlx_migrations SET success = $1 WHERE version = $2")
            .bind(success)
            .bind(newest)
            .execute(&mut pg_connection(database.as_str()).await)
            .await
            .expect("marks the record");
    };
    set_success(false).await;
    assert_eq!(pending(&sets).await, []);
    set_success(true).await;

    // ClickHouse alone holding a migration unfinished.
    let core = core_migrations();
    let first = core.migrations()[0].name;
    raw_client(Some(&database))
        .query(
            "INSERT INTO migrations (owner, name, checksum, statements_done, finished_at) \
             SELECT owner, name, checksum, statements_done + 1, NULL FROM migrations FINAL \
             WHERE owner = 'core' AND name = ?",
        )
        .bind(first)
        .execute()
        .await
        .expect("records the migration unfinished");
    let unfinished = pending(&sets).await;
    assert_eq!(
        unfinished,
        [PendingMigration {
            owner: "core".parse().expect("valid id"),
            name: first.into(),
        }]
    );

    let added = migration_set(
        "added",
        vec![Migration {
            name: "20260101000000_added",
            sql: "CREATE TABLE IF NOT EXISTS added (x UInt8) ENGINE = Memory",
        }],
    );
    let with_added = pending(&[core_migrations(), added]).await;
    assert_eq!(
        owners(&with_added),
        ["added", "core"].map(String::from).into()
    );
}

// Both stores hold the install id the first start writes. A store that lost it, or holds
// another install's, refuses the start; only ClickHouse holding it beside a migrated Postgres is
// a start that stopped between the two writes, which the next one completes.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_stores_hold_one_install_id_and_refuse_one_lost_alone() {
    let database = DedicatedDatabase::new("install");
    let s = connect((*database).clone()).await;
    let check = async |s: &Stores| StoredInstallId::check(&s.ch, &s.pg).await;
    assert_eq!(check(&s).await.expect("checks"), StoredInstallId::New);
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("migrates");
    let random_id = || InstallId::from_uuid(Uuid::from_u128(random()));
    let (first, other) = (random_id(), random_id());
    let recorded = StoredInstallId::New
        .record(&s.ch, &s.pg, || first)
        .await
        .expect("records");
    assert_eq!(recorded, first);
    assert_eq!(
        check(&s).await.expect("checks"),
        StoredInstallId::Agreed(first)
    );
    let agreed = StoredInstallId::Agreed(first)
        .record(&s.ch, &s.pg, || panic!("draws no id for stores that agree"))
        .await
        .expect("records nothing");
    assert_eq!(agreed, first);

    // Stopped between the writes: the next start writes Postgres's.
    let mut conn = pg_connection(database.as_str()).await;
    sqlx::query("DELETE FROM install")
        .execute(&mut conn)
        .await
        .expect("deletes Postgres's id");
    let half = check(&s).await.expect("checks");
    assert_eq!(half, StoredInstallId::PostgresMissing(first));
    half.record(&s.ch, &s.pg, || other).await.expect("records");
    let in_postgres: Uuid = sqlx::query_scalar("SELECT install_id FROM install")
        .fetch_one(&mut conn)
        .await
        .expect("reads");
    assert_eq!(in_postgres, *first.as_uuid());

    // Postgres's key holds one row only.
    let second = sqlx::query("INSERT INTO install (install_id) VALUES ($1)")
        .bind(other.as_uuid())
        .execute(&mut conn)
        .await;
    assert!(second.is_err(), "Postgres took a second install id");

    let clickhouse = raw_client(Some(&database));
    let set_clickhouse = async |statement: &str| {
        clickhouse
            .query(statement)
            .execute()
            .await
            .expect("changes ClickHouse's id");
    };
    let mismatch = |postgres, clickhouse| {
        move |error| {
            matches!(error, CheckInstallIdError::Mismatch { postgres: p, clickhouse: c }
                if p == postgres && c == clickhouse)
        }
    };
    set_clickhouse(&format!(
        "INSERT INTO install (install_id) VALUES ('{other}')"
    ))
    .await;
    let several = check(&s).await.expect_err("ClickHouse holds two ids");
    let mut both = [first, other];
    both.sort_unstable();
    assert!(
        matches!(&several, CheckInstallIdError::SeveralInClickHouse { ids } if **ids == both),
        "{several:?}"
    );
    set_clickhouse("TRUNCATE TABLE install").await;
    let lost = check(&s).await.expect_err("ClickHouse lost its id");
    assert!(mismatch(Some(first), None)(lost));
    set_clickhouse(&format!(
        "INSERT INTO install (install_id) VALUES ('{other}')"
    ))
    .await;
    let other_install = check(&s).await.expect_err("another install's ClickHouse");
    assert!(mismatch(Some(first), Some(other))(other_install));

    // A Postgres that came back empty beside ClickHouse's id.
    drop(conn);
    Postgres::drop_database(&postgres_config(), &database)
        .await
        .expect("drops Postgres's database");
    let fresh = Stores {
        ch: s.ch,
        pg: Postgres::connect(&postgres_config(), (*database).clone())
            .await
            .expect("connects"),
    };
    let lost = check(&fresh).await.expect_err("Postgres came back empty");
    assert!(mismatch(None, Some(other))(lost));
}

// A restore's database takes the place of the install's, which comes back whole when asked for,
// however many restores came between, until it is dropped.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_database_set_aside_comes_back_until_it_is_dropped() {
    let database = DedicatedDatabase::new("aside");
    let config = postgres_config();
    // A new database, as `pg_restore` finds it, that `mark` tells from the others.
    let fill = async |mark: &str| {
        drop(
            Postgres::connect(&config, (*database).clone())
                .await
                .expect("creates the database"),
        );
        let mut conn = pg_connection(database.as_str()).await;
        sqlx::query("CREATE TABLE mark AS SELECT $1::text AS mark")
            .bind(mark)
            .execute(&mut conn)
            .await
            .expect("marks it");
    };
    let mark = async || {
        let mut conn = pg_connection(database.as_str()).await;
        sqlx::query_scalar::<_, String>("SELECT mark FROM mark")
            .fetch_one(&mut conn)
            .await
            .expect("reads the mark")
    };
    fill("own").await;
    for restored in ["first", "second"] {
        Postgres::set_aside(&config, &database)
            .await
            .expect("sets it aside");
        fill(restored).await;
        assert_eq!(mark().await, restored);
    }
    Postgres::put_back(&config, &database)
        .await
        .expect("puts it back");
    assert_eq!(mark().await, "own");
    // Nothing is kept now, so there is nothing to put back.
    Postgres::put_back(&config, &database)
        .await
        .expect("changes nothing");
    assert_eq!(mark().await, "own");

    Postgres::set_aside(&config, &database)
        .await
        .expect("sets it aside");
    fill("third").await;
    Postgres::drop_set_aside(&config, &database)
        .await
        .expect("drops it");
    Postgres::put_back(&config, &database)
        .await
        .expect("changes nothing");
    assert_eq!(mark().await, "third");
}

// What a restored database waits for is found from any state folder, and leaves with the database
// when what the restore replaced comes back.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_note_stays_with_its_database_until_it_is_taken_off() {
    let database = DedicatedDatabase::new("noted");
    let config = postgres_config();
    let create = async || {
        drop(
            Postgres::connect(&config, (*database).clone())
                .await
                .expect("creates the database"),
        );
    };
    let write = async |note| {
        Postgres::write_note(&config, &database, note)
            .await
            .expect("writes the note");
    };
    let read = async || {
        Postgres::read_note(&config, &database)
            .await
            .expect("reads the note")
    };
    assert_eq!(read().await, None, "no database");
    create().await;
    assert_eq!(read().await, None);
    let note = r#"{"it's":"\\ noted"}"#;
    write(Some(note)).await;
    assert_eq!(read().await.as_deref(), Some(note));

    Postgres::set_aside(&config, &database)
        .await
        .expect("sets it aside");
    create().await;
    assert_eq!(read().await, None, "it went with the database");
    write(Some("restored")).await;
    Postgres::put_back(&config, &database)
        .await
        .expect("puts it back");
    assert_eq!(read().await.as_deref(), Some(note));
    write(None).await;
    assert_eq!(read().await, None);
}

// A migration written on a branch that merged after a later-named one still applies.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_migration_named_before_an_applied_one_applies() {
    let database = DedicatedDatabase::new("earlier");
    let s = connect(database.clone()).await;
    let table = |name: &'static str, sql: &'static str| Migration { name, sql };
    let later = table(
        "20260101000002_later",
        "CREATE TABLE IF NOT EXISTS later (x UInt8) ENGINE = Memory",
    );
    let earlier = table(
        "20260101000001_earlier",
        "CREATE TABLE IF NOT EXISTS earlier (x UInt8) ENGINE = Memory",
    );
    migrate_clickhouse(
        &s.ch,
        &s.pg,
        &[migration_set("earlier", vec![later])],
        site_tenant(),
    )
    .await
    .expect("applies the later one");
    migrate_clickhouse(
        &s.ch,
        &s.pg,
        &[migration_set("earlier", vec![earlier, later])],
        site_tenant(),
    )
    .await
    .expect("applies the earlier one");

    let exists: u8 = raw_client(Some(&database))
        .query("EXISTS TABLE earlier")
        .fetch_one()
        .await
        .expect("reads");
    assert_eq!(exists, 1);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_mutation_counts_only_once_it_is_done() {
    let database = DedicatedDatabase::new("mutation");
    let s = connect(database.clone()).await;
    let sets = [migration_set(
        "mutation",
        vec![Migration {
            name: "20260101000000_update",
            sql: "CREATE TABLE IF NOT EXISTS m (v UInt8) ENGINE = MergeTree ORDER BY tuple();\n\
                  INSERT INTO m SELECT 1 FROM numbers(2000000);\n\
                  ALTER TABLE m UPDATE v = 2 WHERE v = 1",
        }],
    )];
    migrate_clickhouse(&s.ch, &s.pg, &sets, site_tenant())
        .await
        .expect("migrates");

    let client = raw_client(Some(&database));
    let pending: u64 = client
        .query("SELECT count() FROM system.mutations WHERE database = currentDatabase() AND NOT is_done")
        .fetch_one()
        .await
        .expect("reads");
    let old: u64 = client
        .query("SELECT countIf(v = 1) FROM m")
        .fetch_one()
        .await
        .expect("reads");
    assert_eq!((pending, old), (0, 0));
}

/// Runs a migration of one statement, `ALTER TABLE m UPDATE v = 2 WHERE v = 1` on a fresh
/// table `m`, after `setup` has left a mutation pending on another table of the database.
/// Returns the number of rows the migration's own mutation left unchanged.
async fn migrate_beside_a_pending_mutation(label: &str, setup: &str) -> u64 {
    let database = DedicatedDatabase::new(label);
    let s = connect(database.clone()).await;
    raw_client(None)
        .query(&format!("CREATE DATABASE {}", *database))
        .execute()
        .await
        .expect("creates the database");
    let client = raw_client(Some(&database));
    for sql in setup.split(";\n") {
        client.query(sql).execute().await.expect("sets up");
    }
    let unrelated: u64 = client
        .query("SELECT count() FROM system.mutations WHERE database = currentDatabase() AND NOT is_done")
        .fetch_one()
        .await
        .expect("reads");
    assert_eq!(unrelated, 1, "the other table's mutation is pending");

    let sets = [migration_set(
        label,
        vec![Migration {
            name: "20260101000000_update",
            sql: "CREATE TABLE IF NOT EXISTS m (v UInt8) ENGINE = MergeTree ORDER BY tuple();\n\
                  INSERT INTO m SELECT 1 FROM numbers(100000);\n\
                  ALTER TABLE m UPDATE v = 2 WHERE v = 1",
        }],
    )];
    tokio::time::timeout(
        Duration::from_secs(60),
        migrate_clickhouse(&s.ch, &s.pg, &sets, site_tenant()),
    )
    .await
    .expect("the unrelated mutation doesn't hold the migration")
    .expect("migrates");
    client
        .query("SELECT countIf(v = 1) FROM m")
        .fetch_one()
        .await
        .expect("reads")
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_migration_doesnt_wait_on_an_unrelated_pending_mutation() {
    // With its merges stopped, the table's mutation stays pending until the database drops.
    let unchanged = migrate_beside_a_pending_mutation(
        "held-mutation",
        "CREATE TABLE held (v UInt8) ENGINE = MergeTree ORDER BY tuple();\n\
         INSERT INTO held VALUES (1);\n\
         SYSTEM STOP MERGES held;\n\
         ALTER TABLE held UPDATE v = 2 WHERE 1",
    )
    .await;
    assert_eq!(unchanged, 0);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_migration_doesnt_fail_on_an_unrelated_failed_mutation() {
    let unchanged = migrate_beside_a_pending_mutation(
        "failed-mutation",
        "CREATE TABLE failing (v UInt8) ENGINE = MergeTree ORDER BY tuple();\n\
         INSERT INTO failing VALUES (1);\n\
         ALTER TABLE failing UPDATE v = throwIf(v = 1) WHERE 1",
    )
    .await;
    assert_eq!(unchanged, 0);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_migrations_own_failed_mutation_is_an_error() {
    let database = DedicatedDatabase::new("own-failed-mutation");
    let s = connect(database.clone()).await;
    let sets = [migration_set(
        "own-failed-mutation",
        vec![Migration {
            name: "20260101000000_update",
            sql: "CREATE TABLE IF NOT EXISTS f (v UInt8) ENGINE = MergeTree ORDER BY tuple();\n\
                  INSERT INTO f VALUES (1);\n\
                  ALTER TABLE f UPDATE v = throwIf(v = 1) WHERE 1",
        }],
    )];
    let error = migrate_clickhouse(&s.ch, &s.pg, &sets, site_tenant())
        .await
        .expect_err("the mutation fails");
    assert!(
        matches!(error, MigrateError::Statement { statement: 2, .. }),
        "{error:?}"
    );
    let message = std::iter::successors(Some(&error as &dyn std::error::Error), |e| e.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ");
    assert!(message.contains("on table f failed"), "{message}");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_dropped_database_is_gone_from_both_stores() {
    let database = DedicatedDatabase::new("drop");
    // Open pools on the migrated database: the drop ends their connections.
    let _stores = TestStores::migrated(database.clone(), &[core_migrations()]).await;

    // A second drop finds nothing and succeeds.
    for _ in 0..2 {
        drop_databases(&database).await;
    }

    // The site's readers go with it: users, profile, row policies and the Postgres role.
    let (reader, feature) = (database.reader_user(), database.feature_user());
    let left: u64 = raw_client(None)
        .query(
            "SELECT count() FROM ( \
                 SELECT name FROM system.databases WHERE name = ? \
                 UNION ALL SELECT name FROM system.users WHERE name IN (?, ?) \
                 UNION ALL SELECT name FROM system.settings_profiles WHERE name = ? \
                 UNION ALL SELECT short_name FROM system.row_policies WHERE database = ?)",
        )
        .bind(database.as_str())
        .bind(&reader)
        .bind(&feature)
        .bind(&reader)
        .bind(database.as_str())
        .fetch_one()
        .await
        .expect("reads");
    let mut conn = pg_connection("postgres").await;
    let (in_postgres, roles): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM pg_database WHERE datname = $1), \
                (SELECT count(*) FROM pg_roles WHERE rolname = $2)",
    )
    .bind(database.as_str())
    .bind(&feature)
    .fetch_one(&mut conn)
    .await
    .expect("reads");
    assert_eq!((left, in_postgres, roles), (0, 0, 0));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn postgres_refuses_an_unknown_migration() {
    let database = DedicatedDatabase::new("pg-unknown");
    let config = postgres_config();
    let pg = Postgres::connect(&config, database.clone())
        .await
        .expect("connects");
    pg.migrate().await.expect("migrates");
    pg.migrate().await.expect("a second run has nothing to do");

    let mut conn = pg_connection(database.as_str()).await;
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (9999, 'from a newer scry', true, '\\x00', 0)",
    )
    .execute(&mut conn)
    .await
    .expect("records a future migration");
    conn.close().await.expect("closes");

    let error = pg.migrate().await.expect_err("refuses");
    assert!(
        matches!(&error, MigrateError::Unknown { owner, names } if owner.as_str() == "postgres" && **names == ["9999".into()]),
        "{error:?}"
    );

    drop(pg);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_postgres_run_records_each_migration_as_sqlx_does() {
    let database = DedicatedDatabase::new("pg-record");
    let pg = Postgres::connect(&postgres_config(), database.clone())
        .await
        .expect("connects");
    pg.migrate().await.expect("migrates");

    let mut conn = pg_connection(database.as_str()).await;
    let recorded: Vec<(i64, bool, Vec<u8>)> =
        sqlx::query_as("SELECT version, success, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut conn)
            .await
            .expect("reads");
    conn.close().await.expect("closes");
    let declared: Vec<(i64, bool, Vec<u8>)> = sqlx::migrate!("./migrations/postgres")
        .iter()
        .map(|m| (m.version, true, m.checksum.to_vec()))
        .collect();
    assert_eq!(recorded, declared);

    drop(pg);
}

/// The policy that keeps a row to the session's `scry.tenant`, as `pg_policies` writes it.
const TENANT_POLICY: &str = "(tenant_id = (current_setting('scry.tenant'::text))::uuid)";

/// Prices, aliases and models are install-wide reference data: their nullable `tenant_id` is for
/// a tenant's own overrides, which no write sets yet
/// (`migrations/postgres/20261228104704_prices.sql`), so every reader reads them whole.
const INSTALL_WIDE: [&str; 3] = ["model_aliases", "models", "prices"];

/// Each table with `tenant_id` that `feature_user` may read on `conn`'s database, and whether it
/// keeps that reader to the session's `scry.tenant`: row-level security on, a [`TENANT_POLICY`]
/// for reading that applies to it, and no other permissive one, which Postgres would OR with it.
/// The store's own role owns the rest, such as `link_queue`, and reads every tenant's rows by
/// design.
async fn tenant_tables(conn: &mut sqlx::PgConnection, feature_user: &str) -> Vec<(String, bool)> {
    sqlx::query_as(
        "WITH reading AS ( \
             SELECT p.schemaname, p.tablename, p.qual IS NOT DISTINCT FROM $2 AS is_tenant \
             FROM pg_policies p \
             WHERE p.permissive = 'PERMISSIVE' AND p.cmd IN ('SELECT', 'ALL') \
             AND EXISTS (SELECT 1 FROM unnest(p.roles) AS role(name) WHERE CASE \
                 WHEN role.name = 'public' THEN true \
                 ELSE pg_has_role($1, role.name, 'MEMBER') END)) \
         SELECT c.relname::text, c.relrowsecurity \
             AND EXISTS (SELECT 1 FROM reading r \
                 WHERE r.schemaname = n.nspname AND r.tablename = c.relname AND r.is_tenant) \
             AND NOT EXISTS (SELECT 1 FROM reading r \
                 WHERE r.schemaname = n.nspname AND r.tablename = c.relname AND NOT r.is_tenant) \
         FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attname = 'tenant_id' \
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND NOT a.attisdropped \
         AND has_table_privilege($1, c.oid, 'SELECT') \
         ORDER BY c.relname",
    )
    .bind(feature_user)
    .bind(TENANT_POLICY)
    .fetch_all(conn)
    .await
    .expect("reads")
}

/// The tables of `tables` that don't keep the feature reader to its tenant, install-wide ones
/// apart.
fn unkept(tables: &[(String, bool)]) -> Vec<&str> {
    tables
        .iter()
        .filter(|(table, is_kept)| !(*is_kept || INSTALL_WIDE.contains(&table.as_str())))
        .map(|(table, _)| table.as_str())
        .collect()
}

#[tokio::test]
#[ignore = "needs the services"]
async fn every_postgres_table_with_a_tenant_keeps_each_reader_to_its_tenant() {
    let database = DedicatedDatabase::new("pg-tenant-policies");
    let pg = Postgres::connect(&postgres_config(), database.clone())
        .await
        .expect("connects");
    pg.migrate().await.expect("migrates");
    let mut conn = pg_connection(database.as_str()).await;
    let feature_user = database.feature_user();
    let tables = tenant_tables(&mut conn, &feature_user).await;
    assert!(tables.len() > INSTALL_WIDE.len(), "{tables:?}");
    assert_eq!(unkept(&tables), Vec::<&str>::new());

    // A permissive policy that lets the reader read every row opens the table beside its
    // tenant's.
    let (opened, _) = tables
        .iter()
        .find(|(table, _)| !INSTALL_WIDE.contains(&table.as_str()))
        .expect("a tenant table");
    // The table's name comes from the catalog, not from input.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE POLICY every_row ON {opened} FOR SELECT USING (true)"
    )))
    .execute(&mut conn)
    .await
    .expect("adds the policy");
    let tables = tenant_tables(&mut conn, &feature_user).await;
    assert_eq!(unkept(&tables), [opened.as_str()]);
    conn.close().await.expect("closes");
    drop(pg);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn two_postgres_runs_started_together_run_one_after_the_other() {
    let database = DedicatedDatabase::new("pg-together");
    let config = postgres_config();
    let a = Postgres::connect(&config, database.clone())
        .await
        .expect("connects");
    let b = Postgres::connect(&config, database.clone())
        .await
        .expect("connects");
    let (first, second) = tokio::join!(a.migrate(), b.migrate());
    first.expect("first run");
    second.expect("second run waits, then finds every migration applied");

    drop((a, b));
}

/// The error of a second Postgres run on a fresh database whose record `edit` changed after
/// the first run.
async fn postgres_refusal_after(label: &str, edit: &'static str) -> MigrateError {
    let database = DedicatedDatabase::new(label);
    let pg = Postgres::connect(&postgres_config(), database.clone())
        .await
        .expect("connects");
    pg.migrate().await.expect("migrates");

    let mut conn = pg_connection(database.as_str()).await;
    sqlx::query(edit).execute(&mut conn).await.expect("edits");
    conn.close().await.expect("closes");
    let error = pg.migrate().await.expect_err("refuses");
    // The pool closes the lock's connection from a spawned task, so wait for its backend to exit.
    let mut conn = pg_connection(database.as_str()).await;
    let mut held = 0;
    for _ in 0..50 {
        held = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM pg_locks l JOIN pg_database d ON d.oid = l.database \
             WHERE l.locktype = 'advisory' AND d.datname = $1",
        )
        .bind(database.as_str())
        .fetch_one(&mut conn)
        .await
        .expect("reads the locks");
        if held == 0 {
            break;
        }
        // test-wait: poll for the migration lock to be released within the bound.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    conn.close().await.expect("closes");
    assert_eq!(held, 0, "a refused run releases the migration lock");

    error
}

#[tokio::test]
#[ignore = "needs the services"]
async fn postgres_refuses_a_changed_migration() {
    let error = postgres_refusal_after(
        "pg-changed",
        "UPDATE _sqlx_migrations SET checksum = '\\x00' WHERE version = 20261228104701",
    )
    .await;
    assert!(
        matches!(&error, MigrateError::ChecksumChanged { owner, name } if owner.as_str() == "postgres" && &**name == "20261228104701_tenants"),
        "{error:?}"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn postgres_refuses_a_partially_applied_migration() {
    let error = postgres_refusal_after(
        "pg-partial",
        "UPDATE _sqlx_migrations SET success = false WHERE version = 20261228104701",
    )
    .await;
    assert!(
        matches!(&error, MigrateError::PartiallyApplied { owner, name } if owner.as_str() == "postgres" && &**name == "20261228104701_tenants"),
        "{error:?}"
    );
}

/// Each advisory lock granted to a session in the connection's database, as the bigint key
/// `pg_advisory_lock` takes, with the session's pid.
const HELD_ADVISORY_LOCKS: &str = "SELECT (l.classid::bigint << 32) | l.objid::bigint, l.pid \
     FROM pg_locks l JOIN pg_database d ON d.oid = l.database \
     WHERE l.locktype = 'advisory' AND l.granted AND d.datname = current_database()";

#[tokio::test]
#[ignore = "needs the services"]
async fn more_cursors_than_the_pool_holds_share_one_lock_session() {
    let database = DedicatedDatabase::new("lock-session");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let uuid = Uuid::from_u128(random());

    // More cursors than the pool has connections, each loaded, planned and held at once: were
    // each lock on a pool connection, the last would wait for one. That none waits is what shows
    // the pool needn't grow with the loops.
    let held = tokio::time::timeout(Duration::from_secs(30), async {
        let mut held = Vec::new();
        for _ in 0..=Postgres::POOL_SIZE {
            held.push(plan_cursor(&pg, scan_key(), uuid, 10).await);
        }
        held
    })
    .await
    .expect("no cursor waits for a pool connection");
    let mut observer = pg_connection(database.as_str()).await;
    let locks: Vec<(i64, i32)> = sqlx::query_as(HELD_ADVISORY_LOCKS)
        .fetch_all(&mut observer)
        .await
        .expect("reads the locks");
    let sessions: BTreeSet<i32> = locks.iter().map(|&(_, pid)| pid).collect();
    assert_eq!(locks.len(), held.len());
    assert_eq!(sessions.len(), 1, "every lock is on one session");

    for cursor in held {
        cursor
            .finish()
            .await
            .expect("finishes")
            .release()
            .await
            .expect("releases");
    }
    observer.close().await.expect("closes");
}

// Every lock of the process ends with its session: Postgres hands each key to another session at
// once, the holders write nothing more under it, and new locks take a new session.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_lock_whose_session_ended_writes_nothing_and_its_cursor_locks_again() {
    let database = DedicatedDatabase::new("lock-session-ends");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let (key, uuid) = (scan_key(), Uuid::from_u128(random()));
    let plan = plan_cursor(&pg, key.clone(), uuid, 10).await;

    let mut observer = pg_connection(database.as_str()).await;
    let locks: Vec<(i64, i32)> = sqlx::query_as(HELD_ADVISORY_LOCKS)
        .fetch_all(&mut observer)
        .await
        .expect("reads the locks");
    let [(lock_key, pid)] = locks[..] else {
        panic!("one lock held: {locks:?}");
    };
    // A shared hold of the old session too, which a newer one will share.
    let lost_run = pg.lock_monitor_run().await.expect("locks");
    let ended: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 10000)")
        .bind(pid)
        .fetch_one(&mut observer)
        .await
        .expect("ends the lock session");
    assert!(ended, "the lock session's backend exited");
    let taken: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(lock_key)
        .fetch_one(&mut observer)
        .await
        .expect("tries the key");
    assert!(taken, "the ended session released the cursor's lock");
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(lock_key)
        .execute(&mut observer)
        .await
        .expect("unlocks");

    // The next lock request moves to a new session, and the held plan can't finish on it.
    let run = pg.lock_monitor_run().await.expect("locks on a new session");
    plan.finish()
        .await
        .expect_err("no write under a lock its session lost");

    // Releasing the old session's hold leaves the new session's hold of the same key in place.
    lost_run.release().await.expect("releases");
    let monitor_runs: i64 = sqlx::query_scalar("SELECT hashtextextended('scry.monitor_runs', 0)")
        .fetch_one(&mut observer)
        .await
        .expect("hashes the key");
    let locks: Vec<(i64, i32)> = sqlx::query_as(HELD_ADVISORY_LOCKS)
        .fetch_all(&mut observer)
        .await
        .expect("reads the locks");
    assert!(
        locks.iter().any(|&(key, _)| key == monitor_runs),
        "the new session keeps its monitor run's lock"
    );
    run.release().await.expect("releases");

    // The cursor locks again on the new session, and the plan comes back unfinished.
    let LockedCursor::Planned(plan) = lock(&pg, key, uuid).await else {
        panic!("the saved plan must come back");
    };
    assert_eq!(plan.range(), BlockRange::new(1, 10).expect("non-empty"));
    drop(plan);
    observer.close().await.expect("closes");
}

// Two store clients on one database, each with a lock session of its own, keep each other out
// in Postgres until a lock drops.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn two_lock_sessions_exclude_each_other_until_a_lock_drops() {
    let database = DedicatedDatabase::new("two-lock-sessions");
    let Stores { ch: _, pg: a } = connect(database.clone()).await;
    let Stores { ch: _, pg: b } = connect(database.clone()).await;
    let b = Arc::new(b);

    // Monitor runs on both read at once, and a swap on B waits until both runs' locks drop.
    let run_a = a.lock_monitor_run().await.expect("locks");
    let run_b = tokio::time::timeout(Duration::from_secs(5), b.lock_monitor_run())
        .await
        .expect("a monitor run never waits for another")
        .expect("locks");
    let swap = {
        let b = Arc::clone(&b);
        tokio::spawn(async move { b.exclude_monitor_runs().await.expect("locks") })
    };
    wait_for_blocked_advisory_lock(&b).await;
    run_b.release().await.expect("B releases its run");
    wait_for_blocked_advisory_lock(&b).await;
    assert!(!swap.is_finished(), "the swap waits for A's run");
    drop(run_a);
    tokio::time::timeout(Duration::from_secs(5), swap)
        .await
        .expect("the swap goes ahead once both runs drop")
        .expect("joins")
        .release()
        .await
        .expect("releases");

    // A request on B stops waiting with its caller, and B takes the cursor once A's lock drops.
    let (key, uuid) = (scan_key(), Uuid::from_u128(random()));
    let held = lock_idle(&a, key.clone(), uuid).await;
    let waiting =
        tokio::time::timeout(Duration::from_millis(500), lock(&b, key.clone(), uuid)).await;
    assert!(waiting.is_err(), "B waits while A holds the cursor");
    wait_for_no_waiting_lock_request(&b).await;
    drop(held);
    tokio::time::timeout(Duration::from_secs(5), lock_idle(&b, key, uuid))
        .await
        .expect("B takes the cursor once A's lock drops")
        .release()
        .await
        .expect("releases");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_second_holder_of_one_cursor_waits() {
    let s = stores().await;
    let key = scan_key();
    let uuid = Uuid::from_u128(random());
    let first = lock_idle(&s.pg, key.clone(), uuid).await;

    let waiting =
        tokio::time::timeout(Duration::from_millis(500), lock(&s.pg, key.clone(), uuid)).await;
    assert!(waiting.is_err(), "the second holder must wait");
    // The request stops waiting with its caller, while the first holder keeps the cursor.
    wait_for_no_waiting_lock_request(&s.pg).await;

    first.release().await.expect("releases");
    let second = tokio::time::timeout(Duration::from_secs(5), lock_idle(&s.pg, key, uuid))
        .await
        .expect("the second holder gets the lock once it is released");
    second.release().await.expect("releases");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_cursor_survives_a_drop_at_each_step() {
    let s = stores().await;
    let key = scan_key();
    let uuid = Uuid::from_u128(random());

    // Dropped after loading: nothing was saved.
    drop(lock_idle(&s.pg, key.clone(), uuid).await);
    let cursor = lock_idle(&s.pg, key.clone(), uuid).await;
    assert_eq!(cursor.done_hi(), 0);

    // Dropped after planning: the rerun gets exactly the saved range, whatever the table holds now.
    let Plan::Planned(plan) = cursor.plan(1350, cap(1000)).await.expect("plans") else {
        panic!("expected a plan");
    };
    drop(plan);
    let LockedCursor::Planned(plan) = lock(&s.pg, key.clone(), uuid).await else {
        panic!("the saved plan must come back");
    };
    assert_eq!(plan.range(), BlockRange::new(1, 1350).expect("non-empty"));

    // Finished, then dropped: the next load starts after the range.
    let finished = plan.finish().await.expect("finishes");
    assert_eq!(finished.done_hi(), 1350);
    drop(finished);
    let cursor = lock_idle(&s.pg, key, uuid).await;
    assert_eq!(cursor.done_hi(), 1350);
    let Plan::UpToDate(cursor) = cursor.plan(1350, cap(1000)).await.expect("plans") else {
        panic!("nothing new to read");
    };
    cursor.release().await.expect("releases");
}

// A pass whose read passed the budget shrinks its plan, before any insert of it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_shrunk_plan_is_what_a_rerun_reads_and_finishing_marks_done() {
    let s = stores().await;
    let key = scan_key();
    let uuid = Uuid::from_u128(random());
    let planned = |plan: LockedCursor| match plan {
        LockedCursor::Planned(plan) => plan,
        LockedCursor::Idle(_) => panic!("the saved plan must come back"),
    };
    drop(plan_cursor(&s.pg, key.clone(), uuid, 16).await);

    // A shrink to a block outside the plan, or to its last, saves nothing.
    for hi in [0, 16, 17] {
        let plan = planned(lock(&s.pg, key.clone(), uuid).await);
        plan.shrink(hi).await.expect_err("not a shorter plan");
    }

    // A pass killed after the shrink reruns the shrunk range.
    let plan = planned(lock(&s.pg, key.clone(), uuid).await);
    assert_eq!(plan.range(), BlockRange::new(1, 16).expect("non-empty"));
    let plan = plan.shrink(8).await.expect("shrinks");
    assert_eq!(plan.range(), BlockRange::new(1, 8).expect("non-empty"));
    drop(plan);
    let plan = planned(lock(&s.pg, key.clone(), uuid).await);
    assert_eq!(plan.range(), BlockRange::new(1, 8).expect("non-empty"));

    // Finishing it marks only the shrunk range done.
    let plan = plan.shrink(1).await.expect("shrinks to one block");
    plan.finish()
        .await
        .expect("finishes")
        .release()
        .await
        .expect("releases");
    let cursor = lock_idle(&s.pg, key, uuid).await;
    assert_eq!(cursor.done_hi(), 1);
    cursor.release().await.expect("releases");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_recreated_table_resets_a_scan_and_reports_to_a_linker() {
    let s = stores().await;
    let (old, new) = (Uuid::from_u128(random()), Uuid::from_u128(random()));

    // A scan: done up to 500, with a plan of the old table left saved.
    let key = scan_key();
    let done = plan_cursor(&s.pg, key.clone(), old, 500)
        .await
        .finish()
        .await
        .expect("finishes");
    done.release().await.expect("releases");
    drop(plan_cursor(&s.pg, key.clone(), old, 900).await);
    let cursor = lock_idle(&s.pg, key, new).await;
    assert_eq!(cursor.done_hi(), 0, "the reset drops the old table's plan");
    cursor.release().await.expect("releases");

    // A linker: its cursor reports the recreated table and holds no lock.
    let linker: LinkerId = random_name("l");
    s.pg.open_linker_cursors(
        &linker,
        1,
        CoreTable::LlmCall,
        head_up_to(old, 40),
        BackfillStart::TableStart,
    )
    .await
    .expect("opens");
    let live = CursorKey::Linker {
        id: linker.clone(),
        version: 1,
        table: CoreTable::LlmCall,
        pass: CursorPass::Live,
    };
    assert!(matches!(
        s.pg.lock_linker_cursor(&linker, 1, CoreTable::LlmCall, CursorPass::Live, new)
            .await
            .expect("locks"),
        LockedLinkerCursor::TableRecreated
    ));
    tokio::time::timeout(
        Duration::from_secs(5),
        s.pg.open_linker_cursors(
            &linker,
            1,
            CoreTable::LlmCall,
            head_up_to(new, 70),
            BackfillStart::TableStart,
        ),
    )
    .await
    .expect("reopening doesn't wait")
    .expect("reopens");
    let live = lock_idle(&s.pg, live, new).await;
    assert_eq!(live.done_hi(), 70);
    live.release().await.expect("releases");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_linker_pair_replays_history_from_its_tables_lowest_block_in_capped_ranges() {
    let s = stores().await;
    let linker: LinkerId = random_name("l");
    let uuid = Uuid::from_u128(random());
    let key = |pass| CursorKey::Linker {
        id: linker.clone(),
        version: 1,
        table: CoreTable::Turn,
        pass,
    };

    // The table's rows start at block 401, as after a replay rewrote them.
    let head = TableHead {
        block_min: Some(401),
        ..head_up_to(uuid, 1000)
    };
    s.pg.open_linker_cursors(&linker, 1, CoreTable::Turn, head, BackfillStart::TableStart)
        .await
        .expect("opens");
    // A second server starting at once keeps the pair and its stop.
    s.pg.open_linker_cursors(
        &linker,
        1,
        CoreTable::Turn,
        head_up_to(uuid, 1700),
        BackfillStart::TableStart,
    )
    .await
    .expect("keeps");

    let mut backfill = lock_idle(&s.pg, key(CursorPass::Backfill), uuid).await;
    let mut ranges = Vec::new();
    while !backfill.finished() {
        let Plan::Planned(plan) = backfill.plan(5000, cap(300)).await.expect("plans") else {
            panic!("an unfinished backfill has blocks left");
        };
        ranges.push((plan.range().lo(), plan.range().hi()));
        backfill = plan.finish().await.expect("finishes");
    }
    assert_eq!(ranges, [(401, 700), (701, 1000)]);
    backfill.release().await.expect("releases");

    let live = lock_idle(&s.pg, key(CursorPass::Live), uuid).await;
    let Plan::Planned(plan) = live.plan(1500, cap(300)).await.expect("plans") else {
        panic!("new blocks");
    };
    assert_eq!(
        plan.range(),
        BlockRange::new(1001, 1500).expect("non-empty")
    );
    drop(plan);

    let running = [key(CursorPass::Live), key(CursorPass::Backfill)];
    let rows = s.pg.cursors(&running).await.expect("reads");
    let read: Vec<(CursorPass, u64, Option<u64>)> = rows
        .iter()
        .map(|r| (r.key().pass(), r.done_hi(), r.stop_hi()))
        .collect();
    assert_eq!(
        read,
        [
            (CursorPass::Backfill, 1000, Some(1000)),
            (CursorPass::Live, 1000, None)
        ]
    );
}

// A consumer whose bulk stores its history opens a new pair's backfill finished at the head, and
// still replays a recreated table's history, which no bulk stored.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_finished_backfill_opens_finished_only_for_a_new_pair() {
    let s = stores().await;
    let linker: LinkerId = random_name("l");
    let key = |pass| CursorKey::Linker {
        id: linker.clone(),
        version: 1,
        table: CoreTable::Turn,
        pass,
    };
    let running = [key(CursorPass::Live), key(CursorPass::Backfill)];
    let read = async || {
        s.pg.cursors(&running)
            .await
            .expect("reads")
            .iter()
            .map(|r| (r.key().pass(), r.done_hi(), r.stop_hi()))
            .collect::<Vec<_>>()
    };

    let (old, new) = (Uuid::from_u128(random()), Uuid::from_u128(random()));
    let head = TableHead {
        block_min: Some(401),
        ..head_up_to(old, 1000)
    };
    s.pg.open_linker_cursors(&linker, 1, CoreTable::Turn, head, BackfillStart::Finished)
        .await
        .expect("opens");
    assert_eq!(
        read().await,
        [
            (CursorPass::Backfill, 1000, Some(1000)),
            (CursorPass::Live, 1000, None)
        ]
    );
    let backfill = lock_idle(&s.pg, key(CursorPass::Backfill), old).await;
    assert!(backfill.finished());
    backfill.release().await.expect("releases");

    let head = TableHead {
        block_min: Some(1),
        ..head_up_to(new, 50)
    };
    s.pg.open_linker_cursors(&linker, 1, CoreTable::Turn, head, BackfillStart::Finished)
        .await
        .expect("reopens");
    assert_eq!(
        read().await,
        [
            (CursorPass::Backfill, 0, Some(50)),
            (CursorPass::Live, 50, None)
        ],
        "a recreated table's backfill replays it from its lowest block"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn half_a_linker_pair_is_an_error() {
    // `retire_stale` deletes every cursor not running, so this test has databases of its own.
    let database = DedicatedDatabase::new("half");
    let s = connect(database.clone()).await;
    let linker: LinkerId = random_name("l");
    let uuid = Uuid::from_u128(random());
    s.pg.open_linker_cursors(
        &linker,
        1,
        CoreTable::Turn,
        head_up_to(uuid, 10),
        BackfillStart::TableStart,
    )
    .await
    .expect("opens");
    let live = CursorKey::Linker {
        id: linker.clone(),
        version: 1,
        table: CoreTable::Turn,
        pass: CursorPass::Live,
    };
    s.pg.retire_stale(&[live], &[(linker.clone(), 1)])
        .await
        .expect("retires the backfill cursor");
    assert!(
        s.pg.open_linker_cursors(
            &linker,
            1,
            CoreTable::Turn,
            head_up_to(uuid, 10),
            BackfillStart::TableStart
        )
        .await
        .is_err()
    );
    drop(s);
}

/// The rows of `rows` that belong to `unit`'s turn.
fn turn_rows(rows: &[CoreRow], unit: Unit) -> Vec<CoreRow> {
    let Unit::Turn { turn, .. } = unit else {
        panic!("a turn unit");
    };
    rows.iter()
        .filter(|row| row.turn_id() == Some(turn))
        .cloned()
        .collect()
}

#[tokio::test]
#[ignore = "needs the services"]
async fn every_core_table_round_trips() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let UnitRows { unit, rows } = every_table(tenant);
    write_rows(&s, rows.clone()).await;

    let read =
        s.ch.read_unit(tenant, unit, CoreTable::ALL)
            .await
            .expect("reads");
    // A session's own rows, content, quota samples and artifacts belong to no turn; the turn's
    // own rows come back in table order.
    assert_eq!(read, turn_rows(&rows, unit));
    // Read by a set of sessions, another among them, the turn's rows are the same.
    let Unit::Turn { session, turn } = unit else {
        panic!("a turn unit");
    };
    let sessions = [session, SessionId::from_bytes(random_bytes())];
    let in_sessions =
        s.ch.read_turn_in_sessions(tenant, &sessions, turn, CoreTable::ALL)
            .await
            .expect("reads");
    assert_eq!(in_sessions, read);
    let session =
        s.ch.read_unit(tenant, Unit::Session(unit.session()), CoreTable::ALL)
            .await
            .expect("reads");
    assert_eq!(session, rows);
}

// One sample can't hold three different booleans, so the second holds the pair the first gives
// one value: each extra-usage flag differs from every other in one of the two.
#[tokio::test]
#[ignore = "needs the services"]
async fn every_extra_usage_flag_of_a_quota_sample_round_trips_to_its_own_column() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    let sample = |is_enabled, is_spend_limit_reached, is_user_disabled| {
        let header = header(
            tenant,
            EventId::from_bytes(random_bytes()),
            "synthetic.quota",
        );
        CoreRow::QuotaSample(Box::new(scry_schema::QuotaSampleRow {
            fetched_at: header.ts,
            header,
            harness: parsed("synthetic"),
            session_id: Some(session),
            account: None,
            window: parsed("five_hour"),
            window_minutes: None,
            used_basis_points: None,
            resets_at: None,
            source: scry_schema::QuotaSource::CachedUsage,
            claude_code_extra_usage_used_cents: None,
            claude_code_extra_usage_is_enabled: Some(is_enabled),
            claude_code_extra_usage_disabled_reason: None,
            claude_code_extra_usage_is_spend_limit_reached: Some(is_spend_limit_reached),
            claude_code_extra_usage_is_user_disabled: Some(is_user_disabled),
            claude_code_extra_usage_monthly_limit_cents: None,
            claude_code_extra_usage_currency: None,
            codex_is_ordinary_usage_allowed: None,
            codex_has_credits: None,
            codex_plan_type: None,
        }))
    };
    let mut samples = vec![sample(true, false, false), sample(false, true, false)];
    write_rows(&s, samples.clone()).await;

    let mut read =
        s.ch.read_unit(tenant, Unit::Session(session), &[CoreTable::QuotaSample])
            .await
            .expect("reads");
    read.sort_by_key(|row| row.header().event_id);
    samples.sort_by_key(|row| row.header().event_id);
    assert_eq!(read, samples);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn insert_new_core_writes_only_rows_not_yet_stored() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let UnitRows { unit, rows } = every_table(tenant);
    write_rows(&s, rows.clone()).await;

    assert_eq!(write_rows(&s, rows.clone()).await, 0);
    let fresh = llm_call(
        tenant,
        unit.session(),
        TurnId::from_bytes(random_bytes()),
        1,
    );
    // The fifth row is the stored llm_call row.
    let mut expected = vec![rows[4].clone(), fresh];
    assert_eq!(write_rows(&s, expected.clone()).await, 1);
    let mut calls =
        s.ch.read_unit(tenant, Unit::Session(unit.session()), &[CoreTable::LlmCall])
            .await
            .expect("reads");
    calls.sort_by_key(|row| row.header().event_id);
    expected.sort_by_key(|row| row.header().event_id);
    assert_eq!(calls, expected);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn metric_checks_find_both_timestamp_bounds_and_each_metric_on_retry() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let point = every_table(tenant)
        .rows
        .into_iter()
        .find_map(|row| match row {
            CoreRow::ScryMetric(point) => Some(point),
            _ => None,
        })
        .expect("a scry point");
    let make = |name, offset| {
        let mut point = point.clone();
        point.header.event_id = EventId::from_bytes(random_bytes());
        point.header.ts += TimeDelta::nanoseconds(offset);
        point.metric = parsed(name);
        point.session_id = None;
        CoreRow::ScryMetric(point)
    };
    let first = make("scry.first", -1);
    let last = make("scry.last", 1);
    let middle = make("scry.first", 0);
    assert_eq!(write_rows(&s, vec![first.clone(), last.clone()]).await, 2);
    let points = vec![last, first, middle];
    assert_eq!(write_rows(&s, points.clone()).await, 1);
    assert_eq!(write_rows(&s, points).await, 0);

    // Replay must be able to skip unrelated streams without hiding a matching point.
    let client = raw_client(Some(s.ch.database()));
    let read = |stream: &str| {
        client
            .query(
                "SELECT count() FROM core_scry_metric WHERE tenant_id = {tenant:UUID} \
                 AND session_id IS NULL AND stream IN {streams:Array(String)} \
                 SETTINGS force_data_skipping_indices = 'replay_stream_idx'",
            )
            .param("tenant", tenant.to_string())
            .param("streams", vec![stream])
            .fetch_one::<u64>()
    };
    assert_eq!(read("synthetic.otel").await.expect("uses the index"), 0);
    assert_eq!(read("scry.agent").await.expect("uses the index"), 3);
}

// A call's lines carry their own times and a pass boundary may split them, so the check finds a
// stored row whatever its `ts`, here in another monthly partition.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_row_stored_a_month_before_its_copy_is_not_inserted_again() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    let first = llm_call(tenant, session, TurnId::from_bytes(random_bytes()), 1);
    let mut later = first.clone();
    let CoreRow::LlmCall(row) = &mut later else {
        panic!("llm_call builds an llm_call row");
    };
    row.header.ts += TimeDelta::days(31);

    write_rows(&s, vec![first.clone()]).await;
    write_rows(&s, vec![later]).await;

    let stored =
        s.ch.read_unit(tenant, Unit::Session(session), &[CoreTable::LlmCall])
            .await
            .expect("reads");
    assert_eq!(stored, [first]);
}

// Only `codex.sampling` names its session, and only it and `try_run_sampling_request` name the
// turn, so a unit takes the other spans of a try by their trace.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_codex_unit_reads_every_span_in_its_traces() {
    use scry_schema::CodexSpanKind::{HandleResponsesUsage, Sampling, TryRunSamplingRequest};

    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    let turn = TurnId::from_bytes(random_bytes());
    let span = |session, turn, trace: &str, kind| {
        CoreRow::CodexLlmCallSpan(Box::new(scry_schema::CodexLlmCallSpanRow {
            header: header(tenant, EventId::from_bytes(random_bytes()), "codex.otel"),
            session_id: session,
            turn_id: turn,
            kind,
            trace_id: parsed(trace),
            span_id: parsed(&format!("{:016x}", random() >> 64)),
            parent_span_id: None,
            start_time: time(1),
            end_time: time(2),
            check: TokenCheck::default(),
        }))
    };
    let (ours, other) = (
        "0af7651916cd43dd8448eb211c80319c",
        "4bf92f3577b34da6a3ce929d0e0e4736",
    );
    let rows = vec![
        span(Some(session), Some(turn), ours, Sampling),
        span(None, Some(turn), ours, TryRunSamplingRequest),
        span(None, None, ours, HandleResponsesUsage),
        span(None, None, other, HandleResponsesUsage),
    ];
    write_rows(&s, rows.clone()).await;

    // A part keeps its rows in sort-key order, so one insert's rows come back by span id.
    let by_id = |mut rows: Vec<CoreRow>| {
        rows.sort_by_key(|row| row.header().event_id);
        rows
    };
    for unit in [Unit::Turn { session, turn }, Unit::Session(session)] {
        let read =
            s.ch.read_unit(tenant, unit, &[CoreTable::CodexLlmCallSpan])
                .await
                .expect("reads");
        assert_eq!(by_id(read), by_id(rows[..3].to_vec()), "{unit:?}");
    }
}

/// A raw row's resource attributes, of the tenant `{tenant:String}`.
const RESOURCE: &str = "map('scry.tenant_id', {tenant:String}, 'scry.stream', 'synthetic.transcript', \
                        'scry.host', '00000000-0000-0000-0000-000000000009', 'scry.harness_version', '1.2.3')";

/// Inserts one log of `tenant` in an insert, so a block, of its own.
async fn insert_log(client: &clickhouse::Client, tenant: Uuid, body: &str) {
    client
        .query(&format!(
            "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body, LogAttributes, EventName, TraceId) \
             SELECT toDateTime64('2026-01-02 03:04:05.123456789', 9), {RESOURCE}, {{body:String}}, map('k', 'v'), '', 'not-a-trace'"
        ))
        .param("tenant", tenant.to_string())
        .param("body", body)
        .execute()
        .await
        .expect("inserts a log");
}

/// The body of `record`, a log.
fn log_body(record: &scry_pipeline::RawRecord) -> &str {
    match &record.signal {
        scry_pipeline::RawSignal::Log(log) => &log.body,
        scry_pipeline::RawSignal::Span(_) | scry_pipeline::RawSignal::Metric(_) => {
            panic!("a span or metric point in the logs")
        }
    }
}

/// Inserts two spans of `tenant` in one block, the second with a malformed trace id, each holding
/// `outcome` twice, as a span whose field `Span::record` set after its declared value does.
async fn insert_spans(client: &clickhouse::Client, tenant: Uuid) {
    client
        .query(&format!(
            "INSERT INTO raw_otel_traces (Timestamp, TraceId, SpanId, ParentSpanId, SpanName, StatusCode, \
               ResourceAttributes, SpanAttributes, Duration, `Events.Timestamp`, `Events.Name`, `Events.Attributes`) \
             SELECT toDateTime64('2026-01-02 03:04:05', 9), arrayJoin(['0af7651916cd43dd8448eb211c80319c', 'bad']), \
               'b7ad6b7169203331', '', 'span', 'Ok', {RESOURCE}, \
               map('outcome', 'interrupted', 'outcome', 'completed'), 5, \
               [toDateTime64('2026-01-02 03:04:06', 9)], ['ev'], [map('k', 'v')]"
        ))
        .param("tenant", tenant.to_string())
        .execute()
        .await
        .expect("inserts two spans");
}

/// Inserts a gauge point of `tenant`, then in a block each two sum points, two histogram points and
/// two exponential histogram points, the second of each with an unspecified temporality.
async fn insert_metric_points(client: &clickhouse::Client, tenant: Uuid) {
    client
        .query(&format!(
            "INSERT INTO raw_otel_metrics_gauge (ResourceAttributes, MetricName, MetricUnit, \
               TimeUnix, Value, Attributes) \
             SELECT {RESOURCE}, 'free', 'By', toDateTime64('2026-01-02 03:04:05.123456789', 9), \
               2048, map('k', 'v')"
        ))
        .param("tenant", tenant.to_string())
        .execute()
        .await
        .expect("inserts a gauge point");
    client
        .query(&format!(
            "INSERT INTO raw_otel_metrics_sum (ResourceAttributes, MetricName, MetricUnit, \
               StartTimeUnix, TimeUnix, Value, Attributes, AggregationTemporality, IsMonotonic) \
             SELECT {RESOURCE}, 'dropped', 'records', toDateTime64('2026-01-02 03:04:01.123456789', 9), \
               toDateTime64('2026-01-02 03:04:05.123456789', 9), 3, map('reason', 'too_large'), \
               arrayJoin([2, 0]), true"
        ))
        .param("tenant", tenant.to_string())
        .execute()
        .await
        .expect("inserts two sum points");
    client
        .query(&format!(
            "INSERT INTO raw_otel_metrics_histogram (ResourceAttributes, MetricName, MetricUnit, \
               StartTimeUnix, TimeUnix, Count, Sum, Attributes, AggregationTemporality) \
             SELECT {RESOURCE}, 'latency', 'ms', toDateTime64('2026-01-02 03:04:01.123456789', 9), \
               toDateTime64('2026-01-02 03:04:05.123456789', 9), 4, 250, map('phase', 'start'), \
               arrayJoin([1, 0])"
        ))
        .param("tenant", tenant.to_string())
        .execute()
        .await
        .expect("inserts two histogram points");
    client
        .query(&format!(
            "INSERT INTO raw_otel_metrics_exponential_histogram (ResourceAttributes, MetricName, \
               MetricUnit, StartTimeUnix, TimeUnix, Count, Sum, Attributes, AggregationTemporality) \
             SELECT {RESOURCE}, 'latency.v2', 'ms', \
               toDateTime64('2026-01-02 03:04:01.123456789', 9), \
               toDateTime64('2026-01-02 03:04:05.123456789', 9), 5, 350, map('phase', 'end'), \
               arrayJoin([1, 0])"
        ))
        .param("tenant", tenant.to_string())
        .execute()
        .await
        .expect("inserts two exponential histogram points");
}

/// A point [`insert_metric_points`] inserts, as a read keeps it.
struct InsertedPoint {
    name: &'static str,
    unit: &'static str,
    point: scry_schema::MetricPoint,
    value: f64,
    /// One of its attributes, as its key and value.
    attribute: (&'static str, &'static str),
}

/// The point [`insert_metric_points`] inserts in `table`.
fn inserted_point(table: RawTable) -> InsertedPoint {
    match table {
        RawTable::MetricsGauge => InsertedPoint {
            name: "free",
            unit: "By",
            point: scry_schema::MetricPoint::Gauge,
            value: 2048.0,
            attribute: ("k", "v"),
        },
        RawTable::MetricsHistogram => InsertedPoint {
            name: "latency",
            unit: "ms",
            point: scry_schema::MetricPoint::Histogram {
                start: time(1),
                temporality: scry_schema::Temporality::Delta,
                count: 4,
            },
            value: 250.0,
            attribute: ("phase", "start"),
        },
        RawTable::MetricsExponentialHistogram => InsertedPoint {
            name: "latency.v2",
            unit: "ms",
            point: scry_schema::MetricPoint::ExponentialHistogram {
                start: time(1),
                temporality: scry_schema::Temporality::Delta,
                count: 5,
            },
            value: 350.0,
            attribute: ("phase", "end"),
        },
        RawTable::MetricsSum => InsertedPoint {
            name: "dropped",
            unit: "records",
            point: scry_schema::MetricPoint::Sum {
                start: time(1),
                temporality: scry_schema::Temporality::Cumulative,
                is_monotonic: true,
            },
            value: 3.0,
            attribute: ("reason", "too_large"),
        },
        other => panic!("{other}: no point inserted"),
    }
}

// Each test reads only the blocks it wrote, so rows earlier runs left in the shared `_test`
// tables never reach its reads.
#[tokio::test]
#[ignore = "needs the services"]
async fn raw_rows_read_by_block_range() {
    let s = stores().await;
    let tenant = Uuid::from_u128(random());
    let client = raw_client(Some(&test_database()));
    let (logs, traces) = (
        SourceTable::Raw(RawTable::Logs),
        SourceTable::Raw(RawTable::Traces),
    );
    let (logs_before, traces_before) =
        (block_max(&s.ch, logs).await, block_max(&s.ch, traces).await);
    let (gauge_before, sum_before, histogram_before, exponential_before) = (
        block_max(&s.ch, SourceTable::Raw(RawTable::MetricsGauge)).await,
        block_max(&s.ch, SourceTable::Raw(RawTable::MetricsSum)).await,
        block_max(&s.ch, SourceTable::Raw(RawTable::MetricsHistogram)).await,
        block_max(
            &s.ch,
            SourceTable::Raw(RawTable::MetricsExponentialHistogram),
        )
        .await,
    );
    insert_log(&client, tenant, "a body").await;
    insert_spans(&client, tenant).await;
    insert_metric_points(&client, tenant).await;

    let stream = ["synthetic.transcript".parse().expect("valid stream")];
    for (table, before) in [
        (RawTable::Logs, logs_before),
        (RawTable::Traces, traces_before),
        (RawTable::MetricsGauge, gauge_before),
        (RawTable::MetricsSum, sum_before),
        (RawTable::MetricsHistogram, histogram_before),
        (RawTable::MetricsExponentialHistogram, exponential_before),
    ] {
        let hi = block_max(&s.ch, SourceTable::Raw(table)).await;
        let blocks = BlockRange::new(before + 1, hi).expect("non-empty");
        let read =
            s.ch.read_raw(table, blocks, &stream, &|_| true, usize::MAX)
                .await
                .expect("reads")
                .expect("within the budget");
        let ours: Vec<_> = read
            .records
            .into_iter()
            .filter(|r| *r.tenant_id.as_uuid() == tenant)
            .collect();
        let [record] = ours.as_slice() else {
            panic!(
                "{table}: one record, the span with a malformed trace id and the sum and \
                 histograms with no temporality skipped, got {ours:?}"
            );
        };
        assert_eq!(
            record.host,
            Some(scry_schema::HostId::from_uuid(Uuid::from_u128(9)))
        );
        assert_eq!(
            record
                .harness_version
                .as_ref()
                .map(scry_schema::HarnessVersion::as_str),
            Some("1.2.3")
        );
        assert_eq!(record.raw_ref().table, table);
        match &record.signal {
            scry_pipeline::RawSignal::Log(log) => {
                assert_eq!((log.body.as_str(), log.trace_id.as_ref()), ("a body", None));
                assert_eq!(log.timestamp, time(5));
            }
            scry_pipeline::RawSignal::Span(span) => {
                assert_eq!(
                    (span.name.as_str(), span.duration_ns, span.events.len()),
                    ("span", 5, 1)
                );
                assert_eq!(span.parent_span_id, None);
                assert_eq!(
                    span.attributes.get("outcome").map(String::as_str),
                    Some("completed"),
                    "a repeated key keeps its last value"
                );
            }
            scry_pipeline::RawSignal::Metric(metric) => {
                assert_eq!(metric.time, time(5));
                let InsertedPoint {
                    name,
                    unit,
                    point,
                    value,
                    attribute: (key, attribute),
                } = inserted_point(table);
                assert_eq!(
                    (metric.name.as_str(), metric.unit.as_str(), metric.point),
                    (name, unit, point)
                );
                assert_eq!(metric.value, scry_schema::PointValue(value));
                assert_eq!(
                    metric.attributes.get(key).map(String::as_str),
                    Some(attribute)
                );
            }
        }
    }
}

/// Inserts one log of `tenant` on `stream` at `time(second)`, as a block of its own.
async fn insert_log_at(client: &clickhouse::Client, tenant: Uuid, stream: &str, second: u32) {
    client
        .query(
            "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes) \
             SELECT fromUnixTimestamp64Nano({ns:Int64}, 'UTC'), \
               map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String})",
        )
        .param("ns", time(second).timestamp_nanos_opt().expect("in range"))
        .param("tenant", tenant.to_string())
        .param("stream", stream)
        .execute()
        .await
        .expect("inserts a log");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn newest_times_cover_only_the_rows_in_the_block_range() {
    let s = stores().await;
    let client = raw_client(Some(&test_database()));
    let (ours, other) = (Uuid::from_u128(random()), Uuid::from_u128(random()));
    let logs = SourceTable::Raw(RawTable::Logs);

    // The newest rows of all, before and after the range.
    insert_log_at(&client, ours, "test.a", 9).await;
    let before = block_max(&s.ch, logs).await;
    insert_log_at(&client, ours, "test.a", 5).await;
    insert_log_at(&client, ours, "test.a", 7).await;
    insert_log_at(&client, ours, "test.b", 6).await;
    insert_log_at(&client, other, "test.a", 8).await;
    let hi = block_max(&s.ch, logs).await;
    insert_log_at(&client, ours, "test.b", 9).await;

    let blocks = BlockRange::new(before + 1, hi).expect("non-empty");
    let newest =
        s.ch.read_newest_times(RawTable::Logs, blocks)
            .await
            .expect("reads");
    let ours_and_other: BTreeMap<(Uuid, &str), DateTime<Utc>> = newest
        .iter()
        .filter(|((tenant, _), _)| [ours, other].contains(tenant.as_uuid()))
        .map(|((tenant, stream), &newest)| ((*tenant.as_uuid(), stream.as_str()), newest))
        .collect();
    assert_eq!(
        ours_and_other,
        BTreeMap::from([
            ((ours, "test.a"), time(7)),
            ((ours, "test.b"), time(6)),
            ((other, "test.a"), time(8)),
        ])
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn newest_times_read_each_raw_tables_time_column() {
    let s = stores().await;
    // A range above the head, so each read checks only that its time column exists.
    for &table in RawTable::ALL {
        let above = block_max(&s.ch, SourceTable::Raw(table)).await + 1;
        let blocks = BlockRange::new(above, above).expect("non-empty");
        s.ch.read_newest_times(table, blocks)
            .await
            .unwrap_or_else(|err| panic!("{table}: {err}"));
    }
}

/// Inserts into `table`, as one block, a row of `stream` per lag in `lags_ms`: its record at
/// `time(0)`, and its insert that many milliseconds after the record's time, a span's 2 s after.
async fn insert_late(client: &clickhouse::Client, table: RawTable, stream: &str, lags_ms: &[i64]) {
    let (duration_column, duration, record_time) = match table {
        RawTable::Traces => (", Duration", ", 2000000000", "t + toIntervalSecond(2)"),
        RawTable::Logs
        | RawTable::MetricsSum
        | RawTable::MetricsGauge
        | RawTable::MetricsHistogram
        | RawTable::MetricsExponentialHistogram
        | RawTable::MetricsSummary => ("", "", "t"),
    };
    let time_column = time_column(table);
    client
        .query(&format!(
            "INSERT INTO {table} ({time_column}{duration_column}, ResourceAttributes, InsertTime) \
             SELECT t{duration}, map('scry.stream', {{stream:String}}), \
               {record_time} + toIntervalMillisecond(lag) \
             FROM (SELECT fromUnixTimestamp64Nano({{ns:Int64}}, 'UTC') AS t, \
               arrayJoin({{lags:Array(Int64)}}) AS lag)"
        ))
        .param("ns", time(0).timestamp_nanos_opt().expect("in range"))
        .param("stream", stream)
        .param("lags", lags_ms)
        .execute()
        .await
        .expect("inserts rows");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn ingest_lag_is_each_rows_insert_less_its_records_time_per_stream() {
    let s = stores().await;
    let client = raw_client(Some(&test_database()));
    let base: String = random_name("lag");
    let (a, b) = (format!("{base}a"), format!("{base}b"));
    let streams = [a.as_str(), b.as_str()];
    let mut lag_heads = LagHeads::default();
    let heads = s.ch.read_heads().await.expect("reads the heads");
    assert_eq!(lag_heads.advance(&heads), []);

    // Logs of two streams, a span timed from its end, and a point of each metric kind.
    let inserts: [(RawTable, &str, &[i64]); 8] = [
        (RawTable::Logs, &a, &[100, 200, 300, 400]),
        (RawTable::Logs, &b, &[50]),
        (RawTable::Traces, &a, &[250]),
        (RawTable::MetricsSum, &a, &[1000]),
        (RawTable::MetricsGauge, &a, &[3000]),
        (RawTable::MetricsHistogram, &a, &[1500]),
        (RawTable::MetricsExponentialHistogram, &a, &[2000]),
        (RawTable::MetricsSummary, &a, &[2500]),
    ];
    for (table, stream, lags_ms) in inserts {
        insert_late(&client, table, stream, lags_ms).await;
    }

    let heads = s.ch.read_heads().await.expect("reads the heads");
    let mut lags = Vec::new();
    for blocks in lag_heads.advance(&heads) {
        let read = s.ch.read_ingest_lag(blocks).await;
        lags.extend(read.unwrap_or_else(|err| panic!("{}: {err}", blocks.table())));
    }
    lags.retain(|lag| streams.contains(&lag.stream.as_str()));
    let lag = |table, stream: &str, p50_ms, p95_ms, records| IngestLag {
        table,
        stream: stream.parse().expect("a valid stream"),
        p50_ms,
        p95_ms,
        records,
    };
    assert_eq!(
        lags,
        [
            lag(RawTable::Logs, &a, 300, 400, 4),
            lag(RawTable::Logs, &b, 50, 50, 1),
            lag(RawTable::Traces, &a, 250, 250, 1),
            lag(RawTable::MetricsSum, &a, 1000, 1000, 1),
            lag(RawTable::MetricsGauge, &a, 3000, 3000, 1),
            lag(RawTable::MetricsHistogram, &a, 1500, 1500, 1),
            lag(RawTable::MetricsExponentialHistogram, &a, 2000, 2000, 1),
            lag(RawTable::MetricsSummary, &a, 2500, 2500, 1),
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn ingest_lag_from_a_head_after_the_insert_time_column_reads_no_earlier_row() {
    let database = DedicatedDatabase::new("insert-time");
    let s = connect((*database).clone()).await;
    let client = raw_client(Some(&database));
    let insert_log = |timestamp: &'static str| {
        let sql = format!(
            "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes) \
             SELECT {timestamp}, map('scry.stream', 'test.lag')"
        );
        let client = client.clone();
        async move { client.query(&sql).execute().await.expect("inserts a log") }
    };

    // A row from before the table had the insert time, then the column.
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("migrates");
    let alter = async |change: &str| {
        let sql = format!("ALTER TABLE raw_otel_logs {change}");
        client.query(&sql).execute().await.expect("alters the logs");
    };
    alter("DROP COLUMN InsertTime").await;
    insert_log("toDateTime64('2026-01-02 03:04:05', 9)").await;
    alter("ADD COLUMN InsertTime DateTime64(9) DEFAULT now64(9)").await;

    // That row reads the time of the read as its insert time: a lag of months.
    let old_lags_ms: Vec<i64> = client
        .query(
            "SELECT toUnixTimestamp64Milli(InsertTime) - toUnixTimestamp64Milli(Timestamp) \
             FROM raw_otel_logs",
        )
        .fetch_all()
        .await
        .expect("reads the row");
    let [old_lag_ms] = old_lags_ms[..] else {
        panic!("one row: {old_lags_ms:?}");
    };
    assert!(old_lag_ms > 86_400_000, "{old_lag_ms}");

    // From the heads at that moment, as the server's first report takes them, only a row
    // inserted after them is read, 2 s late.
    let mut lag_heads = LagHeads::default();
    let heads = s.ch.read_heads().await.expect("reads the heads");
    assert_eq!(lag_heads.advance(&heads), []);
    insert_log("now64(9) - toIntervalSecond(2)").await;
    let heads = s.ch.read_heads().await.expect("reads the heads");
    let [blocks] = lag_heads.advance(&heads)[..] else {
        panic!("one table took a row");
    };
    let mut lags = s.ch.read_ingest_lag(blocks).await.expect("reads");
    lags.retain(|lag| lag.stream.as_str() == "test.lag");
    let [
        IngestLag {
            table: RawTable::Logs,
            p50_ms,
            records: 1,
            ..
        },
    ] = lags[..]
    else {
        panic!("one row: {lags:?}");
    };
    assert!((2000..60_000).contains(&p50_ms), "{p50_ms}");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_raw_partition_older_than_7_days_is_recompressed_with_zstd_6() {
    let database = DedicatedDatabase::new("raw-cold");
    let s = connect((*database).clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("migrates");
    let client = raw_client(Some(&database));

    // A declared codec stops the TTL's RECOMPRESS, so only the Delta-encoded columns keep one.
    let declared: Vec<(String, String, String)> = client
        .query(
            "SELECT table, name, compression_codec FROM system.columns \
             WHERE database = currentDatabase() AND startsWith(table, 'raw_') \
               AND compression_codec NOT IN ('', 'CODEC(Default)') \
               AND NOT startsWith(compression_codec, 'CODEC(Delta')",
        )
        .fetch_all()
        .await
        .expect("reads the codecs");
    assert_eq!(declared, []);

    // A row of each age in each table, each merged in its own day's partition. The 7 and 6 day
    // rows sit on either side of the TTL, so another interval fails one of them.
    let ages_days: [i64; 4] = [10, 7, 6, 0];
    let fetch_server_day = || async {
        client
            .query("SELECT toUInt16(today())")
            .fetch_one::<u16>()
            .await
            .expect("reads the date")
    };
    let first_day = fetch_server_day().await;
    for &table in RawTable::ALL {
        let time_column = time_column(table);
        client
            .query(&format!(
                "INSERT INTO {table} ({time_column}, ResourceAttributes) \
                 SELECT now64(9) - toIntervalDay(days), map('scry.stream', 'test.cold') \
                 FROM (SELECT arrayJoin({{days:Array(Int64)}}) AS days)"
            ))
            .param("days", ages_days.as_slice())
            .execute()
            .await
            .expect("inserts rows");
        client
            .query(&format!("OPTIMIZE TABLE {table} FINAL"))
            .execute()
            .await
            .expect("merges");
    }

    let codecs: Vec<(String, bool, String)> = client
        .query(
            "SELECT table, toDate(partition) <= today() - 7, default_compression_codec \
             FROM system.parts \
             WHERE active AND database = currentDatabase() AND startsWith(table, 'raw_') \
             ORDER BY 1, 2, 3",
        )
        .fetch_all()
        .await
        .expect("reads the parts");
    // A merge and the query above on either side of midnight disagree on the 6 day row.
    assert_eq!(
        fetch_server_day().await,
        first_day,
        "the test spanned the server's midnight: run it again"
    );
    // The TTL expires a partition once its date plus 7 days has begun.
    let mut expected: Vec<_> = RawTable::ALL
        .iter()
        .flat_map(|table| {
            ages_days.map(|days| {
                let cold = days >= 7;
                let codec = if cold { "ZSTD(6)" } else { "LZ4" };
                (table.to_string(), cold, codec.to_owned())
            })
        })
        .collect();
    expected.sort();
    assert_eq!(codecs, expected);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn ping_reaches_clickhouse() {
    let s = stores().await;
    assert!(s.ch.ping().await.is_ok());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn ping_reaches_postgres() {
    let s = stores().await;
    assert!(s.pg.ping().await.is_ok());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_time_zones_clickhouse_knows_are_its_iana_names() {
    let zones = stores().await.ch.read_time_zones().await.expect("reads");
    for zone in ["UTC", "America/Los_Angeles", "Asia/Kolkata"] {
        assert!(zones.iter().any(|z| z == zone), "{zone}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn clickhouse_memory_reads_its_use_under_the_cap_compose_sets() {
    let memory = stores()
        .await
        .ch
        .read_memory()
        .await
        .expect("reads")
        .expect("not refused");
    // deploy/compose.yaml's `max_server_memory_usage`, 3 GiB.
    assert_eq!(memory.limit_bytes, Some(3_221_225_472));
    assert!(memory.used_bytes > 0);
    assert!(memory.used_bytes < 3_221_225_472);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn every_raw_table_and_the_messages_keep_merged_away_parts_for_eight_minutes() {
    stores().await;
    let client = raw_client(Some(&test_database_for(&[core_migrations()])));
    let tables = schema(&client).await.tables;
    // A merge syncs no text index, and the messages have one.
    for name in RawTable::ALL
        .iter()
        .map(|raw| raw.as_str())
        .chain(["core_content_messages"])
    {
        let table = tables
            .iter()
            .find(|table| table.name == name)
            .expect("migrated");
        assert!(
            table.engine_full.contains("old_parts_lifetime = 480"),
            "{name}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_table_remembers_a_thousand_inserts_and_the_busiest_three_ten_thousand() {
    stores().await;
    let client = raw_client(Some(&test_database_for(&[core_migrations()])));
    let windowed: Vec<_> = schema(&client)
        .await
        .tables
        .into_iter()
        .filter_map(|table| {
            let (_, window) = table
                .engine_full
                .split_once("non_replicated_deduplication_window = ")?;
            let window = window.split(',').next()?.trim_end().to_owned();
            (window != "1000").then_some((table.name, window))
        })
        .collect();
    let ten_thousand = |table: &str| (table.to_owned(), "10000".to_owned());
    assert_eq!(
        windowed,
        [
            ten_thousand("core_link"),
            ten_thousand("core_pipeline_range"),
            ten_thousand("core_session_step"),
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn storage_reads_each_layers_data_parts_the_patch_bytes_and_postgres_its_size_and_pool() {
    // The parts other tests leave in the shared database would change the counts.
    let database = DedicatedDatabase::new("storage");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    // The migrations' record, merged into one part so no merge changes the counts.
    let client = raw_client(Some(&database));
    client
        .query("OPTIMIZE TABLE migrations FINAL")
        .execute()
        .await
        .expect("merges the record");
    // A background merge can still be retiring its inputs after FINAL returns.
    // Freeze just this database's fixture tables, including the patch measured below.
    for table in [
        "migrations",
        "raw_otel_logs",
        "core_session",
        "core_content_messages",
        "core_session_step",
    ] {
        client
            .query(&format!("SYSTEM STOP MERGES {table}"))
            .execute()
            .await
            .expect("stops merges");
    }
    tokio::time::timeout(Duration::from_secs(30), async {
        while client
            .query("SELECT count() FROM system.merges WHERE database = currentDatabase()")
            .fetch_one::<u64>()
            .await
            .expect("reads merges")
            != 0
        {
            // test-wait: poll for an already running merge to leave system.merges.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("existing merges finish");
    let empty = s.ch.read_storage().await.expect("reads");
    let layers: Vec<TableLayer> = empty.disk_bytes.keys().copied().collect();
    assert_eq!(
        (layers, empty.data_part_count),
        (vec![TableLayer::Other], 1)
    );

    // One data part in a raw table, one in a core table and one in a content table.
    let tenant = Uuid::from_u128(random());
    insert_log(&client, tenant, "a body").await;
    for table in ["core_session", "core_content_messages"] {
        client
            .query(&format!(
                "INSERT INTO {table} (tenant_id, event_id, ts) \
                 VALUES ({{tenant:UUID}}, 'e', '2026-01-02 03:04:05')"
            ))
            .param("tenant", tenant.to_string())
            .execute()
            .await
            .expect("inserts a row");
    }
    let storage = s.ch.read_storage().await.expect("reads");
    let layers: Vec<TableLayer> = storage.disk_bytes.keys().copied().collect();
    assert_eq!(
        layers,
        [
            TableLayer::Raw,
            TableLayer::Core,
            TableLayer::Content,
            TableLayer::Other
        ]
    );
    assert!(storage.disk_bytes.values().all(|&bytes| bytes > 0));
    assert_eq!((storage.data_part_count, storage.merge_count), (4, 0));
    assert_eq!(storage.patch_bytes_max, 0);
    assert!(
        storage.patch_limit_bytes.is_some(),
        "ClickHouse caps a table's patch bytes by default"
    );

    // A forced lightweight delete, as a consumer's of its superseded batches, writes a patch part.
    for sql in [
        "INSERT INTO core_session_step (tenant_id, session_id, event_id) \
         VALUES ({tenant:UUID}, 's', 'e')",
        "DELETE FROM core_session_step WHERE tenant_id = {tenant:UUID}",
    ] {
        client
            .query(sql)
            .with_setting("lightweight_delete_mode", "lightweight_update_force")
            .param("tenant", tenant.to_string())
            .execute()
            .await
            .expect("runs");
    }
    assert!(s.ch.read_storage().await.expect("reads").patch_bytes_max > 0);

    assert!(s.pg.read_database_bytes().await.expect("reads") > 0);
    let pool = s.pg.pool_usage();
    assert_eq!(pool.max, Postgres::POOL_SIZE);
    assert!((1..=Postgres::POOL_SIZE).contains(&pool.open));
    drop_databases(&database).await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_block_range_keeps_its_edges_through_a_merge() {
    // Lag counts every tenant's rows, and the merge rewrites the whole table: databases of its own.
    let database = DedicatedDatabase::new("range");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let client = raw_client(Some(&database));
    let tenant = Uuid::from_u128(random());
    let logs = SourceTable::Raw(RawTable::Logs);
    assert_eq!(head(&s.ch, logs).await.block_max, None, "no part, no head");
    insert_log(&client, tenant, "a body").await;
    let first_write_hi = block_max(&s.ch, logs).await;
    insert_log(&client, tenant, "b body").await;
    let second_write_hi = block_max(&s.ch, logs).await;

    let stream = ["synthetic.transcript".parse().expect("valid stream")];
    let (ch, stream) = (&s.ch, &stream);
    let bodies = |lo, hi| async move {
        let blocks = BlockRange::new(lo, hi).expect("non-empty");
        ch.read_raw(RawTable::Logs, blocks, stream, &|_| true, usize::MAX)
            .await
            .expect("reads")
            .expect("within the budget")
            .records
            .into_iter()
            .map(|r| match r.signal {
                scry_pipeline::RawSignal::Log(log) => log.body.as_str().to_owned(),
                scry_pipeline::RawSignal::Span(_) | scry_pipeline::RawSignal::Metric(_) => {
                    panic!("a span or metric point in the logs")
                }
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(bodies(1, first_write_hi).await, ["a body"]);
    assert_eq!(
        bodies(first_write_hi + 1, second_write_hi).await,
        ["b body"]
    );
    let lag = |done_hi, stop_hi| async move {
        ch.rows_after(logs, done_hi, stop_hi).await.expect("counts")
    };
    assert_eq!(
        [
            lag(0, Some(second_write_hi)).await,
            lag(0, Some(first_write_hi)).await,
            lag(first_write_hi, Some(second_write_hi)).await
        ],
        [2, 1, 1]
    );
    assert_eq!(lag(second_write_hi, None).await, 0);

    // The head comes from part metadata; it is the column's maximum before and after a merge.
    let scanned = || async {
        client
            .query("SELECT maxOrNull(_block_number) FROM raw_otel_logs")
            .fetch_one::<Option<u64>>()
            .await
            .expect("reads")
    };
    assert_eq!(scanned().await, Some(second_write_hi));

    // One part now spans both blocks; the part filter keeps a part that overlaps the range,
    // not only one inside it.
    client
        .query("OPTIMIZE TABLE raw_otel_logs FINAL")
        .execute()
        .await
        .expect("merges");
    let parts: u64 = client
        .query("SELECT uniqExact(_part) FROM raw_otel_logs")
        .fetch_one()
        .await
        .expect("reads");
    assert_eq!(parts, 1, "both logs in one part");
    assert_eq!(head(&s.ch, logs).await.block_max, scanned().await);
    assert_eq!(bodies(second_write_hi, second_write_hi).await, ["b body"]);
    assert_eq!(bodies(1, first_write_hi).await, ["a body"]);

    drop(s);
}

// By default a vertical merge writes one index granule per merged block and never joins small ones
// again, so each one-row insert would leave a granule that every later merge reads.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_days_small_metric_inserts_merge_into_whole_index_granules() {
    const INSERTS: u32 = 30;
    // The tables' settings change: databases of its own.
    let database = DedicatedDatabase::new("granules");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let client = raw_client(Some(&database));
    let run = async |sql: String| client.query(&sql).execute().await.expect(&sql);
    for table in ["raw_otel_metrics_sum", "raw_otel_metrics_gauge"] {
        run(format!(
            "ALTER TABLE {table} MODIFY SETTING min_bytes_for_wide_part = 0"
        ))
        .await;
        for minute in 0..INSERTS {
            run(format!(
                "INSERT INTO {table} (MetricName, TimeUnix, Value) \
                 SELECT 'dropped', toDateTime64('2026-01-02 03:{minute:02}:00', 9), 1"
            ))
            .await;
            run(format!("OPTIMIZE TABLE {table} FINAL")).await;
        }

        let (rows, marks): (u64, u64) = client
            .query(
                "SELECT sum(rows), sum(marks) FROM system.parts WHERE active \
                 AND database = currentDatabase() AND table = {table:String}",
            )
            .param("table", table)
            .fetch_one()
            .await
            .expect("reads the parts");
        assert_eq!(rows, u64::from(INSERTS), "{table}");
        assert!(marks <= 3, "{table}: {marks} marks for {rows} rows");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn raw_rows_read_in_block_order_from_a_part_sorted_otherwise() {
    // The merge rewrites the whole table: databases of its own.
    let database = DedicatedDatabase::new("order");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let client = raw_client(Some(&database));
    let tenant = Uuid::from_u128(random());
    // Three blocks of 30 rows with interleaved timestamps, the first block's last in each group
    // of three, so the merged part, sorted by timestamp, streams blocks 3, 2, 1, 3, 2, 1, ….
    // ClickHouse numbers a block's offsets in sort-key order, so each block's rows stream in
    // offset order, and only the offset key keeps them so through the unstable sort.
    let rows_per_block = 30;
    for (block, lag) in [("a", 2), ("b", 1), ("c", 0)] {
        client
            .query(&format!(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body) \
                 SELECT toDateTime64('2026-01-02 03:00:00', 9) + toIntervalSecond(number * 3 + {{lag:UInt64}}), \
                   {RESOURCE}, concat({{block:String}}, '-', leftPad(toString(number), 2, '0')) \
                 FROM numbers({{rows:UInt64}})"
            ))
            .param("tenant", tenant.to_string())
            .param("lag", lag)
            .param("block", block)
            .param("rows", rows_per_block)
            .execute()
            .await
            .expect("inserts a block of logs");
    }
    client
        .query("OPTIMIZE TABLE raw_otel_logs FINAL")
        .execute()
        .await
        .expect("merges");

    let hi = block_max(&s.ch, SourceTable::Raw(RawTable::Logs)).await;
    let stream = ["synthetic.transcript".parse().expect("valid stream")];
    let bodies = |records: &[scry_pipeline::RawRecord]| -> Vec<String> {
        records.iter().map(log_body).map(str::to_owned).collect()
    };
    let expected: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .flat_map(|block| (0..rows_per_block).map(move |row| format!("{block}-{row:02}")))
        .collect();
    let range =
        s.ch.read_raw(
            RawTable::Logs,
            BlockRange::new(1, hi).expect("non-empty"),
            &stream,
            &|_| true,
            usize::MAX,
        )
        .await
        .expect("reads")
        .expect("within the budget");
    assert_eq!(bodies(&range.records), expected);

    // A read of listed blocks orders its records the same way.
    let listed: Vec<u64> = (1..=hi).collect();
    let listed =
        s.ch.read_raw_blocks(
            RawTable::Logs,
            &listed,
            &stream,
            &ReadTimes::Any,
            &|_| true,
            usize::MAX,
        )
        .await
        .expect("reads")
        .expect("within the budget");
    assert_eq!(bodies(&listed.records), expected);

    drop(s);
}

// A link rule's raw lines are one file's lines in an offset range, read by the raw table's key,
// the block range and the paths its records name: a turn of more lines than one parameter
// could list reads whole, and no other file's or tenant's line comes with it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_files_lines_read_by_offset_range_whatever_their_count() {
    let database = DedicatedDatabase::new("file-range");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let client = raw_client(Some(&database));
    let (tenant, other) = (Uuid::from_u128(random()), Uuid::from_u128(random()));
    let insert = |tenant: Uuid, file: &'static str, lines: std::ops::Range<u64>| {
        let client = client.clone();
        async move {
            client
                .query(&format!(
                    "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body, LogAttributes) \
                     SELECT toDateTime64('2026-01-02 03:04:05', 9) + toIntervalMillisecond(number), \
                       {RESOURCE}, concat({{file:String}}, '-', toString(number)), \
                       map('scry.file', {{file:String}}, 'scry.offset', toString(number * 10)) \
                     FROM numbers({{first:UInt64}}, {{count:UInt64}})"
                ))
                .param("tenant", tenant.to_string())
                .param("file", file)
                .param("first", lines.start)
                .param("count", lines.end - lines.start)
                .execute()
                .await
                .expect("inserts a file's lines");
        }
    };
    // 8,200 lines of file `a` over two blocks, with file `b`'s lines and another tenant's lines of
    // a file of the same name in those blocks, each line read a millisecond after the one before.
    insert(tenant, "a", 0..4100).await;
    insert(tenant, "b", 0..50).await;
    insert(other, "a", 0..50).await;
    insert(tenant, "a", 4100..8200).await;
    let ends = positions(&client, tenant, &["a-1", "a-8199"]).await;
    let blocks = BlockRange::new(ends[0].block, ends[1].block).expect("a range");

    let stream: StreamName = "synthetic.transcript".parse().expect("valid stream");
    let tenant_id = TenantId::from_uuid(tenant);
    let window =
        s.ch.read_raw_file_window(tenant_id, &stream, &ends, &ends, blocks)
            .await
            .expect("reads")
            .expect("finds the end records");
    assert_eq!(paths(&window), ["a"]);
    assert_window_takes_paths_and_times_apart(&s.ch, &client, tenant, &stream, &window, blocks)
        .await;
    assert_window_reads_in_chunks(&s.ch, &client, tenant, &stream, &window).await;
    let range = FileRange {
        stream: &stream,
        paths: &window.paths,
        offsets: 10..=81_990,
    };
    for read_times in [ReadTimes::Any, ReadTimes::Within(window.read_times.clone())] {
        let read =
            s.ch.read_raw_file_range(tenant_id, &range, &read_times, blocks, usize::MAX)
                .await
                .expect("reads")
                .expect("within the budget");
        let mut offsets: Vec<u64> = read
            .records
            .iter()
            .map(|record| record.file_offset().expect("a file line"))
            .collect();
        offsets.sort_unstable();
        assert_eq!(
            offsets,
            (1..8200).map(|line| line * 10).collect::<Vec<_>>(),
            "{read_times:?}"
        );
        assert!(
            read.records
                .iter()
                .all(|record| log_body(record).starts_with("a-")),
            "only file `a`'s lines"
        );
    }
    assert_eq!(
        s.ch.read_raw_file_range(tenant_id, &range, &ReadTimes::Any, blocks, 0)
            .await
            .expect("reads")
            .map(|read| read.records.len()),
        None,
        "past its budget"
    );
    drop(s);
}

// Within its end records' read times, a file's range reads the same records as by its blocks
// alone, though other files' lines interleave with it at distinct read times and a merge has put
// every block in one part.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_files_range_in_a_merged_part_reads_the_same_within_its_read_times() {
    let database = DedicatedDatabase::new("file-window");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let client = raw_client(Some(&database));
    let tenant = Uuid::from_u128(random());
    // Four inserts a minute apart, each interleaving 100 lines of each of files `a`, `b` and `c`
    // one millisecond apart, so each file's lines run on from one insert to the next.
    for insert in 0..4_i64 {
        client
            .query(&format!(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body, LogAttributes) \
                 SELECT fromUnixTimestamp64Nano(toInt64({{start:Int64}} + number * 1000000)), \
                   {RESOURCE}, concat(file, '-', toString(line)), \
                   map('scry.file', file, 'scry.offset', toString(line * 10)) \
                 FROM (SELECT number, ['a', 'b', 'c'][number % 3 + 1] AS file, \
                    intDiv(number, 3) + {{first:UInt64}} AS line FROM numbers(300))"
            ))
            .param("tenant", tenant.to_string())
            .param("start", 1_767_323_045_000_000_000 + insert * 60_000_000_000)
            .param("first", u64::try_from(insert).expect("a small count") * 100)
            .execute()
            .await
            .expect("inserts the files' lines");
    }
    client
        .query("OPTIMIZE TABLE raw_otel_logs FINAL")
        .execute()
        .await
        .expect("merges the parts");
    let parts: u64 = client
        .query("SELECT count() FROM system.parts WHERE database = currentDatabase() AND table = 'raw_otel_logs' AND active")
        .fetch_one()
        .await
        .expect("reads the parts");
    assert_eq!(parts, 1, "one merged part");

    let ends = positions(&client, tenant, &["b-50", "b-350"]).await;
    let blocks = BlockRange::new(ends[0].block, ends[1].block).expect("a range");
    let stream: StreamName = "synthetic.transcript".parse().expect("valid stream");
    let tenant_id = TenantId::from_uuid(tenant);
    let window =
        s.ch.read_raw_file_window(tenant_id, &stream, &ends, &ends, blocks)
            .await
            .expect("reads")
            .expect("finds the end records");
    let range = FileRange {
        stream: &stream,
        paths: &window.paths,
        offsets: 500..=3500,
    };
    assert_eq!(paths(&window), ["b"]);
    let read = async |read_times| {
        let read =
            s.ch.read_raw_file_range(tenant_id, &range, &read_times, blocks, usize::MAX)
                .await
                .expect("reads")
                .expect("within the budget");
        read.records
            .iter()
            .map(scry_pipeline::RawRecord::raw_ref)
            .collect::<Vec<_>>()
    };
    let windowed = read(ReadTimes::Within(window.read_times.clone())).await;
    assert_eq!(windowed.len(), 301, "every line of the range");
    assert_eq!(windowed, read(ReadTimes::Any).await);
    drop(s);
}

/// Asserts that `window`, a window read of `tenant`'s file `a` by its end records, takes its paths
/// from the records named for them and its read times from the records named for those alone,
/// each line of files `a` and `b` read a millisecond after the one before.
async fn assert_window_takes_paths_and_times_apart(
    ch: &ClickHouse,
    client: &clickhouse::Client,
    tenant: Uuid,
    stream: &StreamName,
    window: &FileWindow,
    blocks: BlockRange,
) {
    let read_at = |line: i64| {
        Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
            .single()
            .expect("a valid time")
            + TimeDelta::milliseconds(line)
    };
    assert_eq!(
        window.read_times,
        read_at(1)..=read_at(8199),
        "the end records' read times"
    );
    let tenant_id = TenantId::from_uuid(tenant);
    let ends = positions(client, tenant, &["a-1", "a-8199"]).await;
    assert_eq!(
        ch.read_raw_file_window(tenant_id, stream, &ends, &[], blocks)
            .await
            .expect("reads"),
        None,
        "no record's time counts"
    );
    // The paths are the records' at the positions named for them, though a record whose time
    // counts is another file's.
    let other_file = positions(client, tenant, &["b-1"]).await;
    let named = ch
        .read_raw_file_window(tenant_id, stream, &ends[1..], &other_file, blocks)
        .await
        .expect("reads")
        .expect("finds the end records");
    assert_eq!(paths(&named), ["a"]);
    assert_eq!(
        named.read_times,
        read_at(1)..=read_at(1),
        "the read time of the other file's record alone"
    );
    let of_b = ch
        .read_raw_file_window(tenant_id, stream, &other_file, &ends, blocks)
        .await
        .expect("reads")
        .expect("finds the record");
    assert_eq!(
        paths(&of_b),
        ["b"],
        "the records whose times count name no path"
    );
}

/// Asserts that a window read of every line of `tenant`'s files `a` and `b`, more positions than
/// one parameter carries, with file `b`'s in a middle chunk, reads in chunks whose paths merge into
/// both, and takes `window`'s read times, those of its end records, from no other record. It
/// checks the merge, not the form field's cap, which these positions stay under.
async fn assert_window_reads_in_chunks(
    ch: &ClickHouse,
    client: &clickhouse::Client,
    tenant: Uuid,
    stream: &StreamName,
    window: &FileWindow,
) {
    let every_line: Vec<RawPosition> = client
        .query(
            "SELECT _block_number, _block_offset FROM raw_otel_logs \
             WHERE tenant_id = {tenant:UUID} ORDER BY _block_number, _block_offset",
        )
        .param("tenant", tenant.to_string())
        .fetch_all::<(u64, u64)>()
        .await
        .expect("reads the lines' positions")
        .into_iter()
        .map(|(block, offset)| RawPosition { block, offset })
        .collect();
    let every_block = BlockRange::new(
        every_line.first().expect("lines").block,
        every_line.last().expect("lines").block,
    )
    .expect("a range");
    let ends = positions(client, tenant, &["a-1", "a-8199"]).await;
    let whole = ch
        .read_raw_file_window(
            TenantId::from_uuid(tenant),
            stream,
            &every_line,
            &ends,
            every_block,
        )
        .await
        .expect("reads")
        .expect("finds the records");
    assert_eq!(paths(&whole), ["a", "b"]);
    assert_eq!(whole.read_times, window.read_times);
}

/// The paths a file window names.
fn paths(window: &FileWindow) -> Vec<&str> {
    window.paths.iter().map(HostPath::as_str).collect()
}

/// The block and block offset of `tenant`'s log with each of `bodies`, in their order.
async fn positions(client: &clickhouse::Client, tenant: Uuid, bodies: &[&str]) -> Vec<RawPosition> {
    let mut positions = Vec::new();
    for body in bodies {
        let (block, offset) = client
            .query(
                "SELECT _block_number, _block_offset FROM raw_otel_logs \
                 WHERE tenant_id = {tenant:UUID} AND Body = {body:String}",
            )
            .param("tenant", tenant.to_string())
            .param("body", *body)
            .fetch_one()
            .await
            .expect("reads a line's position");
        positions.push(RawPosition { block, offset });
    }
    positions
}

// A unit's context is its session's messages from the latest assistant message before it, that
// message first, or from the file's start when it has none; one more than the cap reads as over it.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_messages_since_the_last_assistant_read_whole_or_as_over_their_cap() {
    use scry_schema::MessageRole::{Assistant, User};

    let database = DedicatedDatabase::new("since-assistant");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = scry_schema::SessionId::from_bytes(random_bytes());
    let message = |offset: u64, role| {
        CoreRow::Message(Box::new(scry_schema::MessageRow {
            header: header(
                tenant,
                EventId::from_bytes(random_bytes()),
                "synthetic.transcript",
            ),
            session_id: session,
            turn_id: None,
            native_id: parsed(&format!("m-{offset}")),
            parent_event_id: None,
            role,
            is_injected: None,
            claude_code_is_sidechain: None,
            claude_code_is_api_error: None,
            claude_code_agent_id: None,
            source_offset: Some(offset),
            llm_call_id: None,
            withheld: None,
        }))
    };
    // Before the unit at 1000: a user line, the latest assistant line at 200, then three lines.
    let rows = vec![
        message(0, User),
        message(100, Assistant),
        message(200, Assistant),
        message(300, User),
        message(400, User),
        message(500, User),
        message(1000, User),
    ];
    write_rows(&s, rows).await;
    let offsets = |rows: Vec<CoreRow>| -> Vec<u64> {
        rows.iter()
            .map(|row| match row {
                CoreRow::Message(message) => message.source_offset.expect("an offset"),
                _ => unreachable!("only messages"),
            })
            .collect()
    };
    let read = |before, cap| {
        s.ch.read_messages_since_last_assistant(tenant, session, before, cap)
    };
    assert_eq!(
        read(1000, 4).await.expect("reads").map(offsets),
        Some(vec![200, 300, 400, 500])
    );
    assert_eq!(read(1000, 3).await.expect("reads").map(offsets), None);
    // Before the first assistant line, the context reaches back to the file's start.
    assert_eq!(
        read(100, 1000).await.expect("reads").map(offsets),
        Some(vec![0])
    );
    drop(s);
}

// A session's replay reads its listed blocks and holds only its own records.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_read_of_listed_blocks_holds_their_accepted_records_until_past_its_budget() {
    let database = DedicatedDatabase::new("listed");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let client = raw_client(Some(&database));
    let tenant = Uuid::from_u128(random());
    let mut blocks = Vec::new();
    for body in ["keep-1", "drop-2", "keep-3", "keep-4", "drop-5"] {
        insert_log(&client, tenant, body).await;
        blocks.push(block_max(&s.ch, SourceTable::Raw(RawTable::Logs)).await);
    }
    let stream = ["synthetic.transcript".parse().expect("valid stream")];
    let keep = |record: &scry_pipeline::RawRecord| log_body(record).starts_with("keep");
    let listed = [blocks[3], blocks[0], blocks[1]];

    // The third block isn't listed, and the second's record isn't kept.
    let read =
        s.ch.read_raw_blocks(
            RawTable::Logs,
            &listed,
            &stream,
            &ReadTimes::Any,
            &keep,
            usize::MAX,
        )
        .await
        .expect("reads")
        .expect("within the budget");
    assert_eq!(
        read.records.iter().map(log_body).collect::<Vec<_>>(),
        ["keep-1", "keep-4"]
    );

    // Every record the read streams counts against the budget, one `keep` rejects too, so a read
    // of many blocks that hold few of its records still gives up.
    let rejected = [blocks[1], blocks[4]];
    assert_eq!(
        s.ch.read_raw_blocks(
            RawTable::Logs,
            &rejected,
            &stream,
            &ReadTimes::Any,
            &keep,
            usize::MAX
        )
        .await
        .expect("reads")
        .map(|read| read.records),
        Some(Vec::new())
    );
    for listed in [&listed[..], &rejected] {
        assert_eq!(
            s.ch.read_raw_blocks(RawTable::Logs, listed, &stream, &ReadTimes::Any, &keep, 0)
                .await
                .expect("reads")
                .map(|read| read.records),
            None,
            "{listed:?}"
        );
    }
    // A single listed block is read whole, whatever the budget.
    let single =
        s.ch.read_raw_blocks(
            RawTable::Logs,
            &[blocks[0]],
            &stream,
            &ReadTimes::Any,
            &keep,
            0,
        )
        .await
        .expect("reads")
        .expect("read whole");
    assert_eq!(
        single.records.iter().map(log_body).collect::<Vec<_>>(),
        ["keep-1"]
    );

    drop(s);
}

// A replay step of many small reads bounds each by its blocks' times, which returns the same
// records without reading the merged part whole for each.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_read_of_listed_blocks_within_their_times_holds_the_same_records_from_fewer_rows() {
    let database = DedicatedDatabase::new("listed-times");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let client = raw_client(Some(&database));
    let tenant = Uuid::from_u128(random());
    // Blocks of two ClickHouse granules, hours apart, their rows a millisecond apart, but for the
    // second's last record, which came two hours late. The last block is another stream's.
    let rows_per_block = 16_384;
    let other_stream = RESOURCE.replace("synthetic.transcript", "synthetic.other");
    let mut blocks = Vec::new();
    for (hour, resource) in [
        (0, RESOURCE),
        (5, RESOURCE),
        (10, RESOURCE),
        (15, &other_stream),
    ] {
        client
            .query(&format!(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body) \
                 SELECT toDateTime64('2026-01-02 00:00:00.123456789', 9) \
                     + toIntervalHour({{hour:UInt8}}) \
                     + toIntervalHour(if({{hour:UInt8}} = 5 AND number + 1 = {{rows:UInt64}}, 2, 0)) \
                     + toIntervalMillisecond(number), \
                   {resource}, toString(number) \
                 FROM numbers({{rows:UInt64}})"
            ))
            .param("tenant", tenant.to_string())
            .param("hour", hour)
            .param("rows", rows_per_block)
            .execute()
            .await
            .expect("inserts a block of logs");
        blocks.push(block_max(&s.ch, SourceTable::Raw(RawTable::Logs)).await);
    }
    client
        .query("OPTIMIZE TABLE raw_otel_logs FINAL")
        .execute()
        .await
        .expect("merges");

    let stream = ["synthetic.transcript".parse().expect("valid stream")];
    let at = |hour: i64, row: i64| {
        Utc.timestamp_opt(1_767_312_000 + hour * 3600, 123_456_789)
            .single()
            .expect("an instant")
            + TimeDelta::milliseconds(row)
    };
    let last_row = i64::try_from(rows_per_block).expect("fits") - 1;
    let times =
        s.ch.read_block_times(RawTable::Logs, &blocks, &stream)
            .await
            .expect("reads the times");
    assert_eq!(
        times,
        BTreeMap::from([
            (blocks[0], at(0, 0)..=at(0, last_row)),
            (blocks[1], at(5, 0)..=at(7, last_row)),
            (blocks[2], at(10, 0)..=at(10, last_row)),
        ]),
        "the other stream's block has none"
    );

    let read = async |read_times: ReadTimes| {
        s.ch.read_raw_blocks(
            RawTable::Logs,
            &blocks[1..2],
            &stream,
            &read_times,
            &|_| true,
            usize::MAX,
        )
        .await
        .expect("reads")
        .expect("within the budget")
        .records
    };
    let bounded = read(ReadTimes::Within(times[&blocks[1]].clone())).await;
    assert_eq!(
        bounded.len(),
        usize::try_from(rows_per_block).expect("fits")
    );
    assert_eq!(bounded, read(ReadTimes::Any).await);

    let (bounded_rows, unbounded_rows): (u64, u64) = query_log(
        &client,
        OwnQueries::InDatabase(&database),
        "sumIf(read_rows, query LIKE '%fromUnixTimestamp64Nano(%'), \
         sumIf(read_rows, query NOT LIKE '%fromUnixTimestamp64Nano(%')",
        "type = 'QueryFinish' AND query LIKE 'SELECT _block_number AS block%'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert!(
        unbounded_rows >= 3 * rows_per_block,
        "every row of the stream, not {unbounded_rows} rows"
    );
    assert!(
        (rows_per_block..=2 * rows_per_block).contains(&bounded_rows),
        "the block's granules and at most their neighbours, not {bounded_rows} rows"
    );

    drop(s);
}

// A secret purge's find reads every row of its tenant in a range of raw blocks, and no other
// tenant's, within the read budget, and a single block whole.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_scan_of_raw_blocks_keeps_its_tenants_rows_alone_until_past_its_budget() {
    let database = DedicatedDatabase::new("scan");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let client = raw_client(Some(&database));
    let (tenant, other) = (Uuid::from_u128(random()), Uuid::from_u128(random()));
    let mut blocks = Vec::new();
    for (owner, body) in [(tenant, "ours-1"), (other, "theirs-2"), (tenant, "ours-3")] {
        insert_log(&client, owner, body).await;
        blocks.push(block_max(&s.ch, SourceTable::Raw(RawTable::Logs)).await);
    }
    let extent =
        s.ch.read_block_extent(RawTable::Logs)
            .await
            .expect("reads the parts")
            .expect("the logs have parts");
    assert_eq!((extent.lo(), extent.hi()), (blocks[0], blocks[2]));

    let body = |record: ScannedRecord| match record.text() {
        RecordTextView::Log { body, .. } => Some(body.to_owned()),
        RecordTextView::Span { .. } | RecordTextView::Metric { .. } => None,
    };
    let scan = async |range: BlockRange, budget_bytes| {
        s.ch.scan_raw(
            RawTable::Logs,
            range,
            TenantId::from_uuid(tenant),
            RawScan::Every,
            &body,
            budget_bytes,
        )
        .await
        .expect("scans")
        .map(|scan| {
            let mut kept = scan.records;
            kept.sort();
            kept
        })
    };
    assert_eq!(
        scan(extent, usize::MAX).await,
        Some(vec!["ours-1".to_owned(), "ours-3".to_owned()])
    );
    // Every row the read streams counts against the budget, and a single block is read whole,
    // whatever the budget.
    assert_eq!(scan(extent, 0).await, None);
    let single = BlockRange::new(blocks[0], blocks[0]).expect("one block");
    assert_eq!(scan(single, 0).await, Some(vec!["ours-1".to_owned()]));

    drop(s);
}

// A secret purge's gate reads the records of its tenant carrying a tag of its rule alone, wherever
// in the record the tag sits, and no other tenant's.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_scan_of_tagged_raw_keeps_its_tenants_records_with_a_tag_of_the_rule_alone() {
    let database = DedicatedDatabase::new("tagged");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let client = raw_client(Some(&database));
    let (tenant, other) = (Uuid::from_u128(random()), Uuid::from_u128(random()));
    let (ours, theirs) = ("test-tagged 0..4 body", "other-rule 0..4 body");

    // Each log's body and each span's `name` attribute names it; only `ours` is a tag's value of
    // the rule, and only under a `scry.secret.*` key.
    for (owner, name, key, value) in [
        (tenant, "tagged", "scry.secret.0", ours),
        (other, "another-tenants", "scry.secret.0", ours),
        (tenant, "another-rules", "scry.secret.0", theirs),
        (tenant, "untagged", "detail", ours),
    ] {
        client
            .query(&format!(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body, LogAttributes) \
                 SELECT toDateTime64('2026-01-02 03:04:05', 9), {RESOURCE}, {{name:String}}, \
                   map({{key:String}}, {{value:String}})"
            ))
            .param("tenant", owner.to_string())
            .param("name", name)
            .param("key", key)
            .param("value", value)
            .execute()
            .await
            .expect("inserts a log");
        client
            .query(&format!(
                "INSERT INTO raw_otel_traces (Timestamp, TraceId, SpanId, ParentSpanId, SpanName, \
                   StatusCode, ResourceAttributes, SpanAttributes, Duration, `Events.Timestamp`, \
                   `Events.Name`, `Events.Attributes`) \
                 SELECT toDateTime64('2026-01-02 03:04:05', 9), '0af7651916cd43dd8448eb211c80319c', \
                   'b7ad6b7169203331', '', 'span', 'Ok', {RESOURCE}, map('name', {{name:String}}), 5, \
                   [toDateTime64('2026-01-02 03:04:06', 9)], ['ev'], \
                   [map({{key:String}}, {{value:String}})]"
            ))
            .param("tenant", owner.to_string())
            .param("name", name)
            .param("key", key)
            .param("value", value)
            .execute()
            .await
            .expect("inserts a span tagged in its event alone");
    }

    let name = |record: ScannedRecord| match record.text() {
        RecordTextView::Log { body, .. } => Some(body.to_owned()),
        RecordTextView::Span { attributes, .. } => attributes.get("name").cloned(),
        RecordTextView::Metric { .. } => None,
    };
    let scan = async |table, range: BlockRange, budget_bytes| {
        s.ch.scan_raw(
            table,
            range,
            TenantId::from_uuid(tenant),
            RawScan::TaggedBy("test-tagged"),
            &name,
            budget_bytes,
        )
        .await
        .expect("reads the tagged records")
        .map(|read| read.records)
    };
    let tagged = Some(vec!["tagged".to_owned()]);
    for table in [RawTable::Logs, RawTable::Traces] {
        let extent =
            s.ch.read_block_extent(table)
                .await
                .expect("reads the parts")
                .expect("the table has parts");
        assert_eq!(scan(table, extent, usize::MAX).await, tagged, "{table}");
        // The budget bounds a tagged read too, and a single block, the tagged record's, the
        // first, is read whole, whatever the budget.
        assert_eq!(scan(table, extent, 0).await, None, "{table}");
        let first = BlockRange::new(extent.lo(), extent.lo()).expect("one block");
        assert_eq!(scan(table, first, 0).await, tagged, "{table}");
        // The blocks after it stream no row, so only ClickHouse's read limit refuses them.
        let rest = BlockRange::new(extent.lo() + 1, extent.hi()).expect("three blocks");
        assert_eq!(scan(table, rest, 0).await, None, "{table}");
        assert_eq!(scan(table, extent, 10_000).await, tagged, "{table}");
    }

    // The budget counts what ClickHouse reads to filter the rows, not just the rows it streams:
    // 20 untagged logs of about 4,000 bytes each, past the budget the four logs fit above.
    for _ in 0..20 {
        client
            .query(&format!(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body, LogAttributes) \
                 SELECT toDateTime64('2026-01-02 03:04:05', 9), {RESOURCE}, 'large', \
                   map('detail', repeat('x', 4000))"
            ))
            .param("tenant", tenant.to_string())
            .execute()
            .await
            .expect("inserts a large untagged log");
    }
    let extent =
        s.ch.read_block_extent(RawTable::Logs)
            .await
            .expect("reads the parts")
            .expect("the logs have parts");
    assert_eq!(scan(RawTable::Logs, extent, usize::MAX).await, tagged);
    assert_eq!(scan(RawTable::Logs, extent, 10_000).await, None);

    drop(s);
}

// A pass reads a range within the read budget, and a single block whole.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_range_read_holds_its_records_in_block_order_until_past_its_budget() {
    let database = DedicatedDatabase::new("range-budget");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let client = raw_client(Some(&database));
    let tenant = Uuid::from_u128(random());
    for body in ["1", "2", "3"] {
        insert_log(&client, tenant, body).await;
    }
    let hi = block_max(&s.ch, SourceTable::Raw(RawTable::Logs)).await;
    let stream = ["synthetic.transcript".parse().expect("valid stream")];
    let read = async |lo, budget_bytes| {
        let blocks = BlockRange::new(lo, hi).expect("non-empty");
        s.ch.read_raw(RawTable::Logs, blocks, &stream, &|_| true, budget_bytes)
            .await
            .expect("reads")
    };

    let whole = read(1, usize::MAX).await.expect("within the budget");
    assert_eq!(
        whole.records.iter().map(log_body).collect::<Vec<_>>(),
        ["1", "2", "3"]
    );

    // Every record it streams counts, so a budget of all but one byte gives up, and the whole
    // budget holds them all.
    assert!(read(1, whole.streamed_bytes - 1).await.is_none());
    let within = read(1, whole.streamed_bytes)
        .await
        .expect("within the budget");
    assert_eq!(within.records.len(), 3);

    // A single block is read whole, whatever the budget.
    let last = read(hi, 0).await.expect("one block is read whole");
    assert_eq!(last.records.iter().map(log_body).collect::<Vec<_>>(), ["3"]);

    drop(s);
}

/// Inserts one span of `tenant` with `events` span events of no name and no attributes, in a
/// block of its own.
async fn insert_span_with_empty_events(client: &clickhouse::Client, tenant: Uuid, events: u64) {
    client
        .query(&format!(
            "INSERT INTO raw_otel_traces (Timestamp, TraceId, SpanId, ParentSpanId, SpanName, StatusCode, \
               ResourceAttributes, Duration, `Events.Timestamp`, `Events.Name`, `Events.Attributes`) \
             SELECT toDateTime64('2026-01-02 03:04:05', 9), '0af7651916cd43dd8448eb211c80319c', \
               'b7ad6b7169203331', '', 'span', 'Ok', {RESOURCE}, 5, \
               arrayWithConstant({{events:UInt64}}, toDateTime64('2026-01-02 03:04:06', 9)), \
               arrayWithConstant({{events:UInt64}}, ''), \
               arrayWithConstant({{events:UInt64}}, CAST(map(), 'Map(String, String)'))"
        ))
        .param("tenant", tenant.to_string())
        .param("events", events)
        .execute()
        .await
        .expect("inserts a span");
}

// A span's events count against a read's budget even when they carry no text, so spans of many
// empty events can't hold more than the budget.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_read_of_listed_blocks_counts_each_span_event_against_its_budget() {
    let database = DedicatedDatabase::new("listed-events");
    let s = connect(database.clone()).await;
    migrate_clickhouse(&s.ch, &s.pg, &[core_migrations()], site_tenant())
        .await
        .expect("ClickHouse migrates");
    let client = raw_client(Some(&database));
    let tenant = Uuid::from_u128(random());
    let events = 1000;
    let mut blocks = Vec::new();
    for _ in 0..2 {
        insert_span_with_empty_events(&client, tenant, events).await;
        blocks.push(block_max(&s.ch, SourceTable::Raw(RawTable::Traces)).await);
    }
    let stream = ["synthetic.transcript".parse().expect("valid stream")];
    let keep = |_: &scry_pipeline::RawRecord| true;
    let read = async |budget_bytes| {
        s.ch.read_raw_blocks(
            RawTable::Traces,
            &blocks,
            &stream,
            &ReadTimes::Any,
            &keep,
            budget_bytes,
        )
        .await
        .expect("reads")
        .map(|read| read.records)
    };

    let spans = read(usize::MAX).await.expect("within the budget");
    let event_counts: Vec<usize> = spans
        .iter()
        .map(|record| match &record.signal {
            scry_pipeline::RawSignal::Span(span) => span.events.len(),
            scry_pipeline::RawSignal::Log(_) | scry_pipeline::RawSignal::Metric(_) => {
                panic!("a log or metric point in the traces")
            }
        })
        .collect();
    assert_eq!(event_counts, [1000, 1000]);

    // Far more than the spans' text, and less than their events take once read.
    let events = usize::try_from(events).expect("fits");
    assert_eq!(
        read(events * size_of::<scry_pipeline::RawSpanEvent>()).await,
        None
    );

    drop(s);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn session_ancestry_crosses_harnesses_and_filters_only_the_result() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let ids: [SessionId; 3] = [(); 3].map(|()| SessionId::from_bytes(random_bytes()));
    let rows = vec![
        root_session_row(tenant, ids[0], "synthetic.transcript"),
        child_session_row(tenant, ids[1], ids[0], "other.transcript"),
        child_session_row(tenant, ids[2], ids[1], "synthetic.transcript"),
    ];
    write_rows(&s, rows.clone()).await;

    let ancestors =
        s.ch.read_session_ancestors(tenant, ids[2])
            .await
            .expect("reads");
    assert_eq!(ancestors, [rows[1].clone(), rows[0].clone()]);
    let synthetic: ExtId = "synthetic".parse().expect("valid id");
    let below =
        s.ch.read_session_descendants(tenant, ids[0], &synthetic)
            .await
            .expect("reads");
    assert_eq!(below, [ids[2]]);
    for (of, related) in [
        (vec![ids[0]], vec![ids[1]]),
        (vec![ids[1]], vec![ids[0], ids[2]]),
        (vec![ids[0], ids[1]], vec![ids[2]]),
    ] {
        let related: BTreeSet<SessionId> = related.into_iter().collect();
        assert_eq!(
            s.ch.read_related_sessions(tenant, &of)
                .await
                .expect("reads"),
            Vec::from_iter(related),
            "{of:?}"
        );
    }

    let other_tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    assert_eq!(
        s.ch.read_session_ancestors(other_tenant, ids[2])
            .await
            .expect("reads"),
        []
    );

    // Stored parents that form a cycle end both walks instead of looping.
    let cycle: [SessionId; 2] = [(); 2].map(|()| SessionId::from_bytes(random_bytes()));
    let cycle_rows = vec![
        child_session_row(tenant, cycle[0], cycle[1], "synthetic.transcript"),
        child_session_row(tenant, cycle[1], cycle[0], "synthetic.transcript"),
    ];
    write_rows(&s, cycle_rows.clone()).await;
    let walks = async {
        let above =
            s.ch.read_session_ancestors(tenant, cycle[0])
                .await
                .expect("reads");
        let below =
            s.ch.read_session_descendants(tenant, cycle[0], &synthetic)
                .await
                .expect("reads");
        (above, below)
    };
    let (above, below) = tokio::time::timeout(Duration::from_secs(10), walks)
        .await
        .expect("a cycle ends the walks");
    assert_eq!(above, [cycle_rows[1].clone()]);
    assert_eq!(below, [cycle[1]]);
}

// The server caps one form field at 128 KiB, about 3,700 hex ids in one array parameter.
#[tokio::test]
#[ignore = "needs the services"]
async fn thousands_of_ids_are_checked_and_walked_in_chunks() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let root = SessionId::from_bytes(random_bytes());
    let children: Vec<SessionId> = (0..4500)
        .map(|_| SessionId::from_bytes(random_bytes()))
        .collect();
    let rows: Vec<CoreRow> =
        std::iter::once(root_session_row(tenant, root, "synthetic.transcript"))
            .chain(
                children
                    .iter()
                    .map(|&child| child_session_row(tenant, child, root, "synthetic.transcript")),
            )
            .collect();
    write_rows(&s, rows.clone()).await;

    assert_eq!(write_rows(&s, rows).await, 0);
    let synthetic: ExtId = "synthetic".parse().expect("valid id");
    let mut expected = children;
    expected.sort_unstable();
    assert_eq!(
        s.ch.read_session_descendants(tenant, root, &synthetic)
            .await
            .expect("reads"),
        expected
    );
}

/// `row` as `tenant`'s, with every id unchanged.
fn with_tenant(mut row: CoreRow, tenant: TenantId) -> CoreRow {
    let header = match &mut row {
        CoreRow::Session(r) => &mut r.header,
        CoreRow::SessionEnd(r) => &mut r.header,
        CoreRow::Turn(r) => &mut r.header,
        CoreRow::TurnEnd(r) => &mut r.header,
        CoreRow::LlmCall(r) => &mut r.header,
        CoreRow::LlmCallOtel(r) => &mut r.header,
        CoreRow::ClaudeCodeLlmCallEnd(r) => &mut r.header,
        CoreRow::ClaudeCodeLlmCallIteration(r) => &mut r.header,
        CoreRow::ClaudeCodeApiRequest(r) => &mut r.header,
        CoreRow::ContentClaudeCodeRequests(r) => &mut r.header,
        CoreRow::ClaudeCodeRequestPart(r) => &mut r.header,
        CoreRow::ContentClaudeCodeRequestParts(r) => &mut r.header,
        CoreRow::ClaudeCodeModelFallback(r) => &mut r.header,
        CoreRow::ClaudeCodeSpan(r) => &mut r.header,
        CoreRow::CodexLlmCallSpan(r) => &mut r.header,
        CoreRow::AntigravityGeneration(r) => &mut r.header,
        CoreRow::CodexTurnCost(r) => &mut r.header,
        CoreRow::CodexToolCallCell(r) => &mut r.header,
        CoreRow::CodexToolCallItem(r) => &mut r.header,
        CoreRow::SessionBilling(r) => &mut r.header,
        CoreRow::SessionOrchestrator(r) => &mut r.header,
        CoreRow::SessionHook(r) => &mut r.header,
        CoreRow::SessionEvent(r) => &mut r.header,
        CoreRow::Message(r) => &mut r.header,
        CoreRow::ContentMessages(r) => &mut r.header,
        CoreRow::ToolCall(r) => &mut r.header,
        CoreRow::ToolCallEnd(r) => &mut r.header,
        CoreRow::ToolCallDecision(r) => &mut r.header,
        CoreRow::ToolCallOtel(r) => &mut r.header,
        CoreRow::ToolCallShell(r) => &mut r.header,
        CoreRow::ContentToolIo(r) => &mut r.header,
        CoreRow::ContentToolResults(r) => &mut r.header,
        CoreRow::Wait(r) => &mut r.header,
        CoreRow::WaitEnd(r) => &mut r.header,
        CoreRow::HookRun(r) => &mut r.header,
        CoreRow::ClaudeCodeHookEventRun(r) => &mut r.header,
        CoreRow::ClaudeCodeToolHook(r) => &mut r.header,
        CoreRow::CodexToolHook(r) => &mut r.header,
        CoreRow::Compaction(r) => &mut r.header,
        CoreRow::Error(r) => &mut r.header,
        CoreRow::ContentErrors(r) => &mut r.header,
        CoreRow::ContentExtraFields(r) => &mut r.header,
        CoreRow::CallCopy(r) => &mut r.header,
        CoreRow::UncountedRecord(r) => &mut r.header,
        CoreRow::QuotaSample(r) => &mut r.header,
        CoreRow::ScryMetric(r) => &mut r.header,
        CoreRow::Host(r) => &mut r.header,
        CoreRow::SessionMetric(r) => &mut r.header,
        CoreRow::Artifact(r) => &mut r.header,
    };
    header.tenant_id = tenant;
    row
}

// Two tenants hold rows with the same ids; every read and check keeps to its own tenant.
#[tokio::test]
#[ignore = "needs the services"]
async fn tenants_with_equal_ids_never_see_each_others_rows() {
    let s = stores().await;
    let (a, b) = (
        TenantId::from_uuid(Uuid::from_u128(random())),
        TenantId::from_uuid(Uuid::from_u128(random())),
    );
    let UnitRows { unit, rows: rows_a } = every_table(a);
    let root = unit.session();
    let child = SessionId::from_bytes(random_bytes());
    let mut rows_b: Vec<CoreRow> = rows_a
        .iter()
        .cloned()
        .map(|row| with_tenant(row, b))
        .collect();
    rows_b.push(child_session_row(
        b,
        SessionId::from_bytes(random_bytes()),
        root,
        "synthetic.transcript",
    ));
    let mut written_a = rows_a.clone();
    written_a.push(child_session_row(a, child, root, "synthetic.transcript"));
    write_rows(&s, written_a).await;

    // B's rows are new, although A stores rows with the same ids.
    assert_eq!(write_rows(&s, rows_b.clone()).await, rows_b.len());

    let turn =
        s.ch.read_unit(a, unit, CoreTable::ALL)
            .await
            .expect("reads");
    assert_eq!(turn, turn_rows(&rows_a, unit));
    let session =
        s.ch.read_unit(a, Unit::Session(root), CoreTable::ALL)
            .await
            .expect("reads");
    assert_eq!(session, rows_a);
    let synthetic: ExtId = "synthetic".parse().expect("valid id");
    let below =
        s.ch.read_session_descendants(a, root, &synthetic)
            .await
            .expect("reads");
    assert_eq!(below, [child]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_linker_cursor_reads_core_rows_by_block() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let table = SourceTable::Core(CoreTable::LlmCall);
    let UnitRows { unit, rows } = every_table(tenant);
    let later = llm_call(
        tenant,
        unit.session(),
        TurnId::from_bytes(random_bytes()),
        3,
    );

    // Other tests write the table at the same time; each bound still falls between our writes.
    let before = block_max(&s.ch, table).await;
    write_rows(&s, rows.clone()).await;
    let first_write_hi = block_max(&s.ch, table).await;
    write_rows(&s, vec![later.clone()]).await;
    let second_write_hi = block_max(&s.ch, table).await;

    let ch = &s.ch;
    let read = |lo, hi| async move {
        ch.read_core(
            CoreTable::LlmCall,
            BlockRange::new(lo, hi).expect("non-empty"),
        )
        .await
        .expect("reads")
        .into_iter()
        .filter(|row| row.header().tenant_id == tenant)
        .collect::<Vec<_>>()
    };
    assert_eq!(read(before + 1, first_write_hi).await, [rows[4].clone()]);
    assert_eq!(
        read(first_write_hi + 1, second_write_hi).await,
        std::slice::from_ref(&later)
    );
    assert_eq!(
        read(before + 1, second_write_hi).await,
        [rows[4].clone(), later]
    );
}

/// Whether an enqueue reports that its unit ended.
enum Ended {
    Yes,
    No,
}

/// One turn's queue entry under a linker of its own.
struct Queue<'a> {
    stores: &'a Stores,
    tenant: TenantId,
    linker: LinkerId,
    session: SessionId,
    turn: TurnId,
}

impl Queue<'_> {
    fn unit(&self) -> Unit {
        Unit::Turn {
            session: self.session,
            turn: self.turn,
        }
    }

    async fn enqueue(&self, pass: CursorPass, seen_at: DateTime<Utc>, ended: Ended) {
        let entry = Enqueue {
            tenant_id: self.tenant,
            unit: self.unit(),
            seen_at,
            ended: matches!(ended, Ended::Yes),
        };
        self.stores
            .pg
            .enqueue(&self.linker, 1, pass, &[entry])
            .await
            .expect("enqueues");
    }

    async fn due(&self) -> Vec<QueueEntry> {
        self.stores
            .pg
            .due(
                &self.linker,
                1,
                time(59),
                SettleRule::Idle(Duration::from_secs(30)),
                usize::MAX,
                100,
            )
            .await
            .expect("reads")
    }

    async fn only_due(&self) -> QueueEntry {
        match self.due().await.as_slice() {
            [entry] => entry.clone(),
            other => panic!("expected one due entry, got {}", other.len()),
        }
    }

    async fn rows(&self) -> Vec<CoreRow> {
        self.stores
            .ch
            .read_unit(self.tenant, self.unit(), CoreTable::ALL)
            .await
            .expect("reads")
    }

    async fn settle(&self, entry: QueueEntry, rows: &[CoreRow]) {
        let inserted = self
            .stores
            .ch
            .insert_links(entry.settle(rows), &[])
            .await
            .expect("inserts");
        self.stores.pg.dequeue(inserted).await.expect("dequeues");
    }

    /// The newest batch's (`generation`, `unit_version`), of the highest linker version, then
    /// generation, then block.
    async fn newest(&self) -> (u64, u64) {
        raw_client(Some(&test_database()))
            .query(
                "SELECT generation, unit_version FROM core_link \
                 WHERE tenant_id = {tenant:UUID} AND linker = {linker:String} AND kind = 'batch' \
                 ORDER BY linker_version DESC, generation DESC, _block_number DESC LIMIT 1",
            )
            .param("tenant", self.tenant.to_string())
            .param("linker", self.linker.as_str())
            .fetch_one()
            .await
            .expect("a batch")
    }

    /// The highest `_block_number` of the batch at `generation`.
    async fn block_of(&self, generation: u64) -> u64 {
        raw_client(Some(&test_database()))
            .query(
                "SELECT max(_block_number) FROM core_link WHERE tenant_id = {tenant:UUID} \
                 AND linker = {linker:String} AND generation = {generation:UInt64}",
            )
            .param("tenant", self.tenant.to_string())
            .param("linker", self.linker.as_str())
            .param("generation", generation)
            .fetch_one()
            .await
            .expect("a block")
    }

    /// How many `core_link` rows the queue's tenant and linker hold.
    async fn link_row_count(&self) -> u64 {
        raw_client(Some(&test_database()))
            .query(
                "SELECT count() FROM core_link WHERE tenant_id = {tenant:UUID} \
                 AND linker = {linker:String}",
            )
            .param("tenant", self.tenant.to_string())
            .param("linker", self.linker.as_str())
            .fetch_one()
            .await
            .expect("a count")
    }

    /// How many batch header rows (`kind = 'batch'`) the queue's tenant and linker hold.
    async fn header_count(&self) -> u64 {
        raw_client(Some(&test_database()))
            .query(
                "SELECT count() FROM core_link WHERE tenant_id = {tenant:UUID} \
                 AND linker = {linker:String} AND kind = 'batch'",
            )
            .param("tenant", self.tenant.to_string())
            .param("linker", self.linker.as_str())
            .fetch_one()
            .await
            .expect("a count")
    }
}

async fn queue(s: &Stores) -> Queue<'_> {
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    let turn = TurnId::from_bytes(random_bytes());
    write_rows(s, vec![llm_call(tenant, session, turn, 1)]).await;
    Queue {
        stores: s,
        tenant,
        linker: random_name("l"),
        session,
        turn,
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_enqueue_during_a_settle_pass_keeps_the_entry_queued() {
    let s = stores().await;
    let q = queue(&s).await;
    q.enqueue(CursorPass::Live, time(10), Ended::Yes).await;
    let first = q.only_due().await;
    let rows = q.rows().await;

    // A row lands, and its enqueue follows, while the pass links.
    write_rows(&s, vec![llm_call(q.tenant, q.session, q.turn, 2)]).await;
    q.enqueue(CursorPass::Live, time(11), Ended::No).await;
    q.settle(first.clone(), &rows).await;

    let second = q.only_due().await;
    assert!(second.generation() > first.generation());
    assert!(second.ended(), "ended stays set across enqueues");
    let rows = q.rows().await;
    q.settle(second.clone(), &rows).await;
    assert_eq!(q.due().await, []);
    assert_eq!(q.newest().await, (second.generation(), 2));
}

// A settle pass holds the settle lock per entry, so a replay waits for the entry in flight, not
// the whole pass. An entry the pass read before a replay marked its session finds the mark when
// it asks for the lock, and one whose unit the replay then dequeued finds the entry gone: neither
// is linked.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_due_entry_is_settled_only_while_queued_and_while_no_replay_marks_its_session() {
    // Its own database, so the step it begins is its own run's.
    let database = DedicatedDatabase::new("settle-entry");
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let s = Stores {
        ch: clickhouse,
        pg: postgres,
    };
    let q = queue(&s).await;
    q.enqueue(CursorPass::Live, time(10), Ended::Yes).await;
    let entry = q.only_due().await;
    let settleable = async || {
        let hold =
            s.pg.lock_settle_entries(vec![entry.clone()])
                .await
                .expect("locks");
        let Some(hold) = hold else {
            return false;
        };
        assert_eq!(
            hold.entries(),
            std::slice::from_ref(&entry),
            "the hold keeps what it found"
        );
        hold.release().await.expect("releases");
        true
    };
    assert!(
        settleable().await,
        "queued, and no replay marks the session"
    );

    let run =
        s.pg.start_replay(&ReplayTrigger::All)
            .await
            .expect("starts");
    let step = ReplayStep::Session {
        tenant_id: q.tenant,
        harness: "claude-code".parse().expect("a valid kind"),
        session_id: q.session,
    };
    s.pg.list_steps(run.replay, &[step]).await.expect("lists");
    let begun = begin_one(&s.pg).await.expect("a step");
    assert!(!settleable().await, "a replay marks the session");

    s.pg.finish_steps(std::slice::from_ref(&begun))
        .await
        .expect("finishes");
    assert!(
        settleable().await,
        "the replay ended and the entry is still queued"
    );

    s.pg.dequeue_units(q.tenant, &q.linker, &[q.unit().id()])
        .await
        .expect("dequeues");
    assert!(!settleable().await, "the replay's relink removed the unit");
}

// A pass's hold on several entries keeps those still queued and of no session a replay marks, in
// the order given, wherever the others sit among them.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_settle_hold_keeps_only_the_settleable_entries_in_order() {
    // Its own database, so the step it begins is its own run's.
    let database = DedicatedDatabase::new("settle-entries");
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let s = Stores {
        ch: clickhouse,
        pg: postgres,
    };
    let queues = [
        queue(&s).await,
        queue(&s).await,
        queue(&s).await,
        queue(&s).await,
    ];
    let mut entries = Vec::new();
    for q in &queues {
        q.enqueue(CursorPass::Live, time(10), Ended::Yes).await;
        entries.push(q.only_due().await);
    }
    let [first, marked, dequeued, last] =
        <[QueueEntry; 4]>::try_from(entries).expect("four entries");

    // A replay marks the second entry's session, and the third entry leaves the queue.
    let run =
        s.pg.start_replay(&ReplayTrigger::All)
            .await
            .expect("starts");
    let step = ReplayStep::Session {
        tenant_id: marked.tenant_id(),
        harness: "claude-code".parse().expect("a valid kind"),
        session_id: marked.unit().session(),
    };
    s.pg.list_steps(run.replay, &[step]).await.expect("lists");
    begin_one(&s.pg).await.expect("a step");
    s.pg.dequeue_units(
        dequeued.tenant_id(),
        dequeued.linker(),
        &[dequeued.unit().id()],
    )
    .await
    .expect("dequeues");

    let kept = async |entries: &[&QueueEntry]| -> Vec<QueueEntry> {
        let entries = entries.iter().map(|&entry| entry.clone()).collect();
        let hold = s.pg.lock_settle_entries(entries).await.expect("locks");
        let Some(hold) = hold else {
            return Vec::new();
        };
        let kept = hold.entries().to_vec();
        hold.release().await.expect("releases");
        kept
    };
    assert_eq!(
        kept(&[&first, &marked, &dequeued, &last]).await,
        [first.clone(), last.clone()],
        "kept first and last"
    );
    assert_eq!(
        kept(&[&dequeued, &last, &marked]).await,
        std::slice::from_ref(&last),
        "kept between the others"
    );
    assert_eq!(kept(&[&marked, &dequeued]).await, []);
}

// A bulk batch's hold keeps the sessions no replay marks, in the order given, and holds off a
// replay's wait for the settle passes until it is released, so a replay that marks one of the
// batch's sessions waits for the batch before it rewrites the session's rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_bulk_hold_keeps_the_sessions_no_replay_marks_and_holds_off_a_replays_wait() {
    // Its own database, so the step it begins is its own run's.
    let database = DedicatedDatabase::new("bulk-hold");
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let s = Stores {
        ch: clickhouse,
        pg: postgres,
    };
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let [first, marked, last] = [(); 3].map(|()| SessionId::from_bytes(random_bytes()));

    // A replay marks the second session.
    let run =
        s.pg.start_replay(&ReplayTrigger::All)
            .await
            .expect("starts");
    let step = ReplayStep::Session {
        tenant_id: tenant,
        harness: "claude-code".parse().expect("a valid kind"),
        session_id: marked,
    };
    s.pg.list_steps(run.replay, &[step]).await.expect("lists");
    begin_one(&s.pg).await.expect("a step");

    assert!(
        s.pg.lock_bulk_sessions(tenant, &[marked])
            .await
            .expect("locks")
            .is_none(),
        "a replay marks the only session"
    );
    let hold =
        s.pg.lock_bulk_sessions(tenant, &[first, marked, last])
            .await
            .expect("locks")
            .expect("unmarked sessions");
    assert_eq!(hold.sessions(), [first, last], "kept first and last");

    let mut wait = std::pin::pin!(s.pg.wait_for_settle_passes());
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut wait)
            .await
            .is_err(),
        "a replay's wait waits for the hold"
    );
    hold.release().await.expect("releases");
    tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .expect("the wait ends once the hold is released")
        .expect("waits");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_busy_unit_settles_once_per_longest_wait_even_when_a_settle_is_superseded() {
    let s = stores().await;
    let q = queue(&s).await;
    let at = |second: i64| time(0) + TimeDelta::seconds(second);
    let (pg, linker) = (&s.pg, &q.linker);
    let due = |now| async move {
        pg.due(
            linker,
            1,
            now,
            SettleRule::IdleCapped {
                idle: Duration::from_secs(30),
                wait_max: Duration::from_secs(40),
            },
            usize::MAX,
            100,
        )
        .await
        .expect("reads")
    };

    // Rows keep arriving from 0 to 25: the longest wait, not the idle timeout, makes it due.
    q.enqueue(CursorPass::Live, at(0), Ended::No).await;
    q.enqueue(CursorPass::Live, at(25), Ended::No).await;
    assert_eq!(due(at(39)).await, [], "before the longest wait");
    let [read] = due(at(40)).await.try_into().expect("one due entry");
    let rows = q.rows().await;

    // A row lands while the settle runs, so the entry stays, waiting from the newest row the
    // settle read rather than from its first enqueue.
    q.enqueue(CursorPass::Live, at(41), Ended::No).await;
    q.settle(read, &rows).await;
    assert_eq!(due(at(64)).await, [], "the wait restarted at 25");
    assert_eq!(due(at(65)).await.len(), 1, "40 seconds after 25");
}

// A due read takes at most its limit of entries, live ones first and each group oldest first by
// its first enqueue, which a later enqueue doesn't move.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_due_read_takes_its_limit_of_the_oldest_entries_live_first() {
    let s = stores().await;
    let (tenant, linker) = (
        TenantId::from_uuid(Uuid::from_u128(random())),
        random_name("l"),
    );
    let [first, second, third, backfill] =
        [(); 4].map(|()| Unit::Session(SessionId::from_bytes(random_bytes())));
    let enqueue = |unit, second, pass| {
        let (pg, linker) = (&s.pg, &linker);
        async move {
            let entry = Enqueue {
                tenant_id: tenant,
                unit,
                seen_at: time(second),
                ended: true,
            };
            pg.enqueue(linker, 1, pass, &[entry])
                .await
                .expect("enqueues");
        }
    };
    enqueue(backfill, 0, CursorPass::Backfill).await;
    enqueue(first, 1, CursorPass::Live).await;
    enqueue(second, 2, CursorPass::Live).await;
    enqueue(third, 3, CursorPass::Live).await;
    enqueue(first, 4, CursorPass::Live).await;
    let due = |limit| {
        let (pg, linker) = (&s.pg, &linker);
        async move {
            pg.due(
                linker,
                1,
                time(59),
                SettleRule::Idle(Duration::ZERO),
                limit,
                10,
            )
            .await
            .expect("reads")
            .into_iter()
            .map(|entry| entry.unit())
            .collect::<Vec<_>>()
        }
    };
    assert_eq!(due(2).await, [first, second]);
    assert_eq!(due(10).await, [first, second, third, backfill]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn recent_due_sessions_get_a_share_without_displacing_the_oldest_or_retrying_a_failure() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let linker = random_name("l");
    let units = [(); 7].map(|()| Unit::Session(SessionId::from_bytes(random_bytes())));
    let active = |unit, second| Enqueue {
        tenant_id: tenant,
        unit,
        seen_at: time(second),
        ended: false,
    };
    let ended = |unit, second| Enqueue {
        ended: true,
        ..active(unit, second)
    };
    // The busy session reaches its maximum wait but has the newest activity of any due entry.
    s.pg.enqueue(&linker, 1, CursorPass::Live, &[active(units[5], 5)])
        .await
        .expect("queues the busy session");
    let entries = [
        ended(units[0], 1),
        ended(units[1], 2),
        ended(units[2], 3),
        ended(units[3], 4),
        ended(units[4], 41),
        active(units[5], 43),
        active(units[6], 44),
    ];
    s.pg.enqueue(&linker, 1, CursorPass::Live, &entries)
        .await
        .expect("queues");
    let due = async || {
        s.pg.due(
            &linker,
            1,
            time(45),
            SettleRule::IdleCapped {
                idle: Duration::from_secs(10),
                wait_max: Duration::from_secs(20),
            },
            4,
            1,
        )
        .await
        .expect("reads")
    };
    let selected = due().await;
    let chosen = |rows: &[QueueEntry]| rows.iter().map(QueueEntry::unit).collect::<Vec<_>>();
    assert_eq!(chosen(&selected), [units[0], units[1], units[2], units[5]]);
    s.pg.postpone(&selected[3], time(45))
        .await
        .expect("postpones");
    assert_eq!(
        chosen(&due().await),
        [units[0], units[1], units[2], units[4]]
    );
}

// A session consumer's entry waits while its session has a due entry of the source consumer
// queued (ended, a backfill entry, idle, or first queued its longest wait ago), or an ended entry
// of another linker, until its own longest wait, a backfill entry included. Its fellow consumers'
// entries, a source entry not yet due, a linker's entry still waiting out its idle time and
// another tenant's entries hold it back no more than another session's entries do.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_consumers_entry_waits_for_its_sessions_inputs() {
    let s = stores().await;
    let [tenant, elsewhere] = [(); 2].map(|()| TenantId::from_uuid(Uuid::from_u128(random())));
    let [facts, call_lines, steps, linker]: [&'static LinkerId; 4] =
        [(); 4].map(|()| &*Box::leak(Box::new(random_name("l"))));
    let exempt: &'static [LinkerId] =
        Box::leak(Box::new([call_lines.clone(), facts.clone(), steps.clone()]));
    let rule = SettleRule::AfterInputs {
        idle: Duration::from_secs(60),
        wait_max: Duration::from_secs(300),
        inputs: SessionInputs {
            source: call_lines,
            source_idle: Duration::from_secs(60),
            source_wait_max: Duration::from_secs(100),
            exempt,
        },
    };
    // `idle`'s lines keep arriving, `linked`'s turn ended, `ended`'s lines ended, `backfill`'s
    // lines are a backfill's, and `free` has only entries that hold nothing.
    let [idle, linked, ended, backfill, free] =
        [(); 5].map(|()| SessionId::from_bytes(random_bytes()));
    let turn = |session| Unit::Turn {
        session,
        turn: TurnId::from_bytes(random_bytes()),
    };
    let at = |second: i64| time(0) + TimeDelta::seconds(second);
    let enqueue = |tenant, linker: &'static LinkerId, unit, second, ended, pass| {
        let pg = &s.pg;
        async move {
            let entry = Enqueue {
                tenant_id: tenant,
                unit,
                seen_at: at(second),
                ended,
            };
            pg.enqueue(linker, 1, pass, &[entry])
                .await
                .expect("enqueues");
        }
    };
    let due = |now| {
        let pg = &s.pg;
        async move {
            pg.due(facts, 1, at(now), rule, usize::MAX, 10)
                .await
                .expect("reads")
                .into_iter()
                .map(|entry| entry.unit())
                .collect::<Vec<_>>()
        }
    };
    let (live, back) = (CursorPass::Live, CursorPass::Backfill);
    for (session, pass) in [
        (idle, live),
        (linked, back),
        (ended, live),
        (backfill, live),
        (free, live),
    ] {
        enqueue(tenant, facts, Unit::Session(session), 0, true, pass).await;
    }
    enqueue(tenant, linker, turn(linked), 1, true, live).await;
    enqueue(tenant, linker, turn(free), 1, false, live).await;
    let [idle, linked, ended, backfill, free] =
        [idle, linked, ended, backfill, free].map(Unit::Session);
    enqueue(tenant, call_lines, idle, 1, false, live).await;
    enqueue(tenant, call_lines, ended, 1, true, live).await;
    enqueue(tenant, call_lines, backfill, 1, false, back).await;
    enqueue(tenant, steps, free, 1, true, live).await;
    enqueue(elsewhere, call_lines, free, 1, true, live).await;
    assert_eq!(
        due(10).await,
        [idle, free],
        "each session waits for its own due inputs"
    );
    assert_eq!(due(61).await, [free], "a source entry past its idle time");

    enqueue(tenant, call_lines, idle, 80, false, live).await;
    assert_eq!(
        due(90).await,
        [idle, free],
        "a source entry whose rows keep arriving, before its longest wait"
    );
    assert_eq!(due(101).await, [free], "and past it");
    assert_eq!(
        due(299).await,
        [free],
        "before the entry's own longest wait"
    );
    assert_eq!(
        due(300).await,
        [idle, ended, backfill, free, linked],
        "first queued its longest wait ago"
    );
}

// At 50 sessions every 15 seconds the tail of a replay is still queued after five minutes.
// A replay's linker queues all three consumers on the live pass with the same timestamp.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_deep_replay_stores_facts_and_steps_only_after_the_call_lines() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let [lines, facts, steps]: [&'static LinkerId; 3] =
        [(); 3].map(|()| &*Box::leak(Box::new(random_name("l"))));
    let idle = Duration::from_secs(60);
    let wait_max = Duration::from_secs(300);
    let rule = SettleRule::AfterInputs {
        idle,
        wait_max,
        inputs: SessionInputs {
            source: lines,
            source_idle: idle,
            source_wait_max: wait_max,
            exempt: Box::leak(Box::new([lines.clone(), facts.clone(), steps.clone()])),
        },
    };
    let at = |second| time(0) + TimeDelta::seconds(second);
    let entries: Vec<_> = (0..1_051)
        .map(|_| Enqueue {
            tenant_id: tenant,
            unit: Unit::Session(SessionId::from_bytes(random_bytes())),
            seen_at: at(0),
            ended: false,
        })
        .collect();
    let units: Vec<_> = entries.iter().map(|entry| entry.unit.id()).collect();
    let inputs = async |second| {
        let source = SettleRule::IdleCapped { idle, wait_max };
        s.pg.due(lines, 1, at(second), source, 50, 50)
            .await
            .expect("reads a page of call lines")
    };
    let due = async |consumer, second| {
        s.pg.due(consumer, 1, at(second), rule, 50, 50)
            .await
            .expect("reads a page of sessions")
            .into_iter()
            .map(|entry| entry.unit())
            .collect::<BTreeSet<_>>()
    };

    for pass in [CursorPass::Live, CursorPass::Backfill] {
        for consumer in [lines, facts, steps] {
            s.pg.enqueue(consumer, 1, pass, &entries)
                .await
                .expect("queues the backlog");
        }
        for consumer in [facts, steps] {
            assert!(due(consumer, 300).await.is_empty());
        }

        // Only the sessions of the first call lines page can settle. All timestamps tie.
        let first = inputs(300).await;
        assert_eq!(first.len(), 50);
        let settled: BTreeSet<_> = first.iter().map(QueueEntry::unit).collect();
        let ids: Vec<_> = settled.iter().map(|unit| unit.id()).collect();
        s.pg.dequeue_units(tenant, lines, &ids)
            .await
            .expect("removes the first page of call lines");
        for consumer in [facts, steps] {
            assert_eq!(due(consumer, 315).await, settled);
            s.pg.dequeue_units(tenant, consumer, &ids)
                .await
                .expect("removes the settled sessions");
            assert!(due(consumer, 315).await.is_empty());
        }

        // An isolated failure releases just its session, even after another full wait.
        let second = inputs(315).await;
        let [failed, busy, new_call, ..] = second.as_slice() else {
            panic!("a second page of inputs");
        };
        s.pg.postpone(failed, at(315)).await.expect("postpones");
        for consumer in [facts, steps] {
            assert_eq!(due(consumer, 315).await, BTreeSet::from([failed.unit()]));
            assert_eq!(due(consumer, 615).await, BTreeSet::from([failed.unit()]));
        }

        // A live enqueue on either side keeps the longest wait for a busy session.
        for (consumer, input) in [(lines, new_call), (facts, busy), (steps, busy)] {
            let row = Enqueue {
                tenant_id: tenant,
                unit: input.unit(),
                seen_at: at(620),
                ended: false,
            };
            s.pg.enqueue(consumer, 1, CursorPass::Live, &[row])
                .await
                .expect("queues a live row");
        }
        for consumer in [facts, steps] {
            assert_eq!(
                due(consumer, 620).await,
                BTreeSet::from([busy.unit(), new_call.unit(), failed.unit()])
            );
        }
        for consumer in [lines, facts, steps] {
            s.pg.dequeue_units(tenant, consumer, &units)
                .await
                .expect("removes this pass's backlog");
        }
    }
}

// An enqueue whose upsert is in flight when its entry is dequeued is waited for, so the entry
// stays, waiting from the newest row the settle read rather than from its first enqueue.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_dequeue_waits_for_an_enqueue_in_flight() {
    let s = stores().await;
    let q = queue(&s).await;
    let at = |second: i64| time(0) + TimeDelta::seconds(second);
    let (pg, linker) = (&s.pg, &q.linker);
    let due = |now| async move {
        pg.due(
            linker,
            1,
            now,
            SettleRule::IdleCapped {
                idle: Duration::from_secs(30),
                wait_max: Duration::from_secs(40),
            },
            usize::MAX,
            100,
        )
        .await
        .expect("reads")
    };
    q.enqueue(CursorPass::Live, at(0), Ended::No).await;
    q.enqueue(CursorPass::Live, at(25), Ended::No).await;
    let [read] = due(at(40)).await.try_into().expect("one due entry");
    let rows = q.rows().await;

    // The upsert of an enqueue at 41, not yet committed when the dequeue starts.
    let mut conn = pg_connection(s.pg.database().as_str()).await;
    let mut enqueue = conn.begin().await.expect("begins");
    sqlx::query(
        "UPDATE link_queue SET last_seen_at = $3, generation = nextval('link_queue_generation') \
         WHERE tenant_id = $1 AND linker = $2",
    )
    .bind(q.tenant.as_uuid())
    .bind(q.linker.as_str())
    .bind(at(41))
    .execute(&mut *enqueue)
    .await
    .expect("upserts");
    let mut watcher = pg_connection(s.pg.database().as_str()).await;
    let commit = async {
        let blocked = async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() \
                   AND wait_event_type = 'Lock' AND query LIKE '%link_queue%')",
            )
            .fetch_one(&mut watcher)
            .await
            .expect("reads the activity")
            {
                // test-wait: poll the database session until the deadline.
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(30), blocked)
            .await
            .expect("the dequeue waits for the upsert");
        enqueue.commit().await.expect("commits");
    };
    tokio::join!(q.settle(read, &rows), commit);
    assert_eq!(due(at(64)).await, [], "the wait restarted at 25");
    assert_eq!(due(at(65)).await.len(), 1, "40 seconds after 25");
}

// A sessions' settle pass draws a generation only for one tenant's sessions of one consumer
// version, the set one statement stores.
#[tokio::test]
#[ignore = "needs the services"]
async fn only_one_tenants_session_entries_draw_a_sessions_settle_pass() {
    let s = stores().await;
    let consumer: LinkerId = scry_query::CALL_LINES_CONSUMER.parse().expect("a valid id");
    let version = scry_query::CALL_LINES_VERSION;
    let (q, elsewhere) = (queue(&s).await, queue(&s).await);
    let only_due = async |tenant: TenantId| -> QueueEntry {
        let due =
            s.pg.due(
                &consumer,
                version,
                time(59),
                SettleRule::Idle(Duration::ZERO),
                usize::MAX,
                100,
            )
            .await
            .expect("reads");
        let [entry] = due
            .into_iter()
            .filter(|entry| entry.tenant_id() == tenant)
            .collect::<Vec<_>>()
            .try_into()
            .expect("one entry");
        entry
    };
    let enqueue = async |tenant: TenantId, unit: Unit| {
        let entry = Enqueue {
            tenant_id: tenant,
            unit,
            seen_at: time(10),
            ended: true,
        };
        s.pg.enqueue(&consumer, version, CursorPass::Live, &[entry])
            .await
            .expect("enqueues");
    };
    let refused = async |entries: Vec<QueueEntry>| {
        matches!(
            s.pg.draw_sessions_settle_pass(entries).await,
            Err(DrawSessionsSettlePassError::NotOneTenantsSessions)
        )
    };

    assert!(refused(Vec::new()).await, "no entry");

    // A turn isn't a session.
    enqueue(q.tenant, q.unit()).await;
    assert!(refused(vec![only_due(q.tenant).await]).await, "a turn");

    s.pg.dequeue_units(q.tenant, &consumer, &[q.turn.into()])
        .await
        .expect("dequeues");
    enqueue(q.tenant, Unit::Session(q.session)).await;
    enqueue(elsewhere.tenant, Unit::Session(elsewhere.session)).await;
    let (session, other_tenants) = (only_due(q.tenant).await, only_due(elsewhere.tenant).await);
    assert!(
        refused(vec![session.clone(), other_tenants]).await,
        "two tenants' sessions"
    );
    let pass =
        s.pg.draw_sessions_settle_pass(vec![session.clone()])
            .await
            .expect("draws");
    assert_eq!(pass.batch().sessions(), [q.session], "a session");
}

// A batch stored outside the queue at a generation holds the rows its linker's entries for its
// sessions name only when they were queued before that generation was drawn.
#[tokio::test]
#[ignore = "needs the services"]
async fn dequeuing_superseded_entries_takes_only_the_linkers_listed_sessions_queued_before() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let (linker, other): (LinkerId, LinkerId) = (random_name("l"), random_name("l"));
    let [older, newer, unlisted] = [(); 3].map(|()| SessionId::from_bytes(random_bytes()));
    let enqueue = |linker: &LinkerId, session| {
        let (pg, linker) = (&s.pg, linker.clone());
        async move {
            let entry = Enqueue {
                tenant_id: tenant,
                unit: Unit::Session(session),
                seen_at: time(10),
                ended: true,
            };
            pg.enqueue(&linker, 1, CursorPass::Live, &[entry])
                .await
                .expect("enqueues");
        }
    };
    let queued = |linker: &LinkerId| {
        let (pg, linker) = (&s.pg, linker.clone());
        async move {
            pg.due(
                &linker,
                1,
                time(59),
                SettleRule::Idle(Duration::ZERO),
                usize::MAX,
                100,
            )
            .await
            .expect("reads")
            .into_iter()
            .filter(|entry| entry.tenant_id() == tenant)
            .map(|entry| entry.unit())
            .collect::<BTreeSet<Unit>>()
        }
    };

    // Entries queued before the batch's generation is drawn, then one after.
    enqueue(&linker, older).await;
    enqueue(&other, older).await;
    enqueue(&linker, unlisted).await;
    let generation = s.pg.draw_generation().await.expect("draws");
    enqueue(&linker, newer).await;

    s.pg.dequeue_superseded(tenant, &linker, &[older, newer], generation)
        .await
        .expect("dequeues");
    assert_eq!(
        queued(&linker).await,
        BTreeSet::from([Unit::Session(newer), Unit::Session(unlisted)]),
        "the listed session queued before goes; one queued after, or not listed, stays"
    );
    assert_eq!(
        queued(&other).await,
        BTreeSet::from([Unit::Session(older)]),
        "another linker's entry stays"
    );
}

// A failed try returns its step to pending with the session's rows maybe swapped in part, so the
// session's entry waits until the step is done, as it does while the step replays; a step no
// try has begun holds nothing back.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_sessions_entry_waits_until_a_begun_replay_step_of_it_is_done() {
    let database = DedicatedDatabase::new("link-wait");
    let s = connect((*database).clone()).await;
    let q = Queue {
        stores: &s,
        tenant: TenantId::from_uuid(Uuid::from_u128(random())),
        linker: random_name("l"),
        session: SessionId::from_bytes(random_bytes()),
        turn: TurnId::from_bytes(random_bytes()),
    };
    q.enqueue(CursorPass::Live, time(10), Ended::Yes).await;
    let run =
        s.pg.start_replay(&ReplayTrigger::All)
            .await
            .expect("starts");
    let step = ReplayStep::Session {
        tenant_id: q.tenant,
        harness: "claude-code".parse().expect("a valid kind"),
        session_id: q.session,
    };
    s.pg.list_steps(run.replay, &[step]).await.expect("lists");
    assert_eq!(q.due().await.len(), 1, "a step no try has begun");

    let begun = begin_one(&s.pg).await.expect("a step");
    assert_eq!(q.due().await, [], "replaying");
    s.pg.fail_steps(std::slice::from_ref(&begun), "cannot swap")
        .await
        .expect("fails");
    assert_eq!(q.due().await, [], "back to pending after a failed try");
    let retried = begin_one(&s.pg).await.expect("a step");
    s.pg.finish_steps(std::slice::from_ref(&retried))
        .await
        .expect("finishes");
    assert_eq!(q.due().await.len(), 1, "done");
}

// The second pass links what the first didn't, so only the batch's token, not its content,
// makes the two count once.
#[tokio::test]
#[ignore = "needs the services"]
async fn two_passes_on_one_generation_store_one_batch() {
    let s = stores().await;
    let q = queue(&s).await;
    q.enqueue(CursorPass::Live, time(10), Ended::Yes).await;
    let entry = q.only_due().await;
    let rows = q.rows().await;
    let link = Link::Edge {
        kind: EdgeKind::RootSession,
        child: q.turn.into(),
        parent: q.session.into(),
    };
    let (a, b) = (entry.clone().settle(&rows), entry.settle(&rows));
    let (a, b) = (
        s.ch.insert_links(a, &[]).await.expect("inserts"),
        s.ch.insert_links(b, &[link])
            .await
            .expect("the same batch counts once"),
    );
    s.pg.dequeue(a).await.expect("dequeues");
    s.pg.dequeue(b).await.expect("a second dequeue is a no-op");
    assert_eq!(q.due().await, []);
    assert_eq!(q.header_count().await, 1);
    assert_eq!(
        q.link_row_count().await,
        1,
        "only the first pass's header row"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_stale_pass_writing_after_a_newer_one_never_wins() {
    let s = stores().await;
    let q = queue(&s).await;
    q.enqueue(CursorPass::Live, time(10), Ended::Yes).await;
    let stale = q.only_due().await;
    let stale_rows = q.rows().await;

    write_rows(&s, vec![llm_call(q.tenant, q.session, q.turn, 2)]).await;
    q.enqueue(CursorPass::Live, time(11), Ended::No).await;
    let newer = q.only_due().await;
    let rows = q.rows().await;
    q.settle(newer.clone(), &rows).await;
    // The stale pass writes last, so its batch has the higher block.
    q.settle(stale.clone(), &stale_rows).await;

    assert!(q.block_of(stale.generation()).await > q.block_of(newer.generation()).await);
    assert_eq!(q.newest().await, (newer.generation(), 2));
    assert_eq!(q.due().await, []);
}

fn session_unit(n: u8) -> Unit {
    Unit::Session(SessionId::from_bytes([n; 16]))
}

/// Enqueues the session units 1 to 8 for a new linker and returns it: unit 1 twice in one call,
/// units 2 and 3 live, units 4 to 8 as backfill, then unit 3 as backfill and unit 4 as live.
async fn enqueue_mixed_units(pg: &Postgres) -> LinkerId {
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let linker: LinkerId = random_name("l");
    let entry = |n, seen_at, ended| Enqueue {
        tenant_id: tenant,
        unit: session_unit(n),
        seen_at,
        ended: matches!(ended, Ended::Yes),
    };

    // One key twice in one call merges: ended by OR, the later time.
    pg.enqueue(
        &linker,
        1,
        CursorPass::Live,
        &[
            entry(1, time(50), Ended::No),
            entry(1, time(10), Ended::Yes),
        ],
    )
    .await
    .expect("enqueues");
    // Idle since time(40): not due at time(59) with a 30 s timeout. Idle since time(20): due.
    pg.enqueue(
        &linker,
        1,
        CursorPass::Live,
        &[entry(2, time(40), Ended::No), entry(3, time(20), Ended::No)],
    )
    .await
    .expect("enqueues");
    // Backfill entries are due at once; a backfill enqueue leaves a live entry live, and a
    // live enqueue makes a backfill entry live.
    let backfill: Vec<Enqueue> = (4..9).map(|n| entry(n, time(58), Ended::No)).collect();
    pg.enqueue(&linker, 1, CursorPass::Backfill, &backfill)
        .await
        .expect("enqueues");
    pg.enqueue(
        &linker,
        1,
        CursorPass::Backfill,
        &[entry(3, time(20), Ended::No)],
    )
    .await
    .expect("enqueues");
    pg.enqueue(
        &linker,
        1,
        CursorPass::Live,
        &[entry(4, time(58), Ended::Yes)],
    )
    .await
    .expect("enqueues");
    linker
}

#[tokio::test]
#[ignore = "needs the services"]
async fn enqueue_merges_the_entries_of_one_key() {
    let s = stores().await;
    let linker = enqueue_mixed_units(&s.pg).await;

    let due =
        s.pg.due(
            &linker,
            1,
            time(59),
            SettleRule::Idle(Duration::from_secs(30)),
            usize::MAX,
            2,
        )
        .await
        .expect("reads");
    let merged = [1, 3, 4].map(session_unit);
    let got: Vec<(Unit, CursorPass, bool, DateTime<Utc>)> = due
        .iter()
        .filter(|e| merged.contains(&e.unit()))
        .map(|e| (e.unit(), e.pass(), e.ended(), e.last_seen_at()))
        .collect();
    // Postgres keeps microseconds.
    assert_eq!(
        got,
        [
            (
                session_unit(3),
                CursorPass::Live,
                false,
                time(20).trunc_subsecs(6)
            ),
            (
                session_unit(1),
                CursorPass::Live,
                true,
                time(50).trunc_subsecs(6)
            ),
            (
                session_unit(4),
                CursorPass::Live,
                true,
                time(58).trunc_subsecs(6)
            ),
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn due_orders_live_before_capped_backfill() {
    let s = stores().await;
    let linker = enqueue_mixed_units(&s.pg).await;

    let due =
        s.pg.due(
            &linker,
            1,
            time(59),
            SettleRule::Idle(Duration::from_secs(30)),
            usize::MAX,
            2,
        )
        .await
        .expect("reads");
    let got: Vec<(Unit, CursorPass, bool)> = due
        .iter()
        .map(|e| (e.unit(), e.pass(), e.ended()))
        .collect();
    // Each group oldest first by its first enqueue: unit 3 at 20, unit 1 at 50, unit 4 at 58.
    assert_eq!(
        got,
        [
            (session_unit(3), CursorPass::Live, false),
            (session_unit(1), CursorPass::Live, true),
            (session_unit(4), CursorPass::Live, true),
            (session_unit(5), CursorPass::Backfill, false),
            (session_unit(6), CursorPass::Backfill, false),
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_queue_counts_each_merged_unit_once() {
    let s = stores().await;
    let linker = enqueue_mixed_units(&s.pg).await;

    assert_eq!(s.pg.backfill_queued(&linker, 1).await.expect("counts"), 4);
    assert!(s.pg.units_queued().await.expect("counts") >= 8);
}

// `link_queue`'s key holds the turn id alone, so outside data naming one turn under two
// sessions is one entry, which keeps the first session.
#[tokio::test]
#[ignore = "needs the services"]
async fn one_turn_under_two_sessions_in_one_enqueue_is_one_entry() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let linker: LinkerId = random_name("l");
    let turn = TurnId::from_bytes(random_bytes());
    let unit = |session| Unit::Turn {
        session: SessionId::from_bytes(session),
        turn,
    };
    let (first, second) = (random_bytes(), random_bytes());
    let entries = [(first, time(10), Ended::No), (second, time(20), Ended::Yes)].map(
        |(session, seen_at, ended)| Enqueue {
            tenant_id: tenant,
            unit: unit(session),
            seen_at,
            ended: matches!(ended, Ended::Yes),
        },
    );
    s.pg.enqueue(&linker, 1, CursorPass::Live, &entries)
        .await
        .expect("enqueues");

    let due =
        s.pg.due(
            &linker,
            1,
            time(59),
            SettleRule::Idle(Duration::from_secs(30)),
            usize::MAX,
            0,
        )
        .await
        .expect("reads");
    let got: Vec<(Unit, bool, DateTime<Utc>)> = due
        .iter()
        .map(|e| (e.unit(), e.ended(), e.last_seen_at()))
        .collect();
    assert_eq!(got, [(unit(first), true, time(20).trunc_subsecs(6))]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn retire_stale_keeps_only_the_running_cursors_and_their_entries() {
    let database = DedicatedDatabase::new("retire");
    let s = connect(database.clone()).await;
    let linker: LinkerId = random_name("l");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let uuid = Uuid::from_u128(random());
    for version in [1, 2] {
        s.pg.open_linker_cursors(
            &linker,
            version,
            CoreTable::Session,
            head_up_to(uuid, 0),
            BackfillStart::TableStart,
        )
        .await
        .expect("opens");
        let entry = Enqueue {
            tenant_id: tenant,
            unit: Unit::Session(SessionId::from_bytes([1; 16])),
            seen_at: time(1),
            ended: true,
        };
        s.pg.enqueue(&linker, version, CursorPass::Live, &[entry])
            .await
            .expect("enqueues");
    }
    let key = |version, pass| CursorKey::Linker {
        id: linker.clone(),
        version,
        table: CoreTable::Session,
        pass,
    };
    // Both of version 2's cursors run; its backfill cursor is finished (its stop is 0).
    let running = [key(2, CursorPass::Live), key(2, CursorPass::Backfill)];

    s.pg.retire_stale(&running, &[(linker.clone(), 2)])
        .await
        .expect("retires");
    let all = [
        key(1, CursorPass::Live),
        key(1, CursorPass::Backfill),
        key(2, CursorPass::Live),
        key(2, CursorPass::Backfill),
    ];
    let kept: Vec<(Option<u32>, CursorPass)> =
        s.pg.cursors(&all)
            .await
            .expect("reads")
            .iter()
            .map(|r| (r.key().version(), r.key().pass()))
            .collect();
    assert_eq!(
        kept,
        [(Some(2), CursorPass::Backfill), (Some(2), CursorPass::Live)]
    );
    assert_eq!(
        s.pg.due(
            &linker,
            1,
            time(59),
            SettleRule::Idle(Duration::ZERO),
            usize::MAX,
            10
        )
        .await
        .expect("reads"),
        []
    );
    assert_eq!(
        s.pg.due(
            &linker,
            2,
            time(59),
            SettleRule::Idle(Duration::ZERO),
            usize::MAX,
            10
        )
        .await
        .expect("reads")
        .len(),
        1
    );
    drop(s);
}

// A running consumer that keeps no cursor, as the slow thresholds' days have none, keeps its
// queued entries, while a consumer no longer run loses its own.
#[tokio::test]
#[ignore = "needs the services"]
async fn retire_stale_keeps_the_entries_of_a_running_consumer_with_no_cursor() {
    let database = DedicatedDatabase::new("retire-cursorless");
    let s = connect(database.clone()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let [running, gone]: [LinkerId; 2] = [random_name("l"), random_name("l")];
    let day = time(0).date_naive();
    for linker in [&running, &gone] {
        s.pg.enqueue_days(linker, 1, tenant, &[day].into(), time(1), true)
            .await
            .expect("queues the day");
    }

    s.pg.retire_stale(&[], &[(running.clone(), 1)])
        .await
        .expect("retires");
    let queued = async |linker| -> usize {
        s.pg.due_days(
            linker,
            1,
            time(59),
            SettleRule::Idle(Duration::ZERO),
            usize::MAX,
        )
        .await
        .expect("reads")
        .len()
    };
    assert_eq!(queued(&running).await, 1);
    assert_eq!(queued(&gone).await, 0);
    drop(s);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn raise_generation_moves_the_sequence_up_and_never_down() {
    let s = stores().await;
    let q = queue(&s).await;
    q.enqueue(CursorPass::Live, time(1), Ended::Yes).await;
    let before = q.only_due().await.generation();

    let floor = before + 1000;
    s.pg.raise_generation(floor).await.expect("raises");
    s.pg.raise_generation(1).await.expect("never lowers");
    q.enqueue(CursorPass::Live, time(2), Ended::Yes).await;
    assert!(q.only_due().await.generation() > floor);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn max_link_generation_and_linker_versions_include_a_settled_batch() {
    let s = stores().await;
    let q = queue(&s).await;
    q.enqueue(CursorPass::Live, time(1), Ended::Yes).await;
    let entry = q.only_due().await;
    let rows = q.rows().await;
    q.settle(entry.clone(), &rows).await;
    assert!(s.ch.max_link_generation().await.expect("reads") >= entry.generation());
    let versions = s.ch.linker_versions().await.expect("reads");
    assert!(versions.contains(&(q.linker.clone(), 1)));
}

// A second server starts, and raises the sequence, while the first one enqueues.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn raise_generation_during_enqueues_never_repeats_a_generation() {
    // A lowered sequence would hand other tests' enqueues repeated values: databases of its own.
    let database = DedicatedDatabase::new("raise");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let pg = Arc::new(pg);
    let linker: LinkerId = random_name("l");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    // Few tasks, so the test holds few of the dev Postgres's connections; each enqueue draws
    // a batch of generations, so the sequence keeps moving while a raise runs.
    let (enqueuers, enqueues, batch) = (2_u8, 250_u8, 40_u8);
    let mut tasks = tokio::task::JoinSet::new();
    for worker in 0..enqueuers {
        let (enqueuer, linker) = (Arc::clone(&pg), linker.clone());
        tasks.spawn(async move {
            for n in 0..enqueues {
                let entries: Vec<Enqueue> = (0..batch)
                    .map(|m| Enqueue {
                        tenant_id: tenant,
                        unit: Unit::Session(SessionId::from_bytes([
                            worker, n, m, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                        ])),
                        seen_at: time(1),
                        ended: true,
                    })
                    .collect();
                enqueuer
                    .enqueue(&linker, 1, CursorPass::Live, &entries)
                    .await
                    .expect("enqueues");
            }
        });
    }
    // One raiser, raising until every enqueuer has finished. Every other raise names a floor
    // just above the sequence, within the values one enqueue draws, so the raise moves the
    // sequence while an enqueue may be drawing the values it moves past.
    let mut probe = pg_connection(database.as_str()).await;
    for round in 0_u64.. {
        if tasks.is_empty() {
            break;
        }
        let floor = if round % 2 == 0 {
            1
        } else {
            let last: i64 = sqlx::query_scalar("SELECT last_value FROM link_queue_generation")
                .fetch_one(&mut probe)
                .await
                .expect("reads the sequence");
            u64::try_from(last).expect("a positive sequence") + 1 + round % u64::from(batch)
        };
        pg.raise_generation(floor).await.expect("raises");
        if let Some(done) = tasks.try_join_next() {
            done.expect("enqueues");
        }
    }

    let mut generations: Vec<u64> = pg
        .due(
            &linker,
            1,
            time(59),
            SettleRule::Idle(Duration::ZERO),
            usize::MAX,
            0,
        )
        .await
        .expect("reads")
        .iter()
        .map(QueueEntry::generation)
        .collect();
    let enqueued = usize::from(enqueuers) * usize::from(enqueues) * usize::from(batch);
    assert_eq!(generations.len(), enqueued);
    generations.sort_unstable();
    generations.dedup();
    assert_eq!(generations.len(), enqueued, "a generation repeated");
    probe.close().await.expect("closes");
    drop(pg);
}

// The window between a raise's `nextval` and `setval` is too short to hit by load alone, so this
// holds the generation key the way each side does: held shared, as by an enqueue, another enqueue
// goes ahead and a raise waits; held alone, as by a raise, an enqueue waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn an_enqueue_waits_for_a_raise_in_flight_and_never_for_another_enqueue() {
    const KEY: &str = "hashtextextended('scry.link_queue_generation', 0)";
    let database = DedicatedDatabase::new("raise-lock");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let pg = Arc::new(pg);
    let mut holder = pg_connection(database.as_str()).await;
    let linker: LinkerId = random_name("l");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let enqueue = |n: u8| {
        let (pg, linker) = (Arc::clone(&pg), linker.clone());
        tokio::spawn(async move {
            let entry = Enqueue {
                tenant_id: tenant,
                unit: Unit::Session(SessionId::from_bytes([n; 16])),
                seen_at: time(1),
                ended: true,
            };
            pg.enqueue(&linker, 1, CursorPass::Live, &[entry])
                .await
                .expect("enqueues");
        })
    };

    // Held shared, as by another enqueue: the enqueue goes ahead.
    let mut shared = holder.begin().await.expect("begins");
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT pg_advisory_xact_lock_shared({KEY})"
    )))
    .execute(&mut *shared)
    .await
    .expect("locks");
    tokio::time::timeout(Duration::from_secs(5), enqueue(1))
        .await
        .expect("an enqueue never waits for another")
        .expect("joins");
    let raise = {
        let pg = Arc::clone(&pg);
        tokio::spawn(async move { pg.raise_generation(1).await.expect("raises") })
    };
    wait_for_blocked_advisory_lock(&pg).await;
    assert!(!raise.is_finished(), "a raise went ahead during an enqueue");
    shared.commit().await.expect("commits");
    tokio::time::timeout(Duration::from_secs(5), raise)
        .await
        .expect("the raise goes ahead once the enqueue is done")
        .expect("joins");

    // Held alone, as by a raise: the enqueue waits until the raise is done.
    let mut exclusive = holder.begin().await.expect("begins");
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT pg_advisory_xact_lock({KEY})"
    )))
    .execute(&mut *exclusive)
    .await
    .expect("locks");
    let waiting = enqueue(2);
    wait_for_blocked_advisory_lock(&pg).await;
    assert!(
        !waiting.is_finished(),
        "an enqueue went ahead during a raise"
    );
    exclusive.commit().await.expect("commits");
    tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("the enqueue goes ahead once the raise is done")
        .expect("joins");

    holder.close().await.expect("closes");
    drop(pg);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn a_swap_waits_for_monitor_runs_reading_and_holds_new_ones_off() {
    let database = DedicatedDatabase::new("monitor-runs-lock");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let pg = Arc::new(pg);

    // Two monitor runs read at once; a swap waits until both are done.
    let first = pg.lock_monitor_run().await.expect("locks");
    let second = tokio::time::timeout(Duration::from_secs(5), pg.lock_monitor_run())
        .await
        .expect("a monitor run never waits for another")
        .expect("locks");
    let swap = {
        let pg = Arc::clone(&pg);
        tokio::spawn(async move { pg.exclude_monitor_runs().await.expect("locks") })
    };
    wait_for_blocked_advisory_lock(&pg).await;
    first.release().await.expect("releases");
    second.release().await.expect("releases");
    let swap = tokio::time::timeout(Duration::from_secs(5), swap)
        .await
        .expect("the swap goes ahead once the runs are done")
        .expect("joins");

    // While the swap holds the lock, a monitor run waits.
    let run = {
        let pg = Arc::clone(&pg);
        tokio::spawn(async move { pg.lock_monitor_run().await.expect("locks") })
    };
    wait_for_blocked_advisory_lock(&pg).await;
    swap.release().await.expect("releases");
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("the run goes ahead once the swap is done")
        .expect("joins")
        .release()
        .await
        .expect("releases");
    drop(pg);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_install_tenant_is_chosen_once() {
    let database = DedicatedDatabase::new("tenant");
    let s = connect(database.clone()).await;
    let first = TenantId::from_uuid(Uuid::from_u128(random()));
    let second = TenantId::from_uuid(Uuid::from_u128(random()));
    assert_eq!(s.pg.install_tenant(first).await.expect("inserts"), first);
    assert_eq!(s.pg.install_tenant(second).await.expect("reads"), first);
    drop(s);
}

// A range's rows can span months, and a monthly-partitioned table writes each month as its own
// block. If the token were suffixed by block index across the whole insert, a rerun whose
// existence check removed the months that had landed would reuse an index token and lose the
// rest. ClickHouse 26.3 scopes a token to its partition instead; the index suffix applies only
// when one partition's rows split into several blocks, past `max_insert_block_size`.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_dedup_token_is_scoped_to_its_partition() {
    let database = DedicatedDatabase::new("token");
    raw_client(None)
        .query(&format!("CREATE DATABASE {}", *database))
        .execute()
        .await
        .expect("creates the database");
    let client = raw_client(Some(&database));
    client
        .query(
            "CREATE TABLE t (ts DateTime, v UInt32) ENGINE = MergeTree PARTITION BY toYYYYMM(ts) \
             ORDER BY ts SETTINGS non_replicated_deduplication_window = 10000",
        )
        .execute()
        .await
        .expect("creates the table");
    let insert = |token: &'static str, settings: &'static str, values: &'static str| {
        let client = client.clone();
        async move {
            client
                .query(&format!(
                    "INSERT INTO t SETTINGS insert_deduplication_token = '{token}', async_insert = 0{settings} \
                     VALUES {values}"
                ))
                .execute()
                .await
                .expect("inserts");
        }
    };
    let stored = || async {
        let values: Vec<u32> = client
            .query("SELECT v FROM t ORDER BY v")
            .fetch_all()
            .await
            .expect("reads");
        values
    };

    // A rerun of the months that didn't land is stored, whichever month went first.
    insert("a", "", "('2026-01-15', 1)").await;
    insert("a", "", "('2026-02-15', 2)").await;
    insert("b", "", "('2026-01-16', 3), ('2026-03-16', 4)").await;
    insert("b", "", "('2026-02-16', 5)").await;
    assert_eq!(stored().await, [1, 2, 3, 4, 5]);

    // Within a partition the token still deduplicates: a rerun into a month that landed is dropped.
    insert("b", "", "('2026-03-20', 6)").await;
    assert_eq!(stored().await, [1, 2, 3, 4, 5]);

    // Within one partition the token is suffixed by block index: after a two-block insert, a
    // three-block rerun under its token drops its first two blocks and stores the third.
    let split = ", max_insert_block_size = 1, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 0";
    insert("c", split, "('2026-06-01', 7), ('2026-06-02', 8)").await;
    insert(
        "c",
        split,
        "('2026-06-03', 9), ('2026-06-04', 10), ('2026-06-05', 11)",
    )
    .await;
    assert_eq!(stored().await, [1, 2, 3, 4, 5, 7, 8, 11]);
}

/// The normalizer a test counts `owner`'s scan's records under: `<owner>.scanned`.
fn scanned(owner: &ExtId) -> NormalizerId {
    format!("{owner}.scanned").parse().expect("a valid id")
}

/// `tenant`'s counts of one synthetic kind in `plan`'s range, `mapped_count` of them mapped,
/// under the id the plan gives them, counted by its scan's [`scanned`] normalizer at version 1.
fn range_count(plan: &PlannedCursor, tenant: TenantId, mapped_count: u64) -> PipelineRangeRow {
    let CursorKey::Scan { owner, table } = plan.key() else {
        panic!("a scan's plan");
    };
    let (id, version, table) = (scanned(owner), 1, *table);
    let stream: StreamName = "synthetic.transcript".parse().expect("valid stream");
    let kind: RecordKind = "line".parse().expect("valid kind");
    let key = RangeCountKey::new(
        tenant,
        stream.clone(),
        None,
        Some(kind.clone()),
        CountedIn::Block(plan.range().lo()),
        time(0),
    );
    PipelineRangeRow {
        tenant_id: tenant,
        event_id: plan.range_count_id(&id, &key),
        session_id: None,
        normalizer: id,
        normalizer_version: version,
        raw_table: table,
        block_first: plan.range().lo(),
        block_last: plan.range().hi(),
        ts: time(1),
        first_ts: Some(time(1)),
        stream,
        harness_version: None,
        record_kind: Some(kind),
        mapped_count,
        duplicate_count: 0,
        skipped_count_by_rule: BTreeMap::new(),
        unmapped_count: 0,
        malformed_count: 0,
        oversized_count: 0,
        flagged_count_by_flag: BTreeMap::new(),
        untested_version_count: 0,
        extra_path_overflow_count: 0,
    }
}

// A retry past the counts token's window, which a window of 0 stands for, finds each tenant's
// counts stored by their ids and writes none of them again, for each of two scans, whose counts
// carry their normalizers' ids rather than the scan's.
#[tokio::test]
#[ignore = "needs the services"]
async fn range_counts_stored_before_their_token_lapsed_are_not_written_again() {
    let database = DedicatedDatabase::new("rangecounts");
    let TestStores {
        clickhouse: ch,
        postgres: pg,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let uuid = head(&ch, SourceTable::Raw(RawTable::Logs)).await.uuid;
    let tenant = |n| TenantId::from_uuid(Uuid::from_u128(n));
    let mut passes = Vec::new();
    for (key, [first, second]) in [(scan_key(), [1, 2]), (scan_key(), [3, 4])] {
        let plan = plan_cursor(&pg, key.clone(), uuid, 1).await;
        let rows = vec![
            range_count(&plan, tenant(first), 2),
            range_count(&plan, tenant(second), 3),
        ];
        ch.insert_range_counts(rows.clone(), &plan, &BTreeSet::new())
            .await
            .expect("inserts");
        drop(plan);
        passes.push((key, rows));
    }

    // The ids hash the plan, so its first try has nothing to look for.
    let client = raw_client(Some(&database));
    let checks: u64 = query_log(
        &client,
        OwnQueries::InDatabase(&database),
        "count()",
        "type = 'QueryFinish' AND query_kind = 'Select' AND query LIKE '%core_pipeline_range%'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(checks, 0);
    client
        .query("ALTER TABLE core_pipeline_range MODIFY SETTING non_replicated_deduplication_window = 0")
        .execute()
        .await
        .expect("lapses the tokens");
    for (key, rows) in passes {
        let LockedCursor::Planned(plan) = lock(&pg, key, uuid).await else {
            panic!("a pass that never finished leaves its plan saved");
        };
        ch.insert_range_counts(rows, &plan, &BTreeSet::new())
            .await
            .expect("inserts");
    }

    let stored: Vec<(String, u64)> = client
        .query(
            "SELECT toString(tenant_id), mapped_count FROM core_pipeline_range ORDER BY tenant_id",
        )
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(
        stored,
        [
            (Uuid::from_u128(1).to_string(), 2),
            (Uuid::from_u128(2).to_string(), 3),
            (Uuid::from_u128(3).to_string(), 2),
            (Uuid::from_u128(4).to_string(), 3)
        ]
    );
}

// A step of records that name no session replaces the counts of its own blocks of its raw table
// alone: another block's and another raw table's counts of such records stay.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_sessionless_count_swap_replaces_only_its_blocks_counts() {
    let database = DedicatedDatabase::new("swapcounts");
    let TestStores {
        clickhouse: ch,
        postgres: pg,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let uuid = head(&ch, SourceTable::Raw(RawTable::Logs)).await.uuid;
    let plan = plan_cursor(&pg, scan_key(), uuid, 2).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let count = |raw_table, block, mapped_count| PipelineRangeRow {
        event_id: EventId::from_bytes(random_bytes()),
        raw_table,
        block_first: block,
        block_last: block,
        ..range_count(&plan, tenant, mapped_count)
    };
    let stored = vec![
        count(RawTable::Logs, 1, 1),
        count(RawTable::Logs, 2, 2),
        count(RawTable::Traces, 1, 3),
    ];
    let replayed = vec![count(RawTable::Logs, 1, 4)];
    ch.insert_range_counts(stored, &plan, &BTreeSet::new())
        .await
        .expect("inserts");
    plan.finish()
        .await
        .expect("finishes")
        .release()
        .await
        .expect("releases");

    let scope = ReplayScope::Sessionless {
        tenant_id: tenant,
        streams: Box::new(["synthetic.transcript".parse().expect("a valid stream")]),
        raw_table: RawTable::Logs,
        blocks: Box::new([1]),
    };
    let cursors = pg.lock_cursors(&[scan_key()]).await.expect("locks");
    let monitor_runs = pg.exclude_monitor_runs().await.expect("locks");
    ch.swap_range_counts(&scope, replayed, &cursors, &monitor_runs)
        .await
        .expect("swaps");
    monitor_runs.release().await.expect("releases");
    cursors.release().await.expect("releases");

    let counts: Vec<(String, u64, u64)> = raw_client(Some(&database))
        .query(
            "SELECT toString(raw_table), block_first, mapped_count FROM core_pipeline_range \
             WHERE tenant_id = {tenant:UUID} ORDER BY ALL",
        )
        .param("tenant", tenant.to_string())
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(
        counts,
        [
            ("raw_otel_logs".to_owned(), 1, 4),
            ("raw_otel_logs".to_owned(), 2, 2),
            ("raw_otel_traces".to_owned(), 1, 3),
        ]
    );
}

// Because a split partition reuses its first block's token, `insert_new_core` sets block limits on
// each insert it makes that keep each partition whole, whatever the server's or a profile's limits.
// This checks the limits the server applied, not the parts written: forcing a split needs low
// limits at session level, but the clickhouse crate drops a URL's query string, the store's
// client takes no settings from outside, and the test user can't create a settings profile.
// `a_dedup_token_is_scoped_to_its_partition` shows what a split partition loses.
#[tokio::test]
#[ignore = "needs the services"]
async fn insert_new_core_applies_block_limits_that_keep_a_partition_whole() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    let turn = TurnId::from_bytes(random_bytes());
    let rows = TableRows::group([
        llm_call(tenant, session, turn, 1),
        llm_call(tenant, session, turn, 2),
    ])
    .pop()
    .expect("one table");
    let uuid = head(&s.ch, SourceTable::Raw(RawTable::Logs)).await.uuid;
    let key = scan_key();
    let consumer = key.consumer().into_owned();
    let plan = plan_cursor(&s.pg, key, uuid, 1).await;
    assert_eq!(
        s.ch.insert_new_core(rows, &plan, &BTreeSet::new())
            .await
            .expect("inserts")
            .row_count,
        2
    );

    let client = raw_client(Some(&test_database()));
    // The query log lists only settings changed from the default, so the maximum byte limit's 0
    // (its default) doesn't show.
    let applied: Vec<(String, String, String)> = query_log(
        &client,
        OwnQueries::InsertedUnder(&consumer),
        "Settings['max_insert_block_size'], Settings['min_insert_block_size_rows'], \
         Settings['min_insert_block_size_bytes']",
        "type = 'QueryFinish' AND query_kind = 'Insert'",
    )
    .await
    .fetch_all()
    .await
    .expect("reads the query log");
    assert_eq!(applied, [("2".to_owned(), "0".to_owned(), "0".to_owned())]);
}

/// How many distinct words a synthetic content row's text holds, which the message text index's
/// insert memory grows with.
#[derive(Clone, Copy, Debug)]
enum Vocabulary {
    /// Two words per row, repeated.
    Low,
    /// Random words of 4 lowercase letters and digits, like the tokens hashes, base64, minified
    /// code and pasted logs give `splitByNonAlpha`: the costliest shape per byte measured for
    /// the index.
    High,
}

/// About 128 KiB of text of `vocabulary` for row `index`.
fn content_text(index: usize, vocabulary: Vocabulary) -> String {
    const BYTES: usize = 128 << 10;
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    match vocabulary {
        Vocabulary::Low => format!("word{index} other ").repeat(BYTES / 16),
        Vocabulary::High => {
            let mut text = String::with_capacity(BYTES + 5);
            while text.len() < BYTES {
                // One random value spells a word, a character per base-36 digit.
                let mut bits = random();
                for _ in 0..4 {
                    let digit = usize::try_from(bits % 36).expect("below 36");
                    text.push(char::from(ALPHABET[digit]));
                    bits /= 36;
                }
                text.push(' ');
            }
            text
        }
    }
}

/// A content table the memory test fills.
#[derive(Clone, Copy, Debug)]
enum ContentTable {
    Messages,
    ToolResults,
}

impl ContentTable {
    const fn table(self) -> CoreTable {
        match self {
            Self::Messages => CoreTable::ContentMessages,
            Self::ToolResults => CoreTable::ContentToolResults,
        }
    }
}

/// `count` rows of `table` in one session of `tenant`.
fn content_rows(
    tenant: TenantId,
    session: SessionId,
    table: ContentTable,
    vocabulary: Vocabulary,
    count: usize,
) -> TableRows {
    TableRows::group((0..count).map(|index| {
        let header = header(
            tenant,
            EventId::from_bytes((index as u128).to_be_bytes()),
            "synthetic.transcript",
        );
        let text = content_text(index, vocabulary).into();
        match table {
            ContentTable::Messages => {
                CoreRow::ContentMessages(Box::new(scry_schema::ContentMessageRow {
                    header,
                    session_id: session,
                    blocks: "[]".into(),
                    text,
                    secrets: Box::default(),
                }))
            }
            ContentTable::ToolResults => {
                CoreRow::ContentToolResults(Box::new(scry_schema::ContentToolResultRow {
                    header,
                    session_id: session,
                    result: text,
                    secrets: Box::default(),
                }))
            }
        }
    }))
    .pop()
    .expect("one table")
}

/// One finished insert of a consumer, from the query log.
struct InsertMeasurement {
    token: String,
    peak_memory_bytes: u64,
}

/// Every finished insert whose token is `consumer`'s.
async fn insert_measurements(
    client: &clickhouse::Client,
    consumer: &str,
) -> Vec<InsertMeasurement> {
    let measured: Vec<(String, u64)> = query_log(
        client,
        OwnQueries::InsertedUnder(consumer),
        "Settings['insert_deduplication_token'], memory_usage",
        "type = 'QueryFinish' AND query_kind = 'Insert'",
    )
    .await
    .fetch_all()
    .await
    .expect("reads insert measurements");
    measured
        .into_iter()
        .map(|(token, peak_memory_bytes)| InsertMeasurement {
            token,
            peak_memory_bytes,
        })
        .collect()
}

// A group's rows cut into many chunks when they are large, and its existence check takes one
// query per batch of ids, not one per chunk; a row an earlier chunk inserted still counts as stored
// for a later chunk.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_group_of_content_chunks_checks_its_stored_rows_in_one_query() {
    let database = DedicatedDatabase::new("check-once");
    let TestStores {
        clickhouse: ch,
        postgres: pg,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let s = Stores { ch, pg };
    let uuid = head(&s.ch, SourceTable::Raw(RawTable::Logs)).await.uuid;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    let rows = content_rows(tenant, session, ContentTable::Messages, Vocabulary::Low, 96);
    // The first row again, in the last chunk.
    let mut repeated = rows.rows().to_vec();
    repeated.push(repeated[0].clone());
    let repeated = TableRows::group(repeated).remove(0);

    let plan = plan_cursor(&s.pg, scan_key(), uuid, 1).await;
    let written =
        s.ch.insert_new_core(repeated, &plan, &BTreeSet::new())
            .await
            .expect("inserts");
    assert_eq!(written.row_count, rows.rows().len());
    let raw_refs: BTreeSet<RawRef> = rows.rows().iter().map(|row| row.header().raw_ref).collect();
    assert_eq!(written.first_writers, raw_refs);
    plan.finish()
        .await
        .expect("finishes")
        .release()
        .await
        .expect("releases");

    let checks: u64 = query_log(
        &raw_client(Some(&database)),
        OwnQueries::InDatabase(&database),
        "count()",
        "type = 'QueryFinish' AND startsWith(query, 'SELECT event_id') \
         AND query LIKE '%FROM core_content_messages %'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(checks, 1);
    let stored: BTreeSet<EventId> =
        s.ch.read_unit(
            tenant,
            Unit::Session(session),
            &[CoreTable::ContentMessages],
        )
        .await
        .expect("reads")
        .iter()
        .map(|row| row.header().event_id)
        .collect();
    let given: BTreeSet<EventId> = rows
        .rows()
        .iter()
        .map(|row| row.header().event_id)
        .collect();
    assert_eq!(stored, given);
}

// Each table's rows hold several byte budgets, so the inserts are chunks: the pass that dies after
// two of them leaves those chunks landed, and the rerun of its plan lands every other row once.
#[tokio::test]
#[ignore = "needs the services"]
async fn content_chunks_stay_within_memory_and_resume_after_partial_landing() {
    let database = DedicatedDatabase::new("insertbudget");
    let TestStores {
        clickhouse: ch,
        postgres: pg,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let s = Stores { ch, pg };
    let client = raw_client(Some(&database));
    let uuid = head(&s.ch, SourceTable::Raw(RawTable::Logs)).await.uuid;
    for (content, vocabulary) in [
        (ContentTable::Messages, Vocabulary::Low),
        (ContentTable::ToolResults, Vocabulary::Low),
        (ContentTable::Messages, Vocabulary::High),
    ] {
        let table = content.table();
        let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
        let session = SessionId::from_bytes(random_bytes());
        let rows = content_rows(tenant, session, content, vocabulary, 96);
        let key = scan_key();
        let consumer = key.consumer().into_owned();

        // The pass dies after two chunks' inserts, before finish: the plan stays saved.
        let plan = plan_cursor(&s.pg, key.clone(), uuid, 1).await;
        let landed =
            s.ch.insert_new_core_partly(rows.clone(), &plan, &BTreeSet::new(), 2)
                .await
                .expect("inserts")
                .row_count;
        drop(plan);
        let LockedCursor::Planned(plan) = lock(&s.pg, key, uuid).await else {
            panic!("reruns saved plan")
        };
        let rest =
            s.ch.insert_new_core(rows.clone(), &plan, &BTreeSet::new())
                .await
                .expect("inserts")
                .row_count;
        assert!(landed > 0 && rest > 0, "{table} {vocabulary:?}");
        assert_eq!(landed + rest, rows.rows().len(), "{table} {vocabulary:?}");
        plan.finish()
            .await
            .expect("finishes")
            .release()
            .await
            .expect("releases");

        let stored =
            s.ch.read_unit(tenant, Unit::Session(session), &[table])
                .await
                .expect("reads");
        let ids: Vec<_> = stored.iter().map(|row| row.header().event_id).collect();
        let distinct: std::collections::BTreeSet<_> = ids.iter().copied().collect();
        assert_eq!(
            ids.len(),
            distinct.len(),
            "{table} {vocabulary:?}: no row twice"
        );
        assert_eq!(
            distinct,
            rows.rows()
                .iter()
                .map(|row| row.header().event_id)
                .collect(),
            "{table} {vocabulary:?}: every row, without FINAL"
        );

        let measurements = insert_measurements(&client, &consumer).await;
        assert!(
            measurements.len() >= 5,
            "{table} {vocabulary:?}: many times the byte budget"
        );
        let tokens: std::collections::BTreeSet<_> =
            measurements.iter().map(|m| m.token.as_str()).collect();
        assert_eq!(
            tokens.len(),
            measurements.len(),
            "{table} {vocabulary:?}: landed chunks aren't inserted again"
        );
        for InsertMeasurement {
            token,
            peak_memory_bytes,
        } in &measurements
        {
            assert!(
                *peak_memory_bytes <= 64 << 20,
                "{token} peaked at {peak_memory_bytes} bytes, above 64 MiB"
            );
        }
    }
}

// A link batch's header and links must share one `_block_number`, so `insert_links` applies the
// same block limits; checked in the query log for the reasons above.
#[tokio::test]
#[ignore = "needs the services"]
async fn insert_links_applies_block_limits_that_keep_a_batch_whole() {
    let s = stores().await;
    let q = queue(&s).await;
    q.enqueue(CursorPass::Live, time(10), Ended::Yes).await;
    let entry = q.only_due().await;
    let rows = q.rows().await;
    let edge = Link::Edge {
        kind: EdgeKind::RootSession,
        child: EventId::from_bytes(random_bytes()),
        parent: EventId::from_bytes(random_bytes()),
    };
    let inserted =
        s.ch.insert_links(entry.settle(&rows), &[edge])
            .await
            .expect("inserts");
    s.pg.dequeue(inserted).await.expect("dequeues");

    let client = raw_client(Some(&test_database()));
    let applied: Vec<(String, String, String, String)> = query_log(
        &client,
        OwnQueries::InsertedUnder(q.linker.as_str()),
        "Settings['max_insert_block_size'], Settings['min_insert_block_size_rows'], \
         Settings['min_insert_block_size_bytes'], Settings['async_insert']",
        "type = 'QueryFinish' AND query_kind = 'Insert'",
    )
    .await
    .fetch_all()
    .await
    .expect("reads the query log");
    // The header row and the one link.
    let limits = (
        "2".to_owned(),
        "0".to_owned(),
        "0".to_owned(),
        "0".to_owned(),
    );
    assert_eq!(applied, [limits]);
}

// ClickHouse reads a String parameter in its escaped (TSV) format; `Query::param`, which the
// store's `bind` calls for `ParamValue::Text`, must escape it so the value arrives unchanged.
#[tokio::test]
#[ignore = "needs the services"]
async fn text_parameters_round_trip_backslashes_tabs_and_newlines() {
    let client = raw_client(None);
    for value in ["a\\b", "a\tb", "a\nb", "\\t", "a\\\tb\n"] {
        let back: String = client
            .query("SELECT {value:String}")
            .param("value", value)
            .fetch_one()
            .await
            .expect("reads");
        assert_eq!(back, value);
    }
}

/// A query of `sql` with `params`, read as `R`.
fn query<R>(sql: &str, params: Vec<(&str, ParamValue)>) -> CompiledQuery<R> {
    CompiledQuery::new(sql, named(params))
}

fn named(params: Vec<(&str, ParamValue)>) -> Vec<Param> {
    params
        .into_iter()
        .map(|(name, value)| Param {
            name: name.into(),
            value,
        })
        .collect()
}

/// A session row's tenant and id, as a feature query reads them.
#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TenantRow {
    tenant_id: Uuid,
    id: String,
}

/// The same session id under the site's tenant and another, written to `core_session`.
async fn session_under_two_tenants(s: &Stores) -> (SessionId, TenantId) {
    let session = SessionId::from_bytes(random_bytes());
    let other = TenantId::from_uuid(Uuid::from_u128(random()));
    for tenant in [site_tenant(), other] {
        write_rows(
            s,
            vec![root_session_row(tenant, session, "synthetic.transcript")],
        )
        .await;
    }
    (session, other)
}

// A feature query that forgets its tenant filter still reads only the site's tenant.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_feature_query_without_a_tenant_filter_reads_only_the_sites_tenant_in_clickhouse() {
    let s = stores().await;
    let (session, _) = session_under_two_tenants(&s).await;

    let rows: Vec<TenantRow> =
        s.ch.fetch(&query(
            "SELECT tenant_id, lower(hex(event_id)) AS id FROM core_session \
             WHERE event_id = toFixedString(unhex({id:String}), 16)",
            vec![("id", ParamValue::Text(session.to_string()))],
        ))
        .await
        .expect("reads");
    assert_eq!(
        rows,
        [TenantRow {
            tenant_id: *site_tenant().as_uuid(),
            id: session.to_string(),
        }]
    );
}

// A metric is feature SQL too: a statement in a metric's row shape that forgets a tenant
// filter, even on a joined table, still reads only the site's tenant, and one reading raw rows
// is refused.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_metric_without_a_tenant_filter_reads_only_the_sites_tenant_and_no_raw_table() {
    let s = stores().await;
    let (session, _) = session_under_two_tenants(&s).await;
    let id = || vec![("id", ParamValue::Text(session.to_string()))];
    let one = "toFixedString(unhex({id:String}), 16)";
    let row_shape = "toStartOfHour(ts) AS start, tuple() AS dimensions, count() AS samples, \
                     tuple(toFloat64(count())) AS `values`";

    let unfiltered =
        format!("SELECT {row_shape} FROM core_session WHERE event_id = {one} GROUP BY start");
    let joined = format!(
        "SELECT {} FROM core_session AS a \
         JOIN core_session AS b ON a.event_id = b.event_id \
         WHERE a.tenant_id = {{tenant_id:UUID}} AND a.event_id = {one} GROUP BY start",
        row_shape.replace("(ts)", "(a.ts)")
    );
    for (sql, mut params) in [(unfiltered, id()), (joined, id())] {
        params.push(("tenant_id", ParamValue::Tenant(site_tenant())));
        let rows =
            s.ch.fetch(&query::<MetricRow>(&sql, params))
                .await
                .expect("reads");
        let samples: Vec<u64> = rows.iter().map(|row| row.samples).collect();
        assert_eq!(samples, [1], "{sql}");
    }

    let raw = format!(
        "SELECT {} FROM raw_otel_logs GROUP BY start",
        row_shape.replace("(ts)", "(Timestamp)")
    );
    s.ch.fetch(&query::<MetricRow>(&raw, vec![]))
        .await
        .expect_err("raw is never granted");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_feature_reader_reads_content_and_is_refused_a_raw_table() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Text {
        text: String,
    }

    let s = stores().await;
    let UnitRows { unit, rows } = every_table(site_tenant());
    let message = rows
        .iter()
        .find(|row| row.table() == CoreTable::ContentMessages)
        .expect("a content row")
        .header()
        .event_id;
    write_rows(&s, rows).await;
    let texts: Vec<Text> =
        s.ch.fetch(&query(
            "SELECT text FROM core_content_messages \
             WHERE session_id = toFixedString(unhex({session:String}), 16)",
            vec![("session", ParamValue::Text(unit.session().to_string()))],
        ))
        .await
        .expect("reads content");
    assert_eq!(
        texts,
        [Text {
            text: "hello there".to_owned(),
        }]
    );

    let error =
        s.ch.fetch(&query::<serde_json::Value>(
            "SELECT count() AS n FROM raw_otel_logs",
            vec![],
        ))
        .await
        .expect_err("raw is never granted");
    assert!(
        matches!(error, ClickHouseQueryError::Run { .. }),
        "{error:?}"
    );

    // A content row's masked secrets are a column no reader is granted, even one a whole-table
    // grant from an earlier runner gave, once the grants run again; the reveal reads them as the
    // store's owner.
    let database = test_database();
    let whole_table = format!(
        "GRANT SELECT ON {}.core_content_messages TO {}",
        database.as_str(),
        database.feature_user()
    );
    for earlier in [None, Some(whole_table)] {
        if let Some(grant) = earlier {
            raw_client(None)
                .query(&grant)
                .execute()
                .await
                .expect("grants");
            stores().await;
        }
        let error =
            s.ch.fetch(&query::<serde_json::Value>(
                "SELECT secrets FROM core_content_messages",
                vec![],
            ))
            .await
            .expect_err("no reader reads a secret-class column");
        assert!(
            matches!(error, ClickHouseQueryError::Run { .. }),
            "{error:?}"
        );
    }
    let revision = content_revision(&s.ch, unit.session(), SecretsRow::Message(message)).await;
    let secrets =
        s.ch.read_content_secrets(
            site_tenant(),
            unit.session(),
            SecretsRow::Message(message),
            revision,
        )
        .await
        .expect("the owner reads them");
    assert_eq!(secrets, Some(vec!["tok-synthetic-value".to_owned()]));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn fetch_decodes_strictly_with_64_bit_integers_and_instants() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Count {
        n: u64,
        at: DateTime<Utc>,
    }

    let s = stores().await;
    let at = time(7);
    let read = |sql: &'static str| {
        let ch = &s.ch;
        async move {
            ch.fetch(&query::<Count>(
                sql,
                vec![
                    ("n", ParamValue::UInt64(u64::MAX)),
                    ("at", ParamValue::Instant(at)),
                ],
            ))
            .await
        }
    };
    assert_eq!(
        read("SELECT {n:UInt64} AS n, fromUnixTimestamp64Nano({at:Int64}, 'UTC') AS at")
            .await
            .expect("decodes"),
        [Count { n: u64::MAX, at }]
    );

    // An unknown, a missing and a mistyped field each fail the row.
    for sql in [
        "SELECT {n:UInt64} AS n, fromUnixTimestamp64Nano({at:Int64}, 'UTC') AS at, 1 AS extra",
        "SELECT {n:UInt64} AS n",
        "SELECT 'many' AS n, fromUnixTimestamp64Nano({at:Int64}, 'UTC') AS at",
    ] {
        let error = read(sql).await.expect_err(sql);
        assert!(
            matches!(error, ClickHouseQueryError::Decode { row: 0, .. }),
            "{sql}: {error:?}"
        );
    }
}

/// A client logged in as the site's reader user, which MCP's `query_sql` uses.
fn reader_client() -> clickhouse::Client {
    let database = test_database();
    clickhouse::Client::default()
        .with_url(clickhouse_config().url)
        .with_user(database.reader_user())
        .with_password(clickhouse_config().reader_password.expose())
        .with_database(database.as_str())
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_reader_user_reads_only_its_tenants_granted_rows() {
    let s = stores().await;
    let (session, other) = session_under_two_tenants(&s).await;
    let reader = reader_client();

    // It reads a granted table, but only the site's tenant's rows.
    let tenants: Vec<String> = reader
        .query(
            "SELECT toString(tenant_id) FROM core_session \
             WHERE event_id = toFixedString(unhex(?), 16) ORDER BY 1",
        )
        .bind(session.to_string())
        .fetch_all()
        .await
        .expect("reads core_session");
    assert_eq!(tenants, [site_tenant().to_string()]);

    // It looks prices up, as `llm_usage_lines` does when `query_sql` reads it; no dictionary holds
    // a tenant's rows.
    reader
        .query("SELECT dictGet('dict_prices', 'origin', ('m', 'output', '', 'standard', '', 'base'), today())")
        .execute()
        .await
        .expect("the reader calls a dictionary");

    // It can't name another tenant, write, or read raw rows, content, a content table whose meta
    // facts it reads from a core table of their own (`core_claude_code_request_part`), or a table
    // function. The table function reads ClickHouse's own `/ping`, so it works for a user allowed
    // it.
    let table_function = "SELECT count() FROM url('http://127.0.0.1:8123/ping', CSV, 'a String')";
    let admin: u64 = raw_client(Some(&test_database()))
        .query(table_function)
        .fetch_one()
        .await
        .expect("the store's own user may read a URL");
    assert_eq!(admin, 1);
    let refused = [
        format!("SELECT count() FROM core_session SETTINGS SQL_scry_tenant = '{other}'"),
        "INSERT INTO core_monitor_run (tenant_id) VALUES (generateUUIDv4())".to_owned(),
        "SELECT count() FROM raw_otel_logs".to_owned(),
        "SELECT count() FROM core_content_messages".to_owned(),
        "SELECT session_id FROM core_content_claude_code_request_parts".to_owned(),
        table_function.to_owned(),
    ];
    for sql in &refused {
        let refused = reader.query(sql).execute().await;
        // Refused for its access, not for an error any user would get.
        assert!(
            matches!(&refused, Err(clickhouse::error::Error::BadResponse(text))
                if text.contains("(ACCESS_DENIED)") || text.contains("(READONLY)")),
            "{sql}: {refused:?}"
        );
    }
}

// `core_pipeline_range` carries `tenant_id`, so the reader's row policy keeps it to the site's
// tenant like every core table.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_reader_user_reads_only_its_tenants_range_counts() {
    let s = stores().await;
    let uuid = head(&s.ch, SourceTable::Raw(RawTable::Logs)).await.uuid;
    let plan = plan_cursor(&s.pg, scan_key(), uuid, 1).await;
    let other = TenantId::from_uuid(Uuid::from_u128(random()));
    s.ch.insert_range_counts(
        vec![
            range_count(&plan, site_tenant(), 2),
            range_count(&plan, other, 3),
        ],
        &plan,
        &BTreeSet::new(),
    )
    .await
    .expect("inserts");

    let CursorKey::Scan { owner, .. } = plan.key() else {
        panic!("a scan's plan");
    };
    let id = scanned(owner);
    let stored: Vec<(String, u64)> = reader_client()
        .query(
            "SELECT toString(tenant_id), mapped_count FROM core_pipeline_range \
             WHERE normalizer = ? ORDER BY 1",
        )
        .bind(id.as_str())
        .fetch_all()
        .await
        .expect("reads core_pipeline_range");
    assert_eq!(stored, [(site_tenant().to_string(), 2)]);
}

/// A client logged in as the site's feature reader user, which every feature query uses.
fn feature_client() -> clickhouse::Client {
    let database = test_database();
    clickhouse::Client::default()
        .with_url(clickhouse_config().url)
        .with_user(database.feature_user())
        .with_password(clickhouse_config().feature_password.expose())
        .with_database(database.as_str())
}

#[tokio::test]
#[ignore = "needs the services"]
async fn neither_reader_user_reads_another_tenants_people_mapping() {
    let _s = stores().await;
    let other = TenantId::from_uuid(Uuid::from_u128(random()));
    let identity = format!("ada-{:x}@example.com", random());
    let mut owner = pg_connection(test_database().as_str()).await;
    let site_person = Uuid::from_u128(random());
    for (tenant, person) in [
        (site_tenant(), site_person),
        (other, Uuid::from_u128(random())),
    ] {
        sqlx::query(
            "WITH added AS (INSERT INTO people (tenant_id, person_id, name) \
                 VALUES ($1::uuid, $2::uuid, 'Ada') RETURNING tenant_id, person_id) \
             INSERT INTO person_identities (tenant_id, identity_kind, identity, person_id) \
             SELECT tenant_id, 'email', $3, person_id FROM added",
        )
        .bind(tenant.to_string())
        .bind(person.to_string())
        .bind(&identity)
        .execute(&mut owner)
        .await
        .expect("maps the identity");
    }
    // No dictionary holds the mapping: a_dictionary_holding_a_tenant_is_refused_before_any_grant
    // keeps any from holding a tenant's rows.
    for (user, client) in [("reader", reader_client()), ("feature", feature_client())] {
        let persons: Vec<Option<String>> = client
            .query("SELECT toString(person_id) FROM core_people WHERE identity = ?")
            .bind(&identity)
            .fetch_all()
            .await
            .expect("reads the people table");
        assert_eq!(persons, [Some(site_person.to_string())], "{user}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn clickhouse_reads_postgres_without_keeping_a_connection_open() {
    // A database of its own, so no other test's ClickHouse query is open on it.
    let database = DedicatedDatabase::new("pool-close");
    let _s = TestStores::migrated(database.clone(), &[core_migrations()]).await;
    let client = raw_client(Some(&database));
    for sql in [
        "SYSTEM RELOAD DICTIONARY dict_prices",
        "SELECT count() FROM core_people",
    ] {
        client.query(sql).execute().await.expect(sql);
    }

    // ClickHouse's dictionaries and PostgreSQL-engine tables log in as the feature role, and the
    // store's own feature pool, lazy and unused here, opened none, so these are ClickHouse's. Its
    // dev overlay's `postgresql_connection_pool_auto_close_connection` closes each after its query.
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND usename = $2",
    )
    .bind(database.as_str())
    .bind(database.feature_user())
    .fetch_one(&mut pg_connection("postgres").await)
    .await
    .expect("counts the connections");
    assert_eq!(open, 0);
}

// sqlx logs each statement's text at debug, so a password in the text would reach a log.
#[tokio::test]
#[ignore = "needs the services"]
async fn setting_the_feature_roles_password_logs_no_password() {
    let lines = LogLines::default();
    let writer = lines.clone();
    let _logs = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish(),
    );
    // Every migration sets the feature role's password.
    let _stores = connect(test_database()).await;

    let logged = String::from_utf8(lines.0.lock().expect("not poisoned").clone()).expect("UTF-8");
    assert!(
        logged.contains("scry.feature_password"),
        "no statement logged: {logged}"
    );
    assert!(
        !logged.contains(postgres_config().feature_password.expose()),
        "the password reached a log"
    );
}

/// A setting as a feature reads it.
#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Setting {
    key: String,
    value: serde_json::Value,
}

#[tokio::test]
#[ignore = "needs the services"]
async fn postgres_features_read_and_write_only_their_transactions_tenant() {
    let s = stores().await;
    let (a, b) = (
        TenantId::from_uuid(Uuid::from_u128(random())),
        TenantId::from_uuid(Uuid::from_u128(random())),
    );
    let key = format!("test.{:08x}", random() >> 96);
    // The store's own user writes both tenants' rows, under no policy.
    let mut owner = pg_connection(test_database().as_str()).await;
    for (tenant, value) in [(a, 1), (b, 2)] {
        sqlx::query("INSERT INTO settings (tenant_id, key, value) VALUES ($1, $2, $3)")
            .bind(tenant.as_uuid())
            .bind(&key)
            .bind(sqlx::types::Json(value))
            .execute(&mut owner)
            .await
            .expect("inserts");
    }

    // No tenant filter, yet only the transaction's tenant's row.
    let read_as = |tenant| {
        let pg = &s.pg;
        let key = key.clone();
        async move {
            pg.fetch::<Setting>(
                tenant,
                &query(
                    "SELECT key, value FROM settings WHERE key = $1",
                    vec![("key", ParamValue::Text(key))],
                ),
            )
            .await
            .expect("reads")
        }
    };
    let setting = |value: i64| Setting {
        key: key.clone(),
        value: serde_json::json!(value),
    };
    assert_eq!(read_as(a).await, [setting(1)]);

    let update = Statement::new(
        "UPDATE settings SET value = to_jsonb($2::bigint) WHERE key = $1",
        named(vec![
            ("key", ParamValue::Text(key.clone())),
            ("value", ParamValue::UInt64(3)),
        ]),
    );
    assert_eq!(s.pg.execute(a, &update).await.expect("updates"), 1);
    assert_eq!(read_as(a).await, [setting(3)]);
    assert_eq!(read_as(b).await, [setting(2)]);

    // A row of another tenant is refused, and so is a table features aren't granted.
    let insert = Statement::new(
        "INSERT INTO settings (tenant_id, key, value) VALUES ($1, $2, '0')",
        named(vec![
            ("tenant", ParamValue::Tenant(b)),
            ("key", ParamValue::Text(format!("{key}.b"))),
        ]),
    );
    let error =
        s.pg.execute(a, &insert)
            .await
            .expect_err("another tenant's row");
    assert!(matches!(error, PostgresQueryError::Run { .. }), "{error:?}");
    let error =
        s.pg.fetch::<serde_json::Value>(a, &query("SELECT consumer FROM cursors", vec![]))
            .await
            .expect_err("cursors are the store's");
    assert!(matches!(error, PostgresQueryError::Run { .. }), "{error:?}");

    // Rows decode strictly, as ClickHouse's do.
    let error =
        s.pg.fetch::<Setting>(
            a,
            &query(
                "SELECT key, value, 1 AS extra FROM settings WHERE key = $1",
                vec![("key", ParamValue::Text(key.clone()))],
            ),
        )
        .await
        .expect_err("an unknown field");
    assert!(
        matches!(error, PostgresQueryError::Decode { row: 0, .. }),
        "{error:?}"
    );
    let too_big = query::<Setting>(
        "SELECT key, value FROM settings WHERE key = $1 AND $2::bigint > 0",
        vec![
            ("key", ParamValue::Text(key)),
            ("n", ParamValue::UInt64(u64::MAX)),
        ],
    );
    let error = s.pg.fetch(a, &too_big).await.expect_err("past bigint");
    assert!(
        matches!(error, PostgresQueryError::Bind { .. }),
        "{error:?}"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn postgres_migrates_twice_and_seeds_each_new_tenants_built_in_monitors() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Seeded {
        line: String,
    }

    let database = DedicatedDatabase::new("pg-twice");
    let s = connect(database.clone()).await;
    s.pg.migrate().await.expect("a second run applies nothing");

    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    assert_eq!(s.pg.install_tenant(tenant).await.expect("inserts"), tenant);
    let monitors: Vec<Seeded> =
        s.pg.fetch(
            tenant,
            &query(
                "SELECT concat_ws(' | ', name, kind, metric, coalesce(value_name, '-'), filters, group_by, \
                 range_seconds, every_seconds, delay_seconds, trigger_after_runs, \
                 trigger_from_runs, on_no_data, is_per_group::text, comparison, \
                 coalesce(thresholds->'critical'->>'value', '-'), \
                 coalesce(thresholds->'warning'->>'value', '-'), \
                 min_count, category, scope, coalesce(setting_key, '-'), is_enabled::text, \
                 is_builtin::text) AS line \
                 FROM monitors ORDER BY name COLLATE \"C\"",
                vec![],
            ),
        )
        .await
        .expect("reads");
    // Every built-in monitor, with its kind, metric, value, filters, groups, range, period, delay,
    // trigger, what it does on no data, whether it alerts per group, critical and warning levels,
    // minimum count, category, scope, setting, whether it starts on, and that it is built in (a
    // match monitor has no metric or comparison, which `concat_ws` skips): the spend, latency and
    // cache-miss templates start off, the setup monitors only warn, malformed records, both disks
    // and ClickHouse's patch parts warn before they are critical, and the first tenant holds the
    // install-scope monitors.
    let lines: Vec<&str> = monitors.iter().map(|seeded| seeded.line.as_str()).collect();
    assert_eq!(
        lines,
        [
            "Agent dropping records | threshold | pipeline.agent_dropped_records | - | [] | [\"reason\"] | 600 | 60 | 60 | 1 | 1 | resolve | true | at_least | 1 | - | 0 | data_loss | install | - | true | true",
            "Agent looping | match | - | [] | [\"session_id\", \"turn_id\", \"tool\", \"arguments_digest\"] | 3600 | 60 | 60 | 1 | 1 | resolve | true | - | - | 0 | behaviour | tenant | - | true | true",
            "Agent state disk low | threshold | pipeline.agent_state_disk_free_bytes | - | [] | [\"host\"] | 300 | 60 | 60 | 1 | 1 | keep | true | at_most | 1073741824 | 2147483648 | 0 | resource | install | - | true | true",
            "Agent stuck | match | - | [] | [\"session_id\", \"tool_call_id\"] | 86400 | 300 | 60 | 1 | 1 | resolve | true | - | - | 0 | behaviour | tenant | - | true | true",
            "Cache missed after idle | match | - | [] | [\"session_id\"] | 3600 | 300 | 60 | 1 | 1 | resolve | true | - | - | 0 | behaviour | tenant | - | false | true",
            "Claude Code prompts not logged | threshold | pipeline.redacted_prompts | - | [{\"value\": \"claude-code\", \"dimension\": \"harness\"}] | [] | 3600 | 300 | 60 | 1 | 1 | resolve | true | at_least | - | 1 | 0 | setup | tenant | OTEL_LOG_USER_PROMPTS | true | true",
            "Claude Code request bodies not logged | threshold | pipeline.requests_without_body_logging | - | [{\"value\": \"claude-code\", \"dimension\": \"harness\"}] | [] | 3600 | 300 | 60 | 1 | 1 | resolve | true | at_least | - | 1 | 0 | setup | tenant | OTEL_LOG_RAW_API_BODIES | true | true",
            "Claude Code tool details redacted | threshold | pipeline.redacted_tool_details | - | [{\"value\": \"claude-code\", \"dimension\": \"harness\"}] | [] | 3600 | 300 | 60 | 1 | 1 | resolve | true | at_least | - | 1 | 0 | setup | tenant | OTEL_LOG_TOOL_DETAILS | true | true",
            "ClickHouse memory near its cap | threshold | pipeline.clickhouse_memory_share | - | [] | [] | 120 | 60 | 60 | 5 | 5 | keep | true | at_least | 0.9 | - | 0 | resource | install | - | true | true",
            "ClickHouse patch parts near their cap | threshold | pipeline.clickhouse_patch_share | - | [] | [] | 300 | 60 | 60 | 1 | 1 | keep | true | at_least | 0.9 | 0.5 | 0 | resource | install | - | true | true",
            "Codex prompts not logged | threshold | pipeline.redacted_prompts | - | [{\"value\": \"codex\", \"dimension\": \"harness\"}] | [] | 3600 | 300 | 60 | 1 | 1 | resolve | true | at_least | - | 1 | 0 | setup | tenant | otel.log_user_prompt | true | true",
            "Collector queue filling | threshold | pipeline.collector_queue_size | - | [] | [] | 300 | 60 | 60 | 1 | 1 | keep | true | at_least | 800 | - | 0 | data_loss | install | - | true | true",
            "Daily spend | threshold | usage.cost_estimated | - | [] | [\"billing_kind\"] | 86400 | 300 | 60 | 1 | 1 | resolve | true | at_least | 50000000000 | - | 0 | behaviour | tenant | - | false | true",
            "Data disk low | threshold | pipeline.data_disk_free_bytes | - | [] | [] | 300 | 60 | 60 | 1 | 1 | keep | true | at_most | 6442450944 | 10737418240 | 0 | resource | install | - | true | true",
            "Hook failing | threshold | tools.hook_runs | failure_count | [] | [\"harness\", \"command\"] | 3600 | 300 | 60 | 1 | 1 | resolve | true | at_least | 3 | - | 0 | behaviour | tenant | - | true | true",
            "MCP server failing | threshold | tools.calls | failure_rate | [{\"value\": \"mcp\", \"dimension\": \"kind\"}] | [\"harness\", \"mcp_server\"] | 3600 | 300 | 60 | 1 | 1 | resolve | true | at_least | 0.25 | - | 20 | behaviour | tenant | - | true | true",
            "Malformed records | threshold | pipeline.malformed | - | [] | [\"harness\"] | 3600 | 60 | 60 | 1 | 1 | resolve | true | at_least | 10 | 1 | 0 | data_loss | tenant | - | true | true",
            "Pipeline loop failing | threshold | pipeline.loop_failures | - | [] | [\"loop\"] | 120 | 60 | 60 | 5 | 5 | resolve | true | at_least | 1 | - | 0 | data_loss | install | - | true | true",
            "Quota runs out before it resets | threshold | quota.runway_margin_seconds | - | [] | [\"harness\", \"account\", \"window\"] | 900 | 300 | 60 | 1 | 1 | keep | true | at_most | 0 | - | 0 | behaviour | tenant | - | true | true",
            "Quota window nearly used | threshold | quota.used_percent | - | [] | [\"harness\", \"account\", \"window\"] | 900 | 300 | 60 | 1 | 1 | keep | true | at_least | 90 | - | 0 | behaviour | tenant | - | true | true",
            "Rate-limit burst | threshold | latency.errors | - | [{\"value\": \"rate_limit\", \"dimension\": \"class\"}] | [\"harness\"] | 600 | 60 | 60 | 1 | 1 | resolve | true | at_least | 5 | - | 0 | behaviour | tenant | - | true | true",
            "Records refused for disk space | threshold | pipeline.agent_refusals | - | [] | [] | 3600 | 60 | 60 | 1 | 1 | resolve | true | at_least | 1 | - | 0 | data_loss | install | - | true | true",
            "Session spend | threshold | usage.session_cost_estimated | - | [] | [\"session_id\", \"billing_kind\"] | 86400 | 300 | 60 | 1 | 1 | resolve | true | at_least | 20000000000 | - | 0 | behaviour | tenant | - | false | true",
            "Slow model calls | threshold | latency.request_ms | p95 | [] | [\"model\"] | 3600 | 300 | 60 | 1 | 1 | resolve | true | at_least | 60000 | - | 20 | behaviour | tenant | - | false | true",
            "Tool failing | threshold | tools.calls | failure_rate | [] | [\"tool\"] | 3600 | 300 | 60 | 1 | 1 | resolve | true | at_least | 0.25 | - | 20 | behaviour | tenant | - | true | true",
            "Unmapped records | threshold | pipeline.unmapped | - | [] | [\"harness\", \"stream\", \"record_kind\"] | 3600 | 60 | 60 | 1 | 1 | resolve | true | at_least | 1 | - | 0 | data_loss | tenant | - | true | true",
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_reseed_restores_the_first_tenants_install_monitors_and_gives_another_tenant_none() {
    /// The "Data disk low" monitor, one of the install-scope ones.
    const DISK: &str = "00000000-0000-4000-8000-000000000010";
    // The "Collector queue filling" monitor, another, by the id `scry status` looks for.
    let queue_id = COLLECTOR_QUEUE_MONITOR_ID.to_string();

    let database = DedicatedDatabase::new("pg-reseed");
    let s = connect(database.clone()).await;
    let first = TenantId::from_uuid(Uuid::from_u128(random()));
    s.pg.install_tenant(first).await.expect("inserts");
    let second = TenantId::from_uuid(Uuid::from_u128(random()));
    add_tenant(&s.pg, second).await;

    // A release that changes one install monitor's definition and adds another reseeds both
    // tenants.
    let mut owner = pg_connection(database.as_str()).await;
    sqlx::query(
        "UPDATE monitors SET thresholds = '{\"critical\": {\"value\": 1, \"resolve_at\": null}, \
         \"warning\": null}' WHERE tenant_id = $1 AND monitor_id = $2::uuid",
    )
    .bind(first.as_uuid())
    .bind(DISK)
    .execute(&mut owner)
    .await
    .expect("changes the definition");
    sqlx::query("DELETE FROM monitors WHERE tenant_id = $1 AND monitor_id = $2::uuid")
        .bind(first.as_uuid())
        .bind(&queue_id)
        .execute(&mut owner)
        .await
        .expect("drops a monitor");
    for tenant in [first, second] {
        sqlx::query("SELECT seed_monitors($1)")
            .bind(tenant.as_uuid())
            .execute(&mut owner)
            .await
            .expect("reseeds");
    }

    let install_rows = |tenant: TenantId| {
        sqlx::query_as::<_, (String, String, String)>(
            "SELECT monitor_id::text, name, thresholds->'critical'->>'value' FROM monitors \
             WHERE tenant_id = $1 AND monitor_id IN ($2::uuid, $3::uuid) ORDER BY monitor_id",
        )
        .bind(*tenant.as_uuid())
        .bind(&queue_id)
        .bind(DISK)
    };
    let held = install_rows(first)
        .fetch_all(&mut owner)
        .await
        .expect("reads");
    assert_eq!(
        held,
        [
            (
                queue_id.clone(),
                "Collector queue filling".to_owned(),
                "800".to_owned()
            ),
            (
                DISK.to_owned(),
                "Data disk low".to_owned(),
                "6442450944".to_owned()
            )
        ]
    );
    let other = install_rows(second)
        .fetch_all(&mut owner)
        .await
        .expect("reads");
    assert_eq!(other, []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn postgres_refuses_a_resolved_alert_that_never_fired() {
    let database = DedicatedDatabase::new("pg-alert");
    let s = connect(database.clone()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    s.pg.install_tenant(tenant).await.expect("inserts");
    let mut owner = pg_connection(database.as_str()).await;
    let insert = |fired_at: &'static str| {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO alerts (tenant_id, alert_id, monitor_id, group_values, severity, \
             pending_since, fired_at, resolved_at) \
             VALUES ($1, gen_random_uuid(), '00000000-0000-4000-8000-000000000002', '[]', \
             'critical', now(), {fired_at}, now())"
        )))
        .bind(*tenant.as_uuid())
    };
    insert("now()")
        .execute(&mut owner)
        .await
        .expect("a resolved alert that fired");
    assert!(insert("NULL").execute(&mut owner).await.is_err());
}

/// A price row of `origin` for model `m`'s output from `effective_from`.
async fn insert_price(database: &DatabaseName, nano_usd_per_mtok: i64, origin: &str, from: &str) {
    let mut owner = pg_connection(database.as_str()).await;
    sqlx::query(
        "INSERT INTO prices (model, bucket, effective_from, nano_usd_per_mtok, origin) \
         VALUES ('m', 'output', $1::date, $2, $3)",
    )
    .bind(from)
    .bind(nano_usd_per_mtok)
    .bind(origin)
    .execute(&mut owner)
    .await
    .expect("inserts a price");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_worktrees_price_dictionary_reads_its_own_prices() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Price {
        price: u64,
    }

    let (first, second) = (
        DedicatedDatabase::new("prices-a"),
        DedicatedDatabase::new("prices-b"),
    );
    let first_stores = TestStores::migrated(first.clone(), &[core_migrations()]).await;
    let second_stores = TestStores::migrated(second.clone(), &[core_migrations()]).await;
    // A user override from 2026-06-01 wins over the seed from then on.
    insert_price(&first, 100, "seed", "1970-01-01").await;
    insert_price(&first, 150, "user", "2026-06-01").await;
    insert_price(&second, 200, "seed", "1970-01-01").await;

    let price_on = async |clickhouse: &ClickHouse, day: &str| -> Vec<Price> {
        clickhouse
            .fetch(&query(
                "SELECT dictGet('dict_prices', 'nano_usd_per_mtok', \
                 ('m', 'output', '', 'standard', '', 'base'), toDate({day:String})) AS price",
                vec![("day", ParamValue::Text(day.to_owned()))],
            ))
            .await
            .expect("reads the dictionary")
    };
    assert_eq!(
        price_on(&first_stores.clickhouse, "2026-01-02").await,
        [Price { price: 100 }]
    );
    assert_eq!(
        price_on(&first_stores.clickhouse, "2026-07-01").await,
        [Price { price: 150 }]
    );
    assert_eq!(
        price_on(&second_stores.clickhouse, "2026-07-01").await,
        [Price { price: 200 }]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_range_views_read_only_install_wide_rows() {
    let database = test_database();
    TestStores::migrated_for(&[core_migrations()]).await;
    let mut owner = pg_connection(database.as_str()).await;
    let model = format!("m-{:x}", random());
    let tenant = Uuid::from_u128(random());
    // Each table's install-wide row from 1970, and a tenant's own row from that day, which would
    // win it, and from a later one, which would start a range.
    for insert in [
        "INSERT INTO prices (tenant_id, model, bucket, effective_from, nano_usd_per_mtok, origin) \
         VALUES (NULL, $1, 'output', '1970-01-01', 100, 'seed'), \
                ($2, $1, 'output', '1970-01-01', 999, 'user'), \
                ($2, $1, 'output', '2026-06-01', 999, 'user')",
        "INSERT INTO model_aliases (tenant_id, alias, model, effective_from, origin) \
         VALUES (NULL, $1, 'm-target', '1970-01-01', 'seed'), \
                ($2, $1, 'm-other', '1970-01-01', 'user'), \
                ($2, $1, 'm-other', '2026-06-01', 'user')",
        "INSERT INTO models (tenant_id, model, context_window_tokens, effective_from, origin) \
         VALUES (NULL, $1, 1000, '1970-01-01', 'seed'), \
                ($2, $1, 9000, '1970-01-01', 'user'), \
                ($2, $1, 9000, '2026-06-01', 'user')",
    ] {
        sqlx::query(insert)
            .bind(&model)
            .bind(tenant)
            .execute(&mut owner)
            .await
            .expect("inserts the rows");
    }

    // Each view holds one range, the install-wide row's.
    for (sql, value) in [
        (
            "SELECT range_start::text, range_last::text, nano_usd_per_mtok::text \
             FROM price_ranges WHERE model = $1",
            "100",
        ),
        (
            "SELECT range_start::text, range_last::text, model \
             FROM model_alias_ranges WHERE alias = $1",
            "m-target",
        ),
        (
            "SELECT range_start::text, range_last::text, context_window_tokens::text \
             FROM model_ranges WHERE model = $1",
            "1000",
        ),
    ] {
        let ranges: Vec<(String, Option<String>, String)> = sqlx::query_as(sql)
            .bind(&model)
            .fetch_all(&mut owner)
            .await
            .expect("reads the ranges");
        assert_eq!(
            ranges,
            [("1970-01-01".to_owned(), None, value.to_owned())],
            "{sql}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_stream_is_indexed_whole_only_at_the_version_last_recorded_for_it() {
    let database = DedicatedDatabase::new("whole-indexes");
    let s = connect((*database).clone()).await;
    let harness: HarnessKind = "test-replay".parse().expect("a valid kind");
    let indexed = |table, stream: &str| IndexedStream {
        harness: harness.clone(),
        table,
        stream: stream.parse().expect("valid stream"),
    };
    let (logs, spans) = (
        indexed(RawTable::Logs, "synthetic.logs"),
        indexed(RawTable::Traces, "synthetic.spans"),
    );
    let whole = |version| s.pg.read_whole_indexes(&harness, version);
    assert_eq!(whole(1).await.expect("reads"), BTreeSet::new());

    s.pg.record_index_version(&logs, 1).await.expect("records");
    s.pg.record_index_version(&spans, 1).await.expect("records");
    s.pg.record_index_version(&logs, 2)
        .await
        .expect("records again");
    assert_eq!(whole(1).await.expect("reads"), BTreeSet::from([spans]));
    assert_eq!(whole(2).await.expect("reads"), BTreeSet::from([logs]));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_start_keeps_the_index_versions_of_the_streams_it_reads_and_only_those() {
    let database = DedicatedDatabase::new("retire-index-versions");
    let s = connect((*database).clone()).await;
    let (harness, other): (HarnessKind, HarnessKind) = (
        "test-replay".parse().expect("a valid kind"),
        "test-other".parse().expect("a valid kind"),
    );
    let indexed = |harness: &HarnessKind, table, stream: &str| IndexedStream {
        harness: harness.clone(),
        table,
        stream: stream.parse().expect("valid stream"),
    };
    let logs = indexed(&harness, RawTable::Logs, "synthetic.logs");
    let spans = indexed(&harness, RawTable::Traces, "synthetic.spans");
    // The other harness reads the same stream of the same table, so only the harness tells it
    // from the stream the start reads.
    let other_logs = indexed(&other, RawTable::Logs, "synthetic.logs");
    for stream in [&logs, &spans, &other_logs] {
        s.pg.record_index_version(stream, 1).await.expect("records");
    }

    s.pg.retire_stale_index_versions(std::slice::from_ref(&logs))
        .await
        .expect("retires");
    assert_eq!(
        s.pg.read_whole_indexes(&harness, 1).await.expect("reads"),
        BTreeSet::from([logs])
    );
    assert_eq!(
        s.pg.read_whole_indexes(&other, 1).await.expect("reads"),
        BTreeSet::new()
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_start_whose_run_fails_writes_nothing_and_the_next_start_bumps_again() {
    let database = DedicatedDatabase::new("start-scans");
    let s = connect((*database).clone()).await;
    let harness: HarnessKind = "test-replay".parse().expect("a valid kind");
    let (id, table) = (normalizer_id(), RawTable::Logs);
    store_version(&s.pg, &harness, &id, 1).await;
    let scan = CursorKey::Scan {
        owner: ExtId::from(&harness),
        table,
    };

    // A start whose run can't be written creates no cursor and keeps the stored version.
    let mut conn = pg_connection(database.as_str()).await;
    sqlx::query("ALTER TABLE replays ADD CONSTRAINT refuse_runs CHECK (false) NOT VALID")
        .execute(&mut conn)
        .await
        .expect("refuses runs");
    s.pg.start_scans(&scans_at(&harness, &id, table, 2))
        .await
        .expect_err("the run can't be written");
    assert_eq!(
        s.pg.cursors(std::slice::from_ref(&scan))
            .await
            .expect("reads"),
        []
    );
    assert_eq!(
        stored_versions(&mut conn, &harness).await,
        [(id.to_string(), 1)]
    );

    // The next start creates the scan at its table's head and stores the version, with its run.
    sqlx::query("ALTER TABLE replays DROP CONSTRAINT refuse_runs")
        .execute(&mut conn)
        .await
        .expect("takes runs");
    let runs =
        s.pg.start_scans(&scans_at(&harness, &id, table, 2))
            .await
            .expect("starts");
    assert_eq!(runs.len(), 1);
    let rows =
        s.pg.cursors(std::slice::from_ref(&scan))
            .await
            .expect("reads");
    assert_eq!(rows.iter().map(CursorRow::done_hi).collect::<Vec<_>>(), [7]);
    assert_eq!(
        stored_versions(&mut conn, &harness).await,
        [(id.to_string(), 2)]
    );
    assert_eq!(
        s.pg.read_unlisted_replays()
            .await
            .expect("reads the runs")
            .into_iter()
            .map(|run| run.replay)
            .collect::<Vec<_>>(),
        runs
    );

    // A start with nothing changed starts no run and leaves the scan where it stands.
    finish_range(&s.pg, scan.clone(), 9).await;
    assert_eq!(
        s.pg.start_scans(&scans_at(&harness, &id, table, 2))
            .await
            .expect("starts"),
        []
    );
    let rows = s.pg.cursors(&[scan]).await.expect("reads");
    assert_eq!(rows.iter().map(CursorRow::done_hi).collect::<Vec<_>>(), [9]);
    conn.close().await.expect("closes");
}

/// Stores `version` as the version `harness`'s scans last mapped `normalizer` with.
async fn store_version(
    pg: &Postgres,
    harness: &HarnessKind,
    normalizer: &NormalizerId,
    version: u32,
) {
    let normalizer = RunningNormalizer {
        normalizer: normalizer.clone(),
        version,
        streams: BTreeSet::new(),
    };
    store_scan_versions(pg, &ExtId::from(harness), &[normalizer]).await;
}

/// The versions `harness`'s scans last mapped each normalizer with.
async fn stored_versions(
    conn: &mut sqlx::PgConnection,
    harness: &HarnessKind,
) -> Vec<(String, i32)> {
    sqlx::query_as(
        "SELECT normalizer, version FROM normalizer_versions WHERE owner = $1 ORDER BY normalizer",
    )
    .bind(harness.as_str())
    .fetch_all(conn)
    .await
    .expect("reads the versions")
}

/// Plans, finishes and releases `key`'s next range, up to block `hi`.
async fn finish_range(pg: &Postgres, key: CursorKey, hi: u64) {
    plan_cursor(pg, key, Uuid::from_u128(1), hi)
        .await
        .finish()
        .await
        .expect("finishes")
        .release()
        .await
        .expect("releases");
}

/// A start of `harness`'s scan of `table`, whose head is block 7, with its normalizer
/// `normalizer` at `version`.
fn scans_at(
    harness: &HarnessKind,
    normalizer: &NormalizerId,
    table: RawTable,
    version: u32,
) -> [OwnerStart; 1] {
    [OwnerStart {
        owner: ExtId::from(harness),
        normalizers: vec![RunningNormalizer {
            normalizer: normalizer.clone(),
            version,
            streams: BTreeSet::new(),
        }],
        heads: BTreeMap::from([(table, head_up_to(Uuid::from_u128(1), 7))]),
    }]
}

// A run skips the streams no changed normalizer reads, unless a scan starts behind the history of
// its table.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_version_bump_replays_its_normalizers_streams_and_those_of_the_runs_it_supersedes() {
    let database = DedicatedDatabase::new("bumped-streams");
    let pg = connect((*database).clone()).await.pg;
    let stream = |name: &str| (RawTable::Logs, name.parse().expect("a valid stream"));
    // Starts the owner's scan of the logs with one normalizer per stream, each at its version, and
    // returns its unlisted run's streams.
    let start = async |versions: [(&str, u32); 3]| {
        let normalizers = versions.map(|(name, version)| RunningNormalizer {
            normalizer: name.parse().expect("a valid id"),
            version,
            streams: BTreeSet::from([stream(name)]),
        });
        let start = OwnerStart {
            owner: "test".parse().expect("a valid id"),
            normalizers: normalizers.into(),
            heads: BTreeMap::from([(RawTable::Logs, head_up_to(Uuid::from_u128(1), 7))]),
        };
        pg.start_scans(&[start]).await.expect("starts");
        pg.read_unlisted_replays()
            .await
            .expect("reads the runs")
            .pop()
    };

    let first = start([("test.a", 1), ("test.b", 1), ("test.c", 1)])
        .await
        .expect("a run");
    assert_eq!(
        first.streams, None,
        "the scan is new, so all history replays"
    );
    pg.list_steps(first.replay, &[]).await.expect("ends it");

    let second = start([("test.a", 2), ("test.b", 1), ("test.c", 1)])
        .await
        .expect("a run");
    assert_eq!(second.streams, Some(BTreeSet::from([stream("test.a")])));

    // The second run never listed its steps, so the third replays its stream too.
    let third = start([("test.a", 2), ("test.b", 2), ("test.c", 1)])
        .await
        .expect("a run");
    assert_eq!(
        third.streams,
        Some(BTreeSet::from([stream("test.a"), stream("test.b")]))
    );
    pg.list_steps(third.replay, &[]).await.expect("ends it");
    assert_eq!(
        start([("test.a", 2), ("test.b", 2), ("test.c", 1)]).await,
        None
    );
}

// A second bump of a harness mid-replay replays its history once more, not twice.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_second_version_bump_supersedes_the_unfinished_run_once_its_begun_step_is_done() {
    let database = DedicatedDatabase::new("supersede");
    let pg = connect((*database).clone()).await.pg;
    let (id, table) = (&normalizer_id(), &RawTable::Logs);
    let harness: HarnessKind = "test-replay".parse().expect("a valid kind");
    store_version(&pg, &harness, id, 1).await;

    // The first bump's run lists three sessions and begins the first.
    let [first] = pg
        .start_scans(&scans_at(&harness, id, *table, 2))
        .await
        .expect("starts")
        .try_into()
        .expect("one run");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let steps: Vec<ReplayStep> = (1..=3_u128)
        .map(|n| ReplayStep::Session {
            tenant_id: tenant,
            harness: harness.clone(),
            session_id: SessionId::from_bytes(n.to_be_bytes()),
        })
        .collect();
    pg.list_steps(first, &steps).await.expect("lists");
    let begun = begin_one(&pg).await.expect("a step");

    // The second bump keeps only the begun step of the first run, which goes next.
    let [second] = pg
        .start_scans(&scans_at(&harness, id, *table, 3))
        .await
        .expect("starts")
        .try_into()
        .expect("one run");
    let runs = pg.read_unfinished_replays().await.expect("reads the runs");
    assert_eq!(
        runs.iter()
            .map(|run| (run.trigger, run.steps_done, run.steps_total))
            .collect::<Vec<_>>(),
        [
            (ReplayTriggerKind::VersionBump, 0, Some(1)),
            (ReplayTriggerKind::VersionBump, 0, None)
        ]
    );
    // Its pending steps are gone: their sessions wait for the second run alone.
    let waiting: Vec<(SessionId, HarnessKind)> = (2..=3_u128)
        .map(|n| (SessionId::from_bytes(n.to_be_bytes()), harness.clone()))
        .collect();
    assert_eq!(
        pg.read_session_replays(tenant, &waiting)
            .await
            .expect("reads the sessions")
            .into_values()
            .map(|replay| (replay.run.key, replay.state))
            .collect::<Vec<_>>(),
        [(runs[1].key, SessionReplayState::Pending); 2]
    );
    let retried = begin_one(&pg).await.expect("a step");
    assert_eq!(
        (retried.replay, retried.ordinal, &retried.step),
        (begun.replay, begun.ordinal, &steps[0])
    );

    // Once it is done, one run is left, replaying the history from the first bump's version.
    pg.finish_steps(std::slice::from_ref(&retried))
        .await
        .expect("finishes");
    let [run] = unfinished_runs(&pg)
        .await
        .into_values()
        .collect::<Vec<_>>()
        .try_into()
        .expect("one run");
    assert_eq!(
        pg.read_unlisted_replays()
            .await
            .expect("reads the runs")
            .into_iter()
            .map(|run| run.replay)
            .collect::<Vec<_>>(),
        [second]
    );
    assert_eq!(
        run.bumps,
        [Bump::Changed {
            normalizer: id.clone(),
            from_version: 1,
            to_version: 3,
        }]
    );
}

// A superseded run keeps its step whose try failed, and the turns that try saved, so the step's
// retry still relinks a turn whose rows the failed try took.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_superseded_version_bump_run_keeps_its_failed_step_with_its_saved_turns() {
    let database = DedicatedDatabase::new("supersede-failed");
    let pg = connect((*database).clone()).await.pg;
    let (id, table) = (&normalizer_id(), &RawTable::Logs);
    let harness: HarnessKind = "test-replay".parse().expect("a valid kind");
    store_version(&pg, &harness, id, 1).await;
    let [first] = pg
        .start_scans(&scans_at(&harness, id, *table, 2))
        .await
        .expect("starts")
        .try_into()
        .expect("one run");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let steps: Vec<ReplayStep> = (1..=2_u128)
        .map(|n| ReplayStep::Session {
            tenant_id: tenant,
            harness: harness.clone(),
            session_id: SessionId::from_bytes(n.to_be_bytes()),
        })
        .collect();
    pg.list_steps(first, &steps).await.expect("lists");
    let failed = begin_sessions(&pg, NonZeroU32::MIN).await;
    let linker: LinkerId = random_name("l");
    let saved = BTreeMap::from([(
        SessionId::from_bytes(1_u128.to_be_bytes()),
        BTreeMap::from([(linker, BTreeSet::from([TurnId::from_bytes(random_bytes())]))]),
    )]);
    pg.save_linked_turns(&failed, &saved).await.expect("saves");
    pg.fail_steps(failed.steps(), "cannot swap")
        .await
        .expect("fails");

    // The second bump drops only the step no try began.
    pg.start_scans(&scans_at(&harness, id, *table, 3))
        .await
        .expect("starts");
    assert_eq!(
        pg.read_unfinished_replays()
            .await
            .expect("reads the runs")
            .into_iter()
            .map(|run| (run.steps_done, run.steps_total))
            .collect::<Vec<_>>(),
        [(0, Some(1)), (0, None)]
    );
    let retried = begin_sessions(&pg, NonZeroU32::MIN).await;
    let (step, failed) = (retried.first(), failed.first());
    assert_eq!(
        (step.replay, step.ordinal, &step.step),
        (failed.replay, failed.ordinal, &steps[0])
    );
    assert_eq!(
        pg.save_linked_turns(&retried, &BTreeMap::new())
            .await
            .expect("reads the saved turns"),
        saved
    );
}

// A run superseded before any of its steps began, listed or not, ends at once.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_superseded_version_bump_run_with_no_begun_step_ends_at_once() {
    let database = DedicatedDatabase::new("supersede-idle");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    for (harness, is_listed) in [("test-unlisted", false), ("test-listed", true)] {
        let harness: HarnessKind = harness.parse().expect("a valid kind");
        let (id, table) = (&normalizer_id(), &RawTable::Logs);
        store_version(&pg, &harness, id, 1).await;

        let [first] = pg
            .start_scans(&scans_at(&harness, id, *table, 2))
            .await
            .expect("starts")
            .try_into()
            .expect("one run");
        if is_listed {
            let step = ReplayStep::Session {
                tenant_id: tenant,
                harness: harness.clone(),
                session_id: SessionId::from_bytes(1_u128.to_be_bytes()),
            };
            pg.list_steps(first, &[step]).await.expect("lists");
        }
        let [second] = pg
            .start_scans(&scans_at(&harness, id, *table, 3))
            .await
            .expect("starts")
            .try_into()
            .expect("one run");

        // Only the second run is left, bumping from the first run's version, and only it lists
        // its steps: the first, ended, lists none.
        assert_eq!(
            pg.read_unlisted_replays()
                .await
                .expect("reads the runs")
                .into_iter()
                .filter(|run| run.owner.as_ref() == Some(&ExtId::from(&harness)))
                .map(|run| (run.replay, run.streams))
                .collect::<Vec<_>>(),
            [(second, None)],
            "{harness}: the first run, which created the cursor, replays every stream"
        );
        let bump = Bump::Changed {
            normalizer: id.clone(),
            from_version: 1,
            to_version: 3,
        };
        assert_eq!(
            unfinished_runs(&pg)
                .await
                .into_values()
                .filter(|run| run.owner.as_ref() == Some(&ExtId::from(&harness)))
                .map(|run| (run.steps_total, run.bumps))
                .collect::<Vec<_>>(),
            [(None, vec![bump])],
            "{harness}"
        );
    }
}

// A run a newer version bump ends keeps no wait or low-disk stall, but keeps a failing one's
// error; a run it keeps, with a begun step, keeps its stall.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_superseded_run_ends_without_its_wait_or_low_disk_stall_and_keeps_a_failure() {
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    for (case, is_ended, kept) in [
        ("paused", true, None),
        ("held", true, None),
        ("unlisted-failing", true, Some(ReplayStallKind::Failing)),
        ("paused-begun", false, Some(ReplayStallKind::LowDisk)),
    ] {
        let database = DedicatedDatabase::new(&format!("supersede-{case}"));
        let pg = connect((*database).clone()).await.pg;
        let harness: HarnessKind = "test-superseded".parse().expect("a valid kind");
        let (id, table) = (&normalizer_id(), &RawTable::Logs);
        store_version(&pg, &harness, id, 1).await;
        let [first] = pg
            .start_scans(&scans_at(&harness, id, *table, 2))
            .await
            .expect("starts")
            .try_into()
            .expect("one run");
        let step = ReplayStep::Session {
            tenant_id: tenant,
            harness: harness.clone(),
            session_id: SessionId::from_bytes(1_u128.to_be_bytes()),
        };
        match case {
            "paused" => {
                pg.list_steps(first, &[step]).await.expect("lists");
                pg.record_low_disk_stalls("short").await.expect("records");
            }
            "held" => {
                pg.list_steps(first, &[step]).await.expect("lists");
                let begun = begin_one(&pg).await.expect("a step");
                pg.hold_step(&begun, "waits for a normalizer")
                    .await
                    .expect("holds");
            }
            "unlisted-failing" => {
                pg.record_replay_failure(first, "cannot list")
                    .await
                    .expect("records");
            }
            _ => {
                pg.list_steps(first, &[step]).await.expect("lists");
                begin_one(&pg).await.expect("a step");
                pg.record_low_disk_stalls("short").await.expect("records");
            }
        }

        pg.start_scans(&scans_at(&harness, id, *table, 3))
            .await
            .expect("starts");
        let runs = pg
            .read_newest_replays(None, 10)
            .await
            .expect("reads the runs");
        let [_, older] = &runs[..] else {
            panic!("{case}: two runs: {runs:?}");
        };
        assert_eq!(older.ended_at.is_some(), is_ended, "{case}: {older:?}");
        assert_eq!(
            older.stall.as_ref().map(|stall| stall.kind),
            kept,
            "{case}: {older:?}"
        );
    }
}

// A session's replay finds the turns its turn linkers link by each table's turn and session columns
// alone, so they give the turn `CoreRow::turn_id` reads from each table's rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn each_core_tables_turns_of_a_session_are_the_turns_its_rows_name() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let UnitRows { unit, rows } = every_table(tenant);
    let named: Vec<(CoreTable, BTreeSet<TurnId>)> = rows
        .iter()
        .map(|row| (row.table(), row.turn_id().into_iter().collect()))
        .collect();
    write_rows(&s, rows).await;

    for (table, turns) in named {
        assert_eq!(
            s.ch.read_session_turns(tenant, &[unit.session()], &[table])
                .await
                .expect("reads")
                .remove(&unit.session())
                .unwrap_or_default(),
            turns,
            "{table}"
        );
    }
}

// A connector block can name more sessions than fit in one ClickHouse form field.
#[tokio::test]
#[ignore = "needs the services"]
async fn replay_finds_sessions_and_their_turns_across_query_boundaries() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let other = TenantId::from_uuid(Uuid::from_u128(random()));
    let sessions: Vec<_> = (0..=2 * IDS_PER_QUERY)
        .map(|_| SessionId::from_bytes(random_bytes()))
        .collect();
    let left = sessions[IDS_PER_QUERY - 1];
    let right = sessions[IDS_PER_QUERY];
    let last = sessions[2 * IDS_PER_QUERY];
    let [shared, extra] = [(); 2].map(|()| TurnId::from_bytes(random_bytes()));
    let end = |turn| {
        CoreRow::TurnEnd(Box::new(TurnEndRow {
            header: header(
                tenant,
                EventId::from_bytes(random_bytes()),
                "synthetic.transcript",
            ),
            session_id: right,
            turn_id: Some(turn),
            end_time: time(8),
            status: StepStatus::Ok,
            claude_code_fast_mode_state: None,
            codex_ttft_ms: None,
        }))
    };
    let mut rows: Vec<_> = sessions[2..]
        .iter()
        .map(|&session| root_session_row(tenant, session, "synthetic.transcript"))
        .collect();
    rows.extend([
        llm_call(tenant, left, shared, 1),
        llm_call(tenant, right, shared, 1),
        end(shared),
        end(extra),
        llm_call(tenant, last, extra, 1),
        llm_call(other, sessions[1], shared, 1),
        llm_call(tenant, SessionId::from_bytes(random_bytes()), shared, 1),
    ]);
    write_rows(&s, rows).await;

    let tables = [CoreTable::LlmCall, CoreTable::TurnEnd];
    assert_eq!(
        s.ch.read_session_turns(tenant, &sessions, &tables)
            .await
            .expect("reads turns"),
        BTreeMap::from([
            (left, BTreeSet::from([shared])),
            (right, BTreeSet::from([shared, extra])),
            (last, BTreeSet::from([extra])),
        ])
    );
    assert_eq!(
        s.ch.read_sessions_with_rows(tenant, &sessions)
            .await
            .expect("reads sessions"),
        sessions[2..].iter().copied().collect()
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_excludes_all_its_sessions_from_those_sharing_calls_across_queries() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let sessions: Vec<_> = (0..=2 * IDS_PER_QUERY)
        .map(|_| SessionId::from_bytes(random_bytes()))
        .collect();
    let first = sessions[0];
    let middle = sessions[IDS_PER_QUERY];
    let last = sessions[2 * IDS_PER_QUERY];
    let mut outside = [(); 2].map(|()| SessionId::from_bytes(random_bytes()));
    outside.sort_unstable();
    let template = every_table(tenant)
        .rows
        .into_iter()
        .find_map(|row| match row {
            CoreRow::LlmCallOtel(facet) => Some(facet),
            _ => None,
        })
        .expect("a call facet");

    // One call stays inside the step. Two chunks reach the same outside session.
    let mut rows = Vec::new();
    for (session, owner) in [
        (first, middle),
        (first, outside[1]),
        (middle, outside[1]),
        (last, outside[0]),
    ] {
        let turn = TurnId::from_bytes(random_bytes());
        let call = llm_call(tenant, session, turn, 1);
        // Each call needs its own facet with the same event id.
        let mut facet = template.clone();
        facet.header.event_id = call.header().event_id;
        facet.session_id = owner;
        facet.turn_id = Some(turn);
        rows.extend([call, CoreRow::LlmCallOtel(facet)]);
    }
    write_rows(&s, rows).await;

    assert_eq!(
        s.ch.read_sessions_sharing_calls(tenant, &sessions)
            .await
            .expect("reads calls"),
        outside
    );
    assert_eq!(
        s.ch.read_sessions_sharing_monitor_match_inputs(tenant, &sessions)
            .await
            .expect("reads inputs"),
        outside
    );
}

// A session's replay deletes a session's rows by the column `CoreTable::session_column` names, so
// that column holds the session `CoreRow::session_id` reads from each table's rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn each_core_tables_session_column_holds_the_session_its_rows_name() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let UnitRows { unit, rows } = every_table(tenant);
    let session = unit.session();
    assert_eq!(
        rows.iter().map(CoreRow::table).collect::<Vec<_>>(),
        CoreTable::ALL
    );
    for row in &rows {
        assert_eq!(row.session_id(), Some(session), "{}", row.table());
    }
    write_rows(&s, rows).await;

    let client = raw_client(Some(&test_database()));
    for table in CoreTable::ALL {
        let column = table.session_column().name();
        let count: u64 = client
            .query(&format!(
                "SELECT count() FROM {table} WHERE tenant_id = {{tenant:UUID}} \
                 AND {column} = toFixedString(unhex({{session:String}}), 16)"
            ))
            .param("tenant", tenant.to_string())
            .param("session", session.to_string())
            .fetch_one()
            .await
            .expect("counts");
        assert_eq!(count, 1, "{table}.{column}");
    }
}

/// `pg`'s runs that haven't ended, by key.
async fn unfinished_runs(pg: &Postgres) -> BTreeMap<ReplayKey, ReplayRun> {
    pg.read_unfinished_replays()
        .await
        .expect("reads the runs")
        .into_iter()
        .map(|run| (run.key, run))
        .collect()
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_shows_the_run_that_holds_its_step_until_the_step_is_done() {
    let database = DedicatedDatabase::new("session-replays");
    let pg = connect((*database).clone()).await.pg;
    let (tenant, other) = (
        TenantId::from_uuid(Uuid::from_u128(random())),
        TenantId::from_uuid(Uuid::from_u128(random())),
    );
    let harness: HarnessKind = "claude-code".parse().expect("a valid kind");
    let session = |n: u128| SessionId::from_bytes(n.to_be_bytes());
    let step = |tenant_id, n| ReplayStep::Session {
        tenant_id,
        harness: harness.clone(),
        session_id: session(n),
    };
    let asked: Vec<(SessionId, HarnessKind)> =
        (1..=3).map(|n| (session(n), harness.clone())).collect();
    let read = async || {
        pg.read_session_replays(tenant, &asked)
            .await
            .expect("reads")
    };
    let marks = async |marked: &[(u128, SessionReplayState)]| {
        let [run] = unfinished_runs(&pg)
            .await
            .into_values()
            .collect::<Vec<_>>()
            .try_into()
            .expect("one run");
        marked
            .iter()
            .map(|&(n, state)| {
                let run = run.clone();
                (session(n), SessionReplay { run, state })
            })
            .collect::<BTreeMap<_, _>>()
    };

    // Until the run lists its steps, it will replay every session.
    let run = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    assert_eq!(
        read().await,
        marks(&[
            (1, SessionReplayState::Pending),
            (2, SessionReplayState::Pending),
            (3, SessionReplayState::Pending),
        ])
        .await
    );

    // Once listed, another tenant's session reads as in no run.
    pg.list_steps(
        run.replay,
        &[step(tenant, 1), step(tenant, 2), step(other, 3)],
    )
    .await
    .expect("lists");
    assert_eq!(
        read().await,
        marks(&[
            (1, SessionReplayState::Pending),
            (2, SessionReplayState::Pending),
        ])
        .await
    );
    let first = begin_one(&pg).await.expect("a step");
    let marked = read().await;
    assert_eq!(
        marked,
        marks(&[
            (1, SessionReplayState::Replaying),
            (2, SessionReplayState::Pending),
        ])
        .await
    );
    let unfinished = &marked[&session(1)].run;
    assert_eq!(
        (
            unfinished.key,
            unfinished.trigger,
            unfinished.steps_done,
            unfinished.steps_total
        ),
        (run.key, ReplayTriggerKind::All, 0, Some(3))
    );
    assert_eq!(
        unfinished.replaying.map(|replaying| replaying.session_id),
        Some(session(1))
    );

    pg.finish_steps(std::slice::from_ref(&first))
        .await
        .expect("finishes");
    assert_eq!(
        read().await,
        marks(&[(2, SessionReplayState::Pending)]).await
    );
}

/// Starts a replay of everything and lists `sessions` of `harness` in `tenant` as its steps.
async fn listed_run(
    pg: &Postgres,
    tenant: TenantId,
    harness: &HarnessKind,
    sessions: std::ops::Range<u128>,
) -> ReplayKey {
    let run = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    let steps: Vec<ReplayStep> = sessions
        .map(|n| ReplayStep::Session {
            tenant_id: tenant,
            harness: harness.clone(),
            session_id: SessionId::from_bytes(n.to_be_bytes()),
        })
        .collect();
    pg.list_steps(run.replay, &steps).await.expect("lists");
    run.key
}

/// The ordinals of `batch`, a batch of `run`'s steps.
fn ordinals(run: ReplayKey, batch: &[QueuedStep]) -> Vec<u32> {
    assert!(batch.iter().all(|step| step.key == run), "{batch:?}");
    batch.iter().map(|step| step.ordinal).collect()
}

#[tokio::test]
#[ignore = "needs the services"]
async fn listing_preserves_ordinals_and_unequal_block_lists_across_inserts() {
    const HARNESS: HarnessKind = HarnessKind::Codex;
    let database = DedicatedDatabase::new("listing");
    let pg = connect((*database).clone()).await.pg;
    let tenant_id = TenantId::from_uuid(Uuid::from_u128(random()));
    let mut steps: Vec<_> = (1_u128..=1023)
        .map(|n| ReplayStep::Session {
            tenant_id,
            harness: HARNESS,
            session_id: SessionId::from_bytes(n.to_be_bytes()),
        })
        .collect();
    for blocks in [vec![2, 3], vec![5], vec![7, 11, 13]] {
        steps.push(ReplayStep::Blocks {
            tenant_id,
            owner: ExtId::from(&HARNESS),
            raw_table: RawTable::Logs,
            blocks: blocks.into(),
        });
    }
    let run = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    pg.list_steps(run.replay, &steps).await.expect("lists");
    let mut read = Vec::new();
    loop {
        let batch = begin_steps(&pg, NonZeroU32::new(1024).expect("nonzero")).await;
        if batch.is_empty() {
            break;
        }
        pg.finish_steps(&batch).await.expect("finishes");
        for queued in batch {
            assert_eq!(usize::try_from(queued.ordinal).expect("fits"), read.len());
            read.push(queued.step);
        }
    }
    assert_eq!(read, steps);
}

// A batch replays the sessions after its first step that share its tenant and harness, so it
// stages and swaps them as one; every other step, and a failed one on its retry, begins alone.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_batch_takes_the_pending_session_steps_after_its_first_of_its_tenant_and_harness() {
    let database = DedicatedDatabase::new("batch");
    let pg = connect((*database).clone()).await.pg;
    let (tenant, other) = (
        TenantId::from_uuid(Uuid::from_u128(random())),
        TenantId::from_uuid(Uuid::from_u128(random())),
    );
    let (claude, codex): (HarnessKind, HarnessKind) = (
        "claude-code".parse().expect("a valid kind"),
        "codex".parse().expect("a valid kind"),
    );
    let session = |tenant_id, harness: &HarnessKind, n: u128| ReplayStep::Session {
        tenant_id,
        harness: harness.clone(),
        session_id: SessionId::from_bytes(n.to_be_bytes()),
    };
    let run = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    let steps = [
        session(tenant, &claude, 1),
        session(tenant, &claude, 2),
        session(other, &claude, 3),
        ReplayStep::Blocks {
            tenant_id: tenant,
            owner: ExtId::from(&claude),
            raw_table: RawTable::Logs,
            blocks: Box::new([7]),
        },
        session(tenant, &codex, 4),
        session(tenant, &claude, 5),
        session(tenant, &claude, 6),
    ];
    pg.list_steps(run.replay, &steps).await.expect("lists");
    let sessions_max = NonZeroU32::new(3).expect("3 is not zero");

    let first = begin_steps(&pg, sessions_max).await;
    assert_eq!(ordinals(run.key, &first), [0, 1, 5]);
    let marked = |n: u128| (tenant, SessionId::from_bytes(n.to_be_bytes()));
    assert_eq!(
        pg.read_replaying_sessions(&claude)
            .await
            .expect("reads the marks"),
        BTreeSet::from([marked(1), marked(2), marked(5)])
    );
    // A stop cuts the batch off: it begins again whole, each step at its next attempt.
    let retried = begin_steps(&pg, sessions_max).await;
    assert_eq!(ordinals(run.key, &retried), [0, 1, 5]);
    assert!(
        retried
            .iter()
            .zip(&first)
            .all(|(retry, step)| retry.insert_group(0) != step.insert_group(0))
    );
    pg.fail_steps(&retried, "cannot swap").await.expect("fails");

    let mut order = Vec::new();
    loop {
        let batch = begin_steps(&pg, sessions_max).await;
        if batch.is_empty() {
            break;
        }
        order.push(ordinals(run.key, &batch));
        pg.finish_steps(&batch).await.expect("finishes");
    }
    // Another tenant's, another harness's and a block step each begin alone, the block step
    // though its tenant's and harness's session 6 is pending after it; so does
    // each failed step, once no other step is left.
    assert_eq!(
        order,
        [
            vec![2],
            vec![3],
            vec![4],
            vec![6],
            vec![0],
            vec![1],
            vec![5]
        ]
    );
    assert_eq!(unfinished_runs(&pg).await, BTreeMap::new());
}

// A batch saves each session's linked turns under its own step, in one statement, and keeps
// those an earlier try saved.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_batch_saves_each_sessions_linked_turns_under_its_own_step() {
    let database = DedicatedDatabase::new("batch-turns");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let harness: HarnessKind = "claude-code".parse().expect("a valid kind");
    let [a, b] = [1_u128, 2].map(|n| SessionId::from_bytes(n.to_be_bytes()));
    let run = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    let steps = [a, b].map(|session_id| ReplayStep::Session {
        tenant_id: tenant,
        harness: harness.clone(),
        session_id,
    });
    pg.list_steps(run.replay, &steps).await.expect("lists");
    let batch = begin_sessions(&pg, NonZeroU32::new(2).expect("2 is not zero")).await;
    assert_eq!(ordinals(run.key, batch.steps()), [0, 1]);
    let linker: LinkerId = random_name("l");
    let [t1, t2] = [(); 2].map(|()| TurnId::from_bytes(random_bytes()));
    let turns = |turn| BTreeMap::from([(linker.clone(), BTreeSet::from([turn]))]);

    // A session no try found a turn of has an entry with none.
    let first = BTreeMap::from([(a, turns(t1))]);
    assert_eq!(
        pg.save_linked_turns(&batch, &first).await.expect("saves"),
        BTreeMap::from([(a, turns(t1)), (b, BTreeMap::new())])
    );
    assert_eq!(
        pg.save_linked_turns(&batch, &BTreeMap::from([(b, turns(t2))]))
            .await
            .expect("saves"),
        BTreeMap::from([(a, turns(t1)), (b, turns(t2))])
    );
}

// A run listed behind a long one, such as another harness's version bump, advances at once.
#[tokio::test]
#[ignore = "needs the services"]
async fn listed_runs_take_turns_step_by_step_the_oldest_first() {
    let database = DedicatedDatabase::new("turns");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let (claude, codex): (HarnessKind, HarnessKind) = (
        "claude-code".parse().expect("a valid kind"),
        "codex".parse().expect("a valid kind"),
    );
    let long = listed_run(&pg, tenant, &claude, 1..4).await;
    let short = listed_run(&pg, tenant, &codex, 11..13).await;

    let mut order = Vec::new();
    while let Some(step) = begin_one(&pg).await {
        order.push((step.key, step.ordinal));
        pg.finish_steps(std::slice::from_ref(&step))
            .await
            .expect("finishes");
    }
    assert_eq!(
        order,
        [(long, 0), (short, 0), (long, 1), (short, 1), (long, 2)]
    );
}

// Two listed runs of one tenant and harness take turns batch by batch: a batch takes steps of its
// first step's run alone.
#[tokio::test]
#[ignore = "needs the services"]
async fn listed_runs_of_one_tenant_and_harness_take_turns_batch_by_batch() {
    let database = DedicatedDatabase::new("batch-turns-runs");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let harness: HarnessKind = "claude-code".parse().expect("a valid kind");
    let first = listed_run(&pg, tenant, &harness, 1..5).await;
    let second = listed_run(&pg, tenant, &harness, 11..15).await;

    let mut order = Vec::new();
    loop {
        let batch = begin_steps(&pg, NonZeroU32::new(3).expect("3 is not zero")).await;
        let [step, ..] = batch.as_slice() else {
            break;
        };
        order.push((step.key, ordinals(step.key, &batch)));
        pg.finish_steps(&batch).await.expect("finishes");
    }
    assert_eq!(
        order,
        [
            (first, vec![0, 1, 2]),
            (second, vec![0, 1, 2]),
            (first, vec![3]),
            (second, vec![3])
        ]
    );
}

// A run a build that began one step at a time listed, replayed in part and was stopped during
// resumes in batches: its steps keep their rows, the step the stop cut off begins again first,
// alone as it was begun, and the rest begin together.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_run_begun_a_step_at_a_time_resumes_in_batches_after_a_stop() {
    let database = DedicatedDatabase::new("resume-batches");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let harness: HarnessKind = "claude-code".parse().expect("a valid kind");
    let run = listed_run(&pg, tenant, &harness, 1..7).await;
    let done = begin_one(&pg).await.expect("a step");
    pg.finish_steps(std::slice::from_ref(&done))
        .await
        .expect("finishes");
    let cut_off = begin_one(&pg).await.expect("a step");

    let batch_max = NonZeroU32::new(100).expect("100 is not zero");
    let retried = begin_steps(&pg, batch_max).await;
    assert_eq!(ordinals(run, &retried), [cut_off.ordinal]);
    pg.finish_steps(&retried).await.expect("finishes");
    let rest = begin_steps(&pg, batch_max).await;
    assert_eq!(ordinals(run, &rest), [2, 3, 4, 5]);
    pg.finish_steps(&rest).await.expect("finishes");
    assert_eq!(unfinished_runs(&pg).await, BTreeMap::new());
}

// A try a stop cut off leaves its step marked, its session's rows maybe swapped in part and
// skipped by live passes since, so no other step, such as a purge's of the same session, begins
// until it is done.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_cut_off_step_is_retried_before_a_later_runs_first_step() {
    let database = DedicatedDatabase::new("retried-first");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let harness: HarnessKind = "claude-code".parse().expect("a valid kind");
    let long = listed_run(&pg, tenant, &harness, 1..4).await;
    let first = begin_one(&pg).await.expect("a step");
    pg.finish_steps(std::slice::from_ref(&first))
        .await
        .expect("finishes");
    let cut_off = begin_one(&pg).await.expect("a step");
    assert_eq!((cut_off.key, cut_off.ordinal), (long, 1));

    // A run listed meanwhile waits for the cut-off step's retry.
    let later = listed_run(&pg, tenant, &harness, 11..12).await;
    let retried = begin_one(&pg).await.expect("a step");
    assert_eq!((retried.key, retried.ordinal), (long, 1));
    pg.finish_steps(std::slice::from_ref(&retried))
        .await
        .expect("finishes");
    let next = begin_one(&pg).await.expect("a step");
    assert_eq!((next.key, next.ordinal), (later, 0));
}

// A failed try's step waits behind every step not held and every step held before it, its
// session unmarked so live passes write its rows again, while its run shows the failure.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_step_goes_behind_every_step_not_held_and_every_step_held_before_it() {
    let database = DedicatedDatabase::new("failed-step");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let harness: HarnessKind = "claude-code".parse().expect("a valid kind");
    let run = listed_run(&pg, tenant, &harness, 1..4).await;
    let held = begin_one(&pg).await.expect("a step");
    pg.hold_step(&held, "waits for a normalizer")
        .await
        .expect("holds");
    let failed = begin_one(&pg).await.expect("a step");
    pg.fail_steps(std::slice::from_ref(&failed), "cannot swap")
        .await
        .expect("fails");
    assert_eq!((held.ordinal, failed.ordinal), (0, 1));

    let [failing]: [ReplayRun; 1] = pg
        .read_unfinished_replays()
        .await
        .expect("reads the runs")
        .try_into()
        .expect("one run");
    assert_eq!(
        failing.stall.map(|stall| (stall.kind, stall.reason)),
        Some((ReplayStallKind::Failing, "cannot swap".to_owned()))
    );
    assert_eq!(
        pg.read_replaying_sessions(&harness)
            .await
            .expect("reads the marks"),
        BTreeSet::new()
    );

    let mut order = Vec::new();
    while let Some(step) = begin_one(&pg).await {
        order.push((step.key, step.ordinal));
        pg.finish_steps(std::slice::from_ref(&step))
            .await
            .expect("finishes");
    }
    assert_eq!(order, [(run, 2), (run, 0), (run, 1)]);
}

// A try that fails once its step is done, as when releasing its lock fails, leaves the step done
// and its run's stall clear.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_done_step_stays_done_when_its_try_fails_after() {
    let database = DedicatedDatabase::new("done-then-failed");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let harness: HarnessKind = "claude-code".parse().expect("a valid kind");
    let run = listed_run(&pg, tenant, &harness, 1..3).await;
    let done = begin_one(&pg).await.expect("a step");
    pg.finish_steps(std::slice::from_ref(&done))
        .await
        .expect("finishes");
    pg.fail_steps(std::slice::from_ref(&done), "cannot release the lock")
        .await
        .expect("fails");

    let [unfinished] = unfinished_runs(&pg)
        .await
        .into_values()
        .collect::<Vec<_>>()
        .try_into()
        .expect("one run");
    assert_eq!((unfinished.steps_done, unfinished.stall), (1, None));
    let session = (SessionId::from_bytes(1_u128.to_be_bytes()), harness.clone());
    assert_eq!(
        pg.read_session_replays(tenant, &[session])
            .await
            .expect("reads the sessions"),
        BTreeMap::new()
    );

    // The run ends with its other step.
    let last = begin_one(&pg).await.expect("a step");
    assert_eq!((last.key, last.ordinal), (run, 1));
    pg.finish_steps(std::slice::from_ref(&last))
        .await
        .expect("finishes");
    assert_eq!(unfinished_runs(&pg).await, BTreeMap::new());
    assert_eq!(begin_one(&pg).await, None);
}

/// Each run's steps done and steps listed, newest run first.
async fn step_counts(pg: &Postgres) -> Vec<(u64, Option<u64>)> {
    pg.read_newest_replays(None, 100)
        .await
        .expect("reads the runs")
        .into_iter()
        .map(|run| (run.steps_done, run.steps_total))
        .collect()
}

// A session purge reaches, in each raw table, the head it read before its deletes, stored as its
// step ends: the furthest purge in that table incarnation sets its reach. An unfinished purge,
// an empty head or an unknown captured identity establishes no bound.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_purge_reaches_the_heads_it_stored_once_its_step_ends() {
    let database = DedicatedDatabase::new("purge-reach");
    let pg = connect((*database).clone()).await.pg;
    let harness: HarnessKind = "test-replay".parse().expect("a valid kind");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let other_tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = |n: u128| SessionId::from_bytes(n.to_be_bytes());
    let uuid = Uuid::from_u128(1);
    let recreated_uuid = Uuid::from_u128(2);
    let head = |uuid, block_max| TableHead {
        uuid,
        block_min: block_max,
        block_max,
    };
    let purge = |tenant, n, heads: BTreeMap<RawTable, TableHead>| {
        let (pg, harness) = (&pg, &harness);
        async move {
            pg.start_session_purge(tenant, harness, session(n), "local")
                .await
                .expect("starts the purge");
            let step = begin_one(pg).await.expect("a step");
            pg.finish_session_purge(&step, &heads)
                .await
                .expect("finishes");
        }
    };
    purge(
        tenant,
        1,
        BTreeMap::from([
            (RawTable::Logs, head(uuid, Some(10))),
            (RawTable::Traces, head(uuid, Some(4))),
            (RawTable::MetricsSum, head(uuid, None)),
        ]),
    )
    .await;
    purge(
        tenant,
        1,
        BTreeMap::from([(RawTable::Logs, head(uuid, Some(15)))]),
    )
    .await;
    purge(
        other_tenant,
        2,
        BTreeMap::from([(RawTable::Logs, head(uuid, Some(20)))]),
    )
    .await;
    purge(
        tenant,
        1,
        BTreeMap::from([(RawTable::Logs, head(recreated_uuid, Some(2)))]),
    )
    .await;
    pg.start_session_purge(tenant, &harness, session(3), "local")
        .await
        .expect("starts the purge");

    let reach = |table| pg.read_purge_reach(tenant, table, uuid);
    let of = |sessions| PurgeReach::for_tenant(tenant, sessions);
    assert_eq!(
        reach(RawTable::Logs).await.expect("reads"),
        of(BTreeMap::from([(session(1), 15)]))
    );
    assert_eq!(
        reach(RawTable::Traces).await.expect("reads"),
        of(BTreeMap::from([(session(1), 4)]))
    );
    assert_eq!(
        reach(RawTable::MetricsSum).await.expect("reads"),
        of(BTreeMap::new())
    );
    assert_eq!(
        pg.read_purge_reach(tenant, RawTable::Logs, recreated_uuid)
            .await
            .expect("reads"),
        of(BTreeMap::from([(session(1), 2)]))
    );
    let mut conn = pg_connection(database.as_str()).await;
    sqlx::query("UPDATE purges SET head_uuids = NULL WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .execute(&mut conn)
        .await
        .expect("models a historical unknown identity");
    assert_eq!(
        reach(RawTable::Logs).await.expect("reads"),
        of(BTreeMap::new())
    );
    assert_eq!(
        pg.read_purge_reach(tenant, RawTable::Logs, recreated_uuid)
            .await
            .expect("reads"),
        of(BTreeMap::new())
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_block_step_pins_its_first_identity_and_keeps_unknown_earlier_attempts_unknown() {
    let database = DedicatedDatabase::new("block-source-identity");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let owner: ExtId = "test-connector".parse().expect("a valid id");
    let started = pg
        .start_replay(&ReplayTrigger::Owner {
            owner: owner.clone(),
        })
        .await
        .expect("starts");
    let step = ReplayStep::Blocks {
        tenant_id: tenant,
        owner,
        raw_table: RawTable::Logs,
        blocks: Box::new([1]),
    };
    let steps = [step.clone(), step];
    pg.list_steps(started.replay, &steps).await.expect("lists");
    let first = begin_one(&pg).await.expect("a step");
    let original = Uuid::from_u128(1);
    let recreated = Uuid::from_u128(2);
    assert_eq!(
        pg.pin_block_source(&first, original).await.expect("pins"),
        Some(original)
    );
    assert!(
        pg.list_steps(started.replay, &steps).await.is_err(),
        "listing cannot replace existing steps"
    );
    assert_eq!(
        pg.pin_block_source(&first, recreated)
            .await
            .expect("reads the pin"),
        Some(original)
    );
    let session = SessionId::from_bytes(1_u128.to_be_bytes());
    let saved = BTreeMap::from([(session, BTreeMap::new())]);
    let tables = BTreeSet::from([CoreTable::SessionEvent]);
    pg.save_block_sessions(&first, saved.clone(), tables)
        .await
        .expect("saves a refresh obligation");
    pg.fail_steps(std::slice::from_ref(&first), "identity changed")
        .await
        .expect("demotes");
    let unrelated = SessionId::from_bytes(2_u128.to_be_bytes());
    let held = pg
        .lock_bulk_sessions(tenant, &[session, unrelated])
        .await
        .expect("locks")
        .expect("unrelated session settles");
    assert_eq!(held.sessions(), [unrelated]);
    held.release().await.expect("releases");

    let next = begin_one(&pg).await.expect("unrelated work progresses");
    assert_eq!(next.ordinal, 1);
    let mut conn = pg_connection(database.as_str()).await;
    sqlx::query(
        "UPDATE replay_steps SET source_is_unread = false WHERE replay_id = $1 AND ordinal = $2",
    )
    .bind(next.replay.0)
    .bind(i32::try_from(next.ordinal).expect("a small ordinal"))
    .execute(&mut conn)
    .await
    .expect("models a historical step without unread proof");
    pg.fail_steps(
        std::slice::from_ref(&next),
        "models an earlier unpinned attempt",
    )
    .await
    .expect("demotes");
    let retried = begin_one(&pg).await.expect("the first retry");
    assert_eq!(retried.ordinal, first.ordinal);
    assert_eq!(
        pg.pin_block_source(&retried, recreated)
            .await
            .expect("reads the pin"),
        Some(original)
    );
    assert_block_refresh(&pg, &mut conn, &retried, saved).await;
    pg.finish_steps(std::slice::from_ref(&retried))
        .await
        .expect("models completion on the original identity");
    let held = pg
        .lock_bulk_sessions(tenant, &[session])
        .await
        .expect("locks")
        .expect("completion releases the obligation");
    assert_eq!(held.sessions(), [session]);
    held.release().await.expect("releases");
    let unknown = begin_one(&pg).await.expect("the unpinned retry");
    assert!(pg.list_steps(started.replay, &steps).await.is_err());
    assert_eq!(
        pg.pin_block_source(&unknown, recreated)
            .await
            .expect("refuses to infer historical identity"),
        None
    );
}

/// Retries retain the union, including the full refresh owed by an older unfinished swap.
async fn assert_block_refresh(
    pg: &Postgres,
    conn: &mut sqlx::PgConnection,
    retried: &QueuedStep,
    saved: BTreeMap<SessionId, scry_store::server::replay::LinkedTurns>,
) {
    assert_eq!(
        pg.save_block_sessions(
            retried,
            BTreeMap::new(),
            BTreeSet::from([CoreTable::Artifact])
        )
        .await
        .expect("reads obligations"),
        BlockRefresh {
            linked: saved.clone(),
            tables: BTreeSet::from([CoreTable::SessionEvent, CoreTable::Artifact])
        }
    );
    sqlx::query(
        "UPDATE replay_steps SET block_tables = NULL WHERE replay_id = $1 AND ordinal = $2",
    )
    .bind(retried.replay.0)
    .bind(i32::try_from(retried.ordinal).expect("a small ordinal"))
    .execute(conn)
    .await
    .expect("models an earlier swap without a table list");
    assert_eq!(
        pg.save_block_sessions(retried, BTreeMap::new(), BTreeSet::new())
            .await
            .expect("reads earlier obligations"),
        BlockRefresh {
            linked: saved,
            tables: CoreTable::ALL.iter().copied().collect()
        }
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_legacy_unpinned_block_has_no_unread_proof_even_on_its_first_attempt() {
    let database = DedicatedDatabase::new("legacy-unread-source");
    let pg = connect((*database).clone()).await.pg;
    let owner: ExtId = "test-connector".parse().expect("a valid id");
    let started = pg
        .start_replay(&ReplayTrigger::Owner {
            owner: owner.clone(),
        })
        .await
        .expect("starts");
    let mut conn = pg_connection(database.as_str()).await;
    sqlx::query(
        "INSERT INTO replay_steps (replay_id, ordinal, tenant_id, owner, raw_table, blocks) \
        VALUES ($1, 0, $2, $3, 'raw_otel_logs', ARRAY[1]::bigint[])",
    )
    .bind(started.replay.0)
    .bind(Uuid::from_u128(random()))
    .bind(owner.as_str())
    .execute(&mut conn)
    .await
    .expect("models an earlier insert without unread proof");
    let step = begin_one(&pg).await.expect("begins its first attempt");
    assert_eq!(
        pg.pin_block_source(&step, Uuid::from_u128(1))
            .await
            .expect("does not infer unread state"),
        None
    );
}

// A run's step counts are the counts over its steps whatever happens to them: a hold, a failed
// try, a finish, a session purge that ends another run's step, and a newer version bump that
// drops the steps no try began; a run listed with no step, and one not listed yet, too.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_runs_step_counts_are_the_counts_over_its_steps_after_every_change() {
    let database = DedicatedDatabase::new("step-counts");
    let pg = connect((*database).clone()).await.pg;
    let (id, table) = (&normalizer_id(), &RawTable::Logs);
    let harness: HarnessKind = "test-replay".parse().expect("a valid kind");
    store_version(&pg, &harness, id, 1).await;
    let [bump] = pg
        .start_scans(&scans_at(&harness, id, *table, 2))
        .await
        .expect("starts")
        .try_into()
        .expect("one run");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = |n: u128| SessionId::from_bytes(n.to_be_bytes());
    let steps: Vec<ReplayStep> = (1..=4)
        .map(|n| ReplayStep::Session {
            tenant_id: tenant,
            harness: harness.clone(),
            session_id: session(n),
        })
        .collect();
    pg.list_steps(bump, &steps).await.expect("lists");
    let empty = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    pg.list_steps(empty.replay, &[]).await.expect("lists");
    pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    let listed = [(0, None), (0, Some(0)), (0, Some(4))];
    assert_eq!(step_counts(&pg).await, listed);

    let held = begin_one(&pg).await.expect("a step");
    pg.hold_step(&held, "waits for a normalizer")
        .await
        .expect("holds");
    assert_eq!(step_counts(&pg).await, listed, "after a hold");
    let failed = begin_one(&pg).await.expect("a step");
    pg.fail_steps(std::slice::from_ref(&failed), "cannot swap")
        .await
        .expect("fails");
    assert_eq!(step_counts(&pg).await, listed, "after a failed try");
    let done = begin_one(&pg).await.expect("a step");
    pg.finish_steps(std::slice::from_ref(&done))
        .await
        .expect("finishes");
    assert_eq!(
        step_counts(&pg).await,
        [(0, None), (0, Some(0)), (1, Some(4))],
        "after a finish"
    );
    assert_eq!((held.ordinal, failed.ordinal, done.ordinal), (0, 1, 2));

    // A purge of the last step's session ends that step too.
    pg.start_session_purge(tenant, &harness, session(4), "local")
        .await
        .expect("starts the purge");
    let purge = begin_one(&pg).await.expect("a step");
    pg.finish_session_purge(&purge, &BTreeMap::new())
        .await
        .expect("finishes");
    assert_eq!(
        step_counts(&pg).await,
        [(1, Some(1)), (0, None), (0, Some(0)), (2, Some(4))],
        "after a purge"
    );

    // A newer bump drops the held step and keeps the failed one, which ends the run.
    pg.start_scans(&scans_at(&harness, id, *table, 3))
        .await
        .expect("starts");
    assert_eq!(
        step_counts(&pg).await,
        [
            (0, None),
            (1, Some(1)),
            (0, None),
            (0, Some(0)),
            (2, Some(3))
        ],
        "after a supersede"
    );
    let retried = begin_one(&pg).await.expect("a step");
    assert_eq!((retried.replay, retried.ordinal), (bump, 1));
    pg.finish_steps(std::slice::from_ref(&retried))
        .await
        .expect("finishes");
    assert_eq!(
        step_counts(&pg).await,
        [
            (0, None),
            (1, Some(1)),
            (0, None),
            (0, Some(0)),
            (3, Some(3))
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_version_bump_whose_versions_are_equal_is_refused_before_it_is_stored() {
    let database = DedicatedDatabase::new("unchanged-bump");
    let pg = connect((*database).clone()).await.pg;
    let harness: HarnessKind = "claude-code".parse().expect("a valid kind");
    let normalizer =
        |name: &str| -> NormalizerId { format!("{harness}.{name}").parse().expect("a valid id") };
    let added = Bump::Added {
        normalizer: normalizer("added"),
        to_version: 1,
    };
    let trigger = |bump: Bump| ReplayTrigger::VersionBump {
        owner: ExtId::from(&harness),
        bumps: vec![added.clone(), bump],
        streams: None,
    };

    let unchanged = Bump::Changed {
        normalizer: normalizer("transcript"),
        from_version: 1,
        to_version: 1,
    };
    pg.start_replay(&trigger(unchanged))
        .await
        .expect_err("names no change");
    assert_eq!(unfinished_runs(&pg).await, BTreeMap::new());

    let changed = Bump::Changed {
        normalizer: normalizer("transcript"),
        from_version: 1,
        to_version: 2,
    };
    let key = pg
        .start_replay(&trigger(changed.clone()))
        .await
        .expect("starts")
        .key;
    assert_eq!(unfinished_runs(&pg).await[&key].bumps, [added, changed]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_in_several_runs_shows_the_one_replaying_it_else_the_oldest() {
    let database = DedicatedDatabase::new("session-replay-ties");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let (claude, codex): (HarnessKind, HarnessKind) = (
        "claude-code".parse().expect("a valid kind"),
        "codex".parse().expect("a valid kind"),
    );
    // `idle` is a Claude Code session that no run lists.
    let (session, other, idle) = (
        SessionId::from_bytes(1_u128.to_be_bytes()),
        SessionId::from_bytes(2_u128.to_be_bytes()),
        SessionId::from_bytes(3_u128.to_be_bytes()),
    );
    let bump = |harness: &HarnessKind| ReplayTrigger::VersionBump {
        owner: ExtId::from(harness),
        bumps: vec![Bump::Changed {
            normalizer: format!("{harness}.transcript").parse().expect("a valid id"),
            from_version: 1,
            to_version: 2,
        }],
        streams: None,
    };
    let start_listing_session = async |harness: &HarnessKind| {
        let run = pg.start_replay(&bump(harness)).await.expect("starts");
        let step = ReplayStep::Session {
            tenant_id: tenant,
            harness: harness.clone(),
            session_id: session,
        };
        pg.list_steps(run.replay, &[step]).await.expect("lists");
        run.key
    };
    let asked = [
        (session, claude.clone()),
        (other, codex.clone()),
        (idle, claude.clone()),
    ];
    let read = async || {
        pg.read_session_replays(tenant, &asked)
            .await
            .expect("reads")
    };
    let marks = async |marked: &[(SessionId, ReplayKey, SessionReplayState)]| {
        let runs = unfinished_runs(&pg).await;
        marked
            .iter()
            .map(|&(session, key, state)| {
                let run = runs[&key].clone();
                (session, SessionReplay { run, state })
            })
            .collect::<BTreeMap<_, _>>()
    };

    // The oldest run hasn't listed its steps, and two newer ones list `session`.
    let unlisted = pg
        .start_replay(&ReplayTrigger::All)
        .await
        .expect("starts")
        .replay;
    let unlisted_key = unfinished_runs(&pg)
        .await
        .into_keys()
        .next()
        .expect("one run");
    let (older, newer) = (
        start_listing_session(&claude).await,
        start_listing_session(&claude).await,
    );
    assert_eq!(
        read().await,
        marks(&[
            (session, unlisted_key, SessionReplayState::Pending),
            (other, unlisted_key, SessionReplayState::Pending),
            (idle, unlisted_key, SessionReplayState::Pending),
        ])
        .await,
        "neither replays it, so the oldest run shows"
    );

    // A run replaying the session shows, whichever is older.
    let first = begin_one(&pg).await.expect("a step");
    assert_eq!(first.key, older);
    assert_eq!(
        read().await[&session],
        marks(&[(session, older, SessionReplayState::Replaying)]).await[&session]
    );
    pg.hold_step(&first, "waits").await.expect("holds");
    let second = begin_one(&pg).await.expect("a step");
    assert_eq!(second.key, newer);
    assert_eq!(
        read().await[&session],
        marks(&[(session, newer, SessionReplayState::Replaying)]).await[&session]
    );

    // With none replaying it again, and the unlisted run ended with no steps, the oldest
    // listed run shows; a run of another harness that hasn't listed its steps holds only that
    // harness's sessions, so `idle` is in no run.
    pg.hold_step(&second, "waits").await.expect("holds");
    pg.list_steps(unlisted, &[]).await.expect("ends the run");
    let codex_run = pg.start_replay(&bump(&codex)).await.expect("starts").key;
    assert_eq!(
        read().await,
        marks(&[
            (session, older, SessionReplayState::Pending),
            (other, codex_run, SessionReplayState::Pending),
        ])
        .await
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_marks_no_session_pending_before_it_lists_its_sessions() {
    let database = DedicatedDatabase::new("session-replays-purge");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let claude: HarnessKind = "claude-code".parse().expect("a valid kind");
    let session = SessionId::from_bytes(1_u128.to_be_bytes());
    let asked = [(session, claude)];

    // Neither harness nor session names the run, which lists only its matches' sessions.
    pg.start_secret_purge(tenant, "github-pat", "local", &SecretMatches::default())
        .await
        .expect("starts");
    let read = pg
        .read_session_replays(tenant, &asked)
        .await
        .expect("reads");
    assert_eq!(read, BTreeMap::new());

    // A run of every session marks it pending until it lists its steps.
    let all = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    let read = pg
        .read_session_replays(tenant, &asked)
        .await
        .expect("reads");
    assert_eq!(read[&session].run.key, all.key);
    assert_eq!(read[&session].state, SessionReplayState::Pending);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_stores_each_copy_once_and_each_reader_of_its_record_once() {
    let database = DedicatedDatabase::new("purge-matches");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let record = RawPlace {
        block: 3,
        offset: 1,
    };
    let copy = |place: MatchPlace, start: u32| PurgeMatch {
        record,
        place,
        range: start..start + 4,
    };
    let reader = |step: ReaderStep| RecordReader {
        raw: RawRef {
            table: RawTable::Logs,
            block: record.block,
            offset: record.offset,
        },
        step,
    };
    // Two copies in one record, which two harnesses read, one of them in a session.
    let found = SecretMatches {
        // In the order they read back: by place, `log_attribute` before `log_body`.
        matches: vec![
            copy(MatchPlace::LogAttribute("k".to_owned()), 2),
            copy(MatchPlace::LogBody, 0),
        ],
        readers: vec![
            reader(ReaderStep::Session {
                harness: "claude-code".parse().expect("a valid kind"),
                session: SessionId::from_bytes(1u128.to_be_bytes()),
            }),
            reader(ReaderStep::Blocks {
                owner: "codex".parse().expect("a valid id"),
            }),
        ],
    };
    let started = pg
        .start_secret_purge(tenant, "github-pat", "local", &found)
        .await
        .expect("starts");

    let SecretPurge { tenant_id, matches } = pg
        .read_secret_purge(started.replay)
        .await
        .expect("reads the matches");
    assert_eq!((tenant_id, matches), (tenant, found));
    let purge = pg
        .read_purge(tenant, started.key)
        .await
        .expect("reads")
        .expect("the purge");
    let PurgeTarget::Secret {
        session_count,
        masked_match_count,
        masked,
        ..
    } = purge.target
    else {
        panic!("a secret purge: {:?}", purge.target);
    };
    let masked: Vec<(String, u64)> = masked
        .into_iter()
        .map(|count| (count.table.to_string(), count.row_count))
        .collect();
    assert_eq!(
        (session_count, masked_match_count, masked),
        (1, 2, vec![("raw_otel_logs".to_owned(), 1)])
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_stored_match_whose_raw_table_isnt_its_places_is_refused() {
    let database = DedicatedDatabase::new("purge-match-table");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let started = pg
        .start_secret_purge(tenant, "github-pat", "local", &SecretMatches::default())
        .await
        .expect("starts");
    let mut conn = pg_connection(database.as_str()).await;
    let insert = |raw_table: &'static str, place: &'static str| {
        sqlx::query(
            "INSERT INTO purge_matches (replay_id, raw_table, block, block_offset, place, \
               attribute_key, match_start, match_end) VALUES ($1, $2, 1, 0, $3, $4, 0, 4)",
        )
        .bind(started.replay.0)
        .bind(raw_table)
        .bind(place)
        .bind((place != "log_body").then_some("k"))
    };
    for (raw_table, place, is_stored) in [
        ("raw_otel_logs", "log_body", true),
        ("raw_otel_logs", "log_attribute", true),
        ("raw_otel_traces", "span_attribute", true),
        ("raw_otel_traces", "log_body", false),
        ("raw_otel_logs", "span_attribute", false),
        ("raw_otel_metrics_sum", "log_attribute", false),
    ] {
        let stored = insert(raw_table, place).execute(&mut conn).await;
        assert_eq!(stored.is_ok(), is_stored, "{raw_table} {place}: {stored:?}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn unfinished_runs_read_oldest_first_with_their_stall_until_a_step_is_done() {
    let database = DedicatedDatabase::new("unfinished-runs");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let mut keys = Vec::new();
    for n in 0..3_u128 {
        let run = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
        let steps = [2 * n, 2 * n + 1].map(|session| ReplayStep::Session {
            tenant_id: tenant,
            harness: "claude-code".parse().expect("a valid kind"),
            session_id: SessionId::from_bytes(session.to_be_bytes()),
        });
        pg.list_steps(run.replay, &steps).await.expect("lists");
        keys.push(run.key);
    }
    let read = async || pg.read_unfinished_replays().await.expect("reads the runs");
    let stall = |kind, since, reason: &str| {
        Some(ReplayStall {
            kind,
            since,
            reason: reason.to_owned(),
        })
    };

    let runs = read().await;
    assert_eq!(runs.iter().map(|run| run.key).collect::<Vec<_>>(), keys);
    assert!(
        runs.windows(2)
            .all(|pair| pair[0].started_at <= pair[1].started_at),
        "{runs:?}"
    );
    assert!(runs.iter().all(|run| run.stall.is_none()), "{runs:?}");

    // A failure outside a step's try, such as listing the run's steps, stalls its run alone,
    // failing from the first failure on.
    let step = begin_one(&pg).await.expect("a step");
    pg.record_replay_failure(step.replay, "cannot list")
        .await
        .expect("records");
    let [failing, _, _]: [ReplayRun; 3] = read().await.try_into().expect("three runs");
    let since = failing.stall.as_ref().expect("stalled").since;
    assert!(since >= failing.started_at, "{failing:?}");
    assert_eq!(
        failing.stall,
        stall(ReplayStallKind::Failing, since, "cannot list")
    );
    pg.record_replay_failure(step.replay, "cannot list again")
        .await
        .expect("records");
    let runs = read().await;
    assert_eq!(
        runs[0].stall,
        stall(ReplayStallKind::Failing, since, "cannot list again")
    );
    assert!(runs[1..].iter().all(|run| run.stall.is_none()), "{runs:?}");

    // A held step leaves its run waiting, stalled since the same time.
    pg.hold_step(&step, "waits for a normalizer")
        .await
        .expect("holds");
    assert_eq!(
        read().await[0].stall,
        stall(ReplayStallKind::Waiting, since, "waits for a normalizer")
    );

    // A step done clears the stall, and the run ends with its last, which waits its turn
    // behind the other runs' first steps.
    pg.finish_steps(std::slice::from_ref(&step))
        .await
        .expect("finishes");
    let runs = read().await;
    assert_eq!(runs.len(), 3, "{runs:?}");
    assert_eq!(runs[0].stall, None);
    let mut begun = Vec::new();
    while begun.last().is_none_or(|&(key, _)| key != keys[0]) {
        let next = begin_one(&pg).await.expect("a step");
        begun.push((next.key, next.ordinal));
        pg.finish_steps(std::slice::from_ref(&next))
            .await
            .expect("finishes");
    }
    assert_eq!(begun, [(keys[1], 0), (keys[2], 0), (keys[0], 1)]);
    assert_eq!(
        read().await.iter().map(|run| run.key).collect::<Vec<_>>(),
        keys[1..]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn low_disk_stalls_mark_each_run_with_steps_left_once_and_keep_a_failing_runs_error() {
    let database = DedicatedDatabase::new("low-disk-stalls");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let mut keys = Vec::new();
    for session in 0..3_u128 {
        let run = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
        let step = ReplayStep::Session {
            tenant_id: tenant,
            harness: "claude-code".parse().expect("a valid kind"),
            session_id: SessionId::from_bytes(session.to_be_bytes()),
        };
        pg.list_steps(run.replay, &[step]).await.expect("lists");
        keys.push(run.key);
    }
    // A run that lists no steps ends, and a purge that lists none waits only for its rewrite, so
    // no low-disk stall marks either.
    let ended = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    pg.list_steps(ended.replay, &[]).await.expect("lists");
    let purge = pg
        .start_secret_purge(tenant, "github-pat", "local", &SecretMatches::default())
        .await
        .expect("starts");
    pg.list_steps(purge.replay, &[]).await.expect("lists");
    let failing = begin_one(&pg).await.expect("a step");
    pg.fail_steps(std::slice::from_ref(&failing), "cannot swap")
        .await
        .expect("fails");
    let held = begin_one(&pg).await.expect("a step");
    pg.hold_step(&held, "waits for a normalizer")
        .await
        .expect("holds");
    let stalls = async || {
        pg.read_unfinished_replays()
            .await
            .expect("reads the runs")
            .into_iter()
            .map(|run| (run.key, run.stall))
            .collect::<BTreeMap<_, _>>()
    };
    let held_since = stalls().await[&held.key]
        .as_ref()
        .expect("the held run waits")
        .since;
    let sorted = |mut keys: Vec<ReplayKey>| {
        keys.sort_unstable();
        keys
    };
    let low_disk = |since, reason: &str| {
        Some(ReplayStall {
            kind: ReplayStallKind::LowDisk,
            since,
            reason: reason.to_owned(),
        })
    };

    // The waiting run and the run with no stall stall on low disk; the failing run keeps its
    // error, and the waiting run its time.
    let stalled = pg.record_low_disk_stalls("short").await.expect("records");
    assert_eq!(sorted(stalled), sorted(keys[1..].to_vec()));
    let read = stalls().await;
    assert_eq!(
        read[&failing.key]
            .as_ref()
            .map(|stall| (stall.kind, stall.reason.as_str())),
        Some((ReplayStallKind::Failing, "cannot swap"))
    );
    assert_eq!(read[&held.key], low_disk(held_since, "short"));
    let other = if keys[1] == held.key {
        keys[2]
    } else {
        keys[1]
    };
    let other_since = read[&other].as_ref().expect("stalled").since;
    assert_eq!(read[&purge.key], None);

    // Each run is returned once, and a later reading replaces the reason alone.
    assert_eq!(
        pg.record_low_disk_stalls("shorter").await.expect("records"),
        []
    );
    let read = stalls().await;
    assert_eq!(read[&held.key], low_disk(held_since, "shorter"));
    assert_eq!(read[&other], low_disk(other_since, "shorter"));

    // Clearing removes the low-disk stalls alone.
    let cleared = pg.clear_low_disk_stalls().await.expect("clears");
    assert_eq!(sorted(cleared), sorted(keys[1..].to_vec()));
    let read = stalls().await;
    assert_eq!(
        read[&failing.key].as_ref().map(|stall| stall.kind),
        Some(ReplayStallKind::Failing)
    );
    assert_eq!((&read[&held.key], &read[&other]), (&None, &None));
}

// A purge that lists no steps runs until its partitions are rewritten, so lag lists it till then,
// while any other run that lists none ends at once.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_that_lists_no_steps_runs_until_its_rewrite() {
    let database = DedicatedDatabase::new("purge-no-steps");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let purge = pg
        .start_secret_purge(tenant, "github-pat", "local", &SecretMatches::default())
        .await
        .expect("starts");
    pg.list_steps(purge.replay, &[]).await.expect("lists");
    let all = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    pg.list_steps(all.replay, &[]).await.expect("lists");
    let unrewritten = async || {
        pg.read_unrewritten_purges()
            .await
            .expect("reads the purges")
            .into_iter()
            .map(|purge| purge.key)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        unfinished_runs(&pg).await.into_keys().collect::<Vec<_>>(),
        [purge.key]
    );
    assert_eq!(unrewritten().await, [purge.key]);

    pg.end_purge(purge.replay).await.expect("ends");
    assert_eq!(unfinished_runs(&pg).await, BTreeMap::new());
    assert_eq!(unrewritten().await, []);
}

// A purge rewrites its own partitions before it ends, so only the other runs wait to be compacted
// once they end.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_uncompacted_runs_are_the_ended_runs_but_purges_until_marked() {
    let database = DedicatedDatabase::new("uncompacted");
    let pg = connect((*database).clone()).await.pg;
    let ended = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    pg.list_steps(ended.replay, &[]).await.expect("lists");
    let open = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    let purge = pg
        .start_replay(&ReplayTrigger::PurgeSecret)
        .await
        .expect("starts");
    pg.list_steps(purge.replay, &[]).await.expect("lists");
    pg.end_purge(purge.replay).await.expect("ends");
    let uncompacted = async || pg.read_uncompacted_replays().await.expect("reads the runs");
    assert_eq!(uncompacted().await, [ended.replay]);

    pg.mark_replays_compacted(&[ended.replay])
        .await
        .expect("marks");
    assert_eq!(uncompacted().await, []);

    // The mark leaves a run that was unfinished then to be compacted once it ends.
    pg.list_steps(open.replay, &[]).await.expect("lists");
    assert_eq!(uncompacted().await, [open.replay]);
}

// A replay's delete leaves its rows behind a patch part; once the patch is applied, a part's
// deleted rows stay masked until the mask is applied too.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_partitions_with_dead_rows_are_those_with_a_patch_or_a_masked_part() {
    let database = DedicatedDatabase::new("dead-rows");
    raw_client(None)
        .query(&format!("CREATE DATABASE {}", *database))
        .execute()
        .await
        .expect("creates the database");
    let client = raw_client(Some(&database));
    for sql in [
        // A table a replay deletes from, by name, in three partitions.
        "CREATE TABLE core_pipeline_range (p UInt8, x UInt64) ENGINE = MergeTree PARTITION BY p \
         ORDER BY x SETTINGS enable_block_number_column = 1, enable_block_offset_column = 1",
        "INSERT INTO core_pipeline_range SELECT number % 3, number FROM numbers(30)",
        // A mutation's delete masks partition 1's rows in its data part.
        "DELETE FROM core_pipeline_range WHERE p = 1 AND x < 10",
        // A replay's delete writes partition 0's patch part.
        "DELETE FROM core_pipeline_range WHERE p = 0 AND x < 10 \
         SETTINGS lightweight_delete_mode = 'lightweight_update_force'",
        // The session index, which a purge rewrites and a replay never deletes from, with a patch
        // part too.
        "CREATE TABLE core_session_block (p UInt8, x UInt64) ENGINE = MergeTree PARTITION BY p \
         ORDER BY x SETTINGS enable_block_number_column = 1, enable_block_offset_column = 1",
        "INSERT INTO core_session_block SELECT number % 3, number FROM numbers(30)",
        "DELETE FROM core_session_block WHERE p = 0 AND x < 10 \
         SETTINGS lightweight_delete_mode = 'lightweight_update_force'",
    ] {
        client.query(sql).execute().await.expect("runs");
    }

    let ch = ClickHouse::new(&clickhouse_config(), (*database).clone());
    let partitions: Vec<(String, String)> = ch
        .read_partitions_with_dead_rows()
        .await
        .expect("reads the partitions")
        .into_iter()
        .map(|partition| {
            (
                partition.table.to_string(),
                partition.partition.as_str().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        partitions,
        [
            ("core_pipeline_range".to_owned(), "0".to_owned()),
            ("core_pipeline_range".to_owned(), "1".to_owned()),
        ]
    );
}

// A compaction's mutation that fails fails the read of its state, and the kill takes it and no
// other mutation: neither a pending rewrite that hasn't failed nor a failed mutation of another
// command.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_compaction_mutation_fails_its_read_and_is_killed_alone() {
    let database = DedicatedDatabase::new("compaction-failed");
    raw_client(None)
        .query(&format!("CREATE DATABASE {}", *database))
        .execute()
        .await
        .expect("creates the database");
    let client = raw_client(Some(&database));
    for sql in [
        // An index whose expression throws on the value the update writes, so applying the
        // update's patch part fails.
        "CREATE TABLE core_pipeline_range (p UInt8, x UInt64, v UInt64, \
           INDEX refuse throwIf(v = 5) TYPE minmax) \
         ENGINE = MergeTree PARTITION BY p ORDER BY x \
         SETTINGS enable_block_number_column = 1, enable_block_offset_column = 1",
        "INSERT INTO core_pipeline_range SELECT number % 3, number, 0 FROM numbers(30)",
        "UPDATE core_pipeline_range SET v = 5 WHERE p = 0",
        // A rewrite that stays pending, since its table runs no mutation.
        "CREATE TABLE held (p UInt8, x UInt64, v UInt64) \
         ENGINE = MergeTree PARTITION BY p ORDER BY x \
         SETTINGS enable_block_number_column = 1, enable_block_offset_column = 1",
        "INSERT INTO held SELECT number % 3, number, 0 FROM numbers(30)",
        "UPDATE held SET v = 1 WHERE p = 0",
        "SYSTEM STOP MERGES held",
        "ALTER TABLE held APPLY PATCHES IN PARTITION ID '0'",
        // A failing mutation of another command, as a migration's could be.
        "CREATE TABLE migrated (x UInt64, v UInt64, INDEX refuse throwIf(v = 5) TYPE minmax) \
         ENGINE = MergeTree ORDER BY x",
        "INSERT INTO migrated SELECT number, 0 FROM numbers(30)",
        "ALTER TABLE migrated UPDATE v = 5 WHERE x = 0",
    ] {
        client.query(sql).execute().await.expect("runs");
    }
    let ch = ClickHouse::new(&clickhouse_config(), (*database).clone());
    let partition = ch
        .read_partitions_with_dead_rows()
        .await
        .expect("reads the partitions")
        .pop_first()
        .expect("the patched partition");
    let rewrite = PartitionRewrite::ApplyPatches;
    ch.submit_rewrite(&partition, rewrite)
        .await
        .expect("submits");
    let mutation_count = async |table: &str, condition: &str| {
        client
            .query(&format!(
                "SELECT count() FROM system.mutations WHERE database = currentDatabase() \
                 AND table = {{table:String}} AND NOT is_done AND {condition}"
            ))
            .param("table", table)
            .fetch_one::<u64>()
            .await
            .expect("reads the mutations")
    };
    let failed = "latest_fail_reason != ''";
    tokio::time::timeout(Duration::from_secs(60), async {
        while mutation_count("core_pipeline_range", failed).await == 0
            || mutation_count("migrated", failed).await == 0
        {
            // test-wait: poll both mutation failures for at most a minute.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("both mutations fail");

    ch.is_compaction_pending(&partition, rewrite)
        .await
        .expect_err("the failed mutation fails the read");
    ch.kill_failed_rewrites().await.expect("kills");
    assert_eq!(mutation_count("core_pipeline_range", "1").await, 0);
    assert_eq!(mutation_count("held", "1").await, 1);
    assert_eq!(mutation_count("migrated", failed).await, 1);
    for sql in [
        "SYSTEM START MERGES held",
        "KILL MUTATION WHERE database = currentDatabase() AND table = 'migrated'",
    ] {
        client.query(sql).execute().await.expect("runs");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_newest_runs_read_newest_first_ended_or_not_a_page_at_a_time() {
    let database = DedicatedDatabase::new("newest-runs");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let purge_session = ReplayTrigger::PurgeSession {
        tenant_id: tenant,
        harness: "claude-code".parse().expect("a valid kind"),
        session_id: SessionId::from_bytes(random().to_be_bytes()),
    };

    // Two purges that list no steps and end with their rewrite, each followed by a run that
    // hasn't listed its steps yet.
    let mut keys = Vec::new();
    for (trigger, has_ended) in [
        (purge_session, true),
        (ReplayTrigger::All, false),
        (ReplayTrigger::PurgeSecret, true),
        (ReplayTrigger::All, false),
    ] {
        let run = pg.start_replay(&trigger).await.expect("starts");
        if has_ended {
            pg.list_steps(run.replay, &[]).await.expect("lists");
            pg.end_purge(run.replay).await.expect("ends");
        }
        keys.push(run.key);
    }
    keys.reverse();

    let runs = pg
        .read_newest_replays(None, 10)
        .await
        .expect("reads the runs");
    assert_eq!(runs.iter().map(|run| run.key).collect::<Vec<_>>(), keys);
    assert_eq!(
        runs.iter()
            .map(|run| (run.trigger, run.ended_at.is_some()))
            .collect::<Vec<_>>(),
        [
            (ReplayTriggerKind::All, false),
            (ReplayTriggerKind::PurgeSecret, true),
            (ReplayTriggerKind::All, false),
            (ReplayTriggerKind::PurgeSession, true),
        ]
    );
    assert!(
        runs.iter().all(|run| run
            .ended_at
            .is_none_or(|ended_at| ended_at >= run.started_at)),
        "{runs:?}"
    );

    let newest = pg
        .read_newest_replays(None, 2)
        .await
        .expect("reads the runs");
    assert_eq!(
        newest.iter().map(|run| run.key).collect::<Vec<_>>(),
        keys[..2]
    );

    // The next page starts below the last run's row.
    let before = newest.last().map(|run| run.row_id);
    let older = pg
        .read_newest_replays(before, 2)
        .await
        .expect("reads the runs");
    assert_eq!(
        older.iter().map(|run| run.key).collect::<Vec<_>>(),
        keys[2..]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn listing_a_runs_steps_clears_the_stall_a_failed_listing_left() {
    let database = DedicatedDatabase::new("listing-clears-stall");
    let pg = connect((*database).clone()).await.pg;
    let run = pg.start_replay(&ReplayTrigger::All).await.expect("starts");
    pg.record_replay_failure(run.replay, "cannot read the session index")
        .await
        .expect("records the failure");

    pg.list_steps(run.replay, &[]).await.expect("lists");

    let runs = pg
        .read_newest_replays(None, 10)
        .await
        .expect("reads the runs");
    let [listed] = runs.as_slice() else {
        panic!("one run: {runs:?}");
    };
    assert_eq!(listed.key, run.key);
    assert!(listed.ended_at.is_some(), "{listed:?}");
    assert_eq!(listed.stall, None);
}

// A replay step's swap keeps the first row per `event_id`, as a fresh normalize does: a staged row
// whose `event_id` is stored outside the step's scope stays out, whether the stored row is another
// session's, names no session in a table whose session column is nullable, or was written after the
// step staged its rows. A batch of sessions stages such a row, since it checks staging alone, and
// the swap alone leaves it out.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_swap_keeps_the_stored_row_of_an_event_outside_its_scope() {
    let database = DedicatedDatabase::new("swap-first-row");
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let s = Stores {
        ch: clickhouse,
        pg: postgres,
    };
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let harness: HarnessKind = "test-replay".parse().expect("a valid kind");
    let stream = "test-replay.events";
    let (session, other) = (
        SessionId::from_bytes(1_u128.to_be_bytes()),
        SessionId::from_bytes(2_u128.to_be_bytes()),
    );
    let sample = |event: u128, session_id: Option<SessionId>, account: &str| {
        let header = header(tenant, EventId::from_bytes(event.to_be_bytes()), stream);
        CoreRow::QuotaSample(Box::new(scry_schema::QuotaSampleRow {
            fetched_at: header.ts,
            header,
            harness: harness.clone(),
            session_id,
            account: Some(account.into()),
            window: "five_hour".parse().expect("a valid window"),
            window_minutes: None,
            used_basis_points: None,
            resets_at: None,
            source: scry_schema::QuotaSource::UsageRequest,
            claude_code_extra_usage_used_cents: None,
            claude_code_extra_usage_is_enabled: None,
            claude_code_extra_usage_disabled_reason: None,
            claude_code_extra_usage_is_spend_limit_reached: None,
            claude_code_extra_usage_is_user_disabled: None,
            claude_code_extra_usage_monthly_limit_cents: None,
            claude_code_extra_usage_currency: None,
            codex_is_ordinary_usage_allowed: None,
            codex_has_credits: None,
            codex_plan_type: None,
        }))
    };
    write_rows(
        &s,
        vec![
            sample(1, None, "stored"),
            sample(2, Some(other), "stored"),
            sample(3, Some(session), "old"),
        ],
    )
    .await;

    // The step stages each of its session's rows, those of the events stored outside its scope
    // included: its staging check reads staging alone.
    let trigger = ReplayTrigger::Session {
        tenant_id: tenant,
        harness: harness.clone(),
        session_id: session,
    };
    s.pg.start_replay(&trigger).await.expect("starts");
    let step = begin_one(&s.pg).await.expect("a step");
    let scope = ReplayScope::Sessions {
        tenant_id: tenant,
        session_ids: Box::new([session]),
        streams: Box::new([stream.parse().expect("a valid stream")]),
    };
    s.ch.create_staging_tables().await.expect("creates");
    let staged =
        TableRows::group([1, 2, 3, 4].map(|event| sample(event, Some(session), "replayed")))
            .pop()
            .expect("one table");
    assert_eq!(
        s.ch.stage_replayed_core(staged, step.insert_group(0), &scope)
            .await
            .expect("stages")
            .row_count,
        4,
        "a sessions scope stages the events stored outside it, which the swap leaves out"
    );

    // A live pass writes the last event's row before the swap.
    write_rows(&s, vec![sample(4, None, "late")]).await;
    swap(&s, &scope).await;

    let rows: Vec<(String, String)> = raw_client(Some(&database))
        .query(
            "SELECT lower(hex(event_id)), assumeNotNull(account) FROM core_quota_sample \
             WHERE tenant_id = {tenant:UUID} ORDER BY event_id, account",
        )
        .param("tenant", tenant.to_string())
        .fetch_all()
        .await
        .expect("reads");
    let event =
        |n: u128| EventId::<scry_schema::AnyEntity>::from_bytes(n.to_be_bytes()).to_string();
    assert_eq!(
        rows,
        [
            (event(1), "stored".to_owned()),
            (event(2), "stored".to_owned()),
            (event(3), "replayed".to_owned()),
            (event(4), "late".to_owned()),
        ]
    );
}

// The existence check filters a table's rows by session exactly where the table's sort key starts
// with the session, so the filter prunes granules.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_check_filters_by_session_exactly_the_tables_sorted_by_session() {
    let s = stores().await;
    let keys: BTreeMap<String, String> = raw_client(Some(s.ch.database()))
        .query(
            "SELECT name, sorting_key FROM system.tables WHERE database = currentDatabase() \
             AND startsWith(name, 'core_')",
        )
        .fetch_all::<(String, String)>()
        .await
        .expect("reads the sort keys")
        .into_iter()
        .collect();
    for &table in CoreTable::ALL {
        let key = &keys[table.as_str()];
        assert_eq!(
            sorts_by_session(table),
            key.starts_with("tenant_id, session_id"),
            "{table}: {key}"
        );
    }
}

// Live inserts, a sessionless replay's staging and every swap find a stored row by the same
// check: in a table sorted by session, a row of a session by its session and id, and a row of no
// session by its id among the null sessions. A batch of sessions stages without reading the core
// table.
#[tokio::test]
#[ignore = "needs the services"]
async fn live_sessionless_staging_and_every_swap_find_the_same_stored_extra_fields() {
    let database = DedicatedDatabase::new("check-by-session");
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let s = Stores {
        ch: clickhouse,
        pg: postgres,
    };
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    // Another owner's stream, whose rows a replay of `stream` leaves stored.
    let (stream, other) = ("test-replay.events", "test-other.events");
    let field = |event: u128, session_id: Option<SessionId>, stream: &str, value: &str| {
        let event_id = EventId::from_bytes(event.to_be_bytes());
        CoreRow::ContentExtraFields(Box::new(scry_schema::ContentExtraFieldRow::new(
            header(tenant, event_id, stream),
            session_id,
            parsed("line"),
            "a.b".to_owned(),
            format!("\"{value}\""),
        )))
    };

    // A live pass finds its own rows stored, of the session and of none.
    let stored = vec![
        field(1, Some(session), other, "stored"),
        field(2, None, other, "stored"),
    ];
    assert_eq!(write_rows(&s, stored.clone()).await, 2);
    assert_eq!(write_rows(&s, stored).await, 0);
    let client = raw_client(Some(&database));
    fill_extra_fields(&client).await;

    // The step stages each of its session's rows, the one stored outside its scope included,
    // since a sessions scope checks staging alone; the swap leaves that one out.
    let trigger = ReplayTrigger::Session {
        tenant_id: tenant,
        harness: "test-replay".parse().expect("a valid kind"),
        session_id: session,
    };
    s.pg.start_replay(&trigger).await.expect("starts");
    let step = begin_one(&s.pg).await.expect("a step");
    let scope = ReplayScope::Sessions {
        tenant_id: tenant,
        session_ids: Box::new([session]),
        streams: Box::new([stream.parse().expect("a valid stream")]),
    };
    s.ch.create_staging_tables().await.expect("creates");
    let staged =
        TableRows::group([1, 3, 4].map(|event| field(event, Some(session), stream, "replayed")))
            .pop()
            .expect("one table");
    assert_eq!(
        s.ch.stage_replayed_core(staged, step.insert_group(0), &scope)
            .await
            .expect("stages")
            .row_count,
        3
    );

    // A live pass stores the third event's row before the swap, which leaves the staged one out.
    assert_eq!(
        write_rows(&s, vec![field(3, Some(session), other, "late")]).await,
        1
    );
    swap(&s, &scope).await;
    assert_extra_fields_deleted_by_key(&client, &database).await;

    // A replay of rows of no session stages the fifth event's but not the stored second's, and
    // its swap leaves out the fifth's once a live pass stores it.
    let sessionless = ReplayScope::Sessionless {
        tenant_id: tenant,
        streams: Box::new([stream.parse().expect("a valid stream")]),
        raw_table: RawTable::Logs,
        blocks: Box::new([1201]),
    };
    assert_no_session_lookup(&s.ch, &sessionless).await;
    let staged = TableRows::group([2, 5].map(|event| field(event, None, stream, "replayed")))
        .pop()
        .expect("one table");
    assert_eq!(
        s.ch.stage_replayed_core(staged, step.insert_group(1), &sessionless)
            .await
            .expect("stages")
            .row_count,
        1
    );
    assert_eq!(write_rows(&s, vec![field(5, None, other, "late")]).await, 1);
    swap(&s, &sessionless).await;

    let rows: Vec<(u128, String)> = client
        .query(
            "SELECT reinterpretAsUInt128(reverse(event_id)), value FROM core_content_extra_fields \
             WHERE tenant_id = {tenant:UUID} AND value != 'filler' ORDER BY event_id",
        )
        .param("tenant", tenant.to_string())
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(
        rows,
        [
            (1, "\"stored\"".to_owned()),
            (2, "\"stored\"".to_owned()),
            (3, "\"late\"".to_owned()),
            (4, "\"replayed\"".to_owned()),
            (5, "\"late\"".to_owned()),
        ]
    );
}

/// Copies the one row of a session in `core_content_extra_fields` to 100,000 other sessions of its
/// tenant, a dozen ClickHouse granules, with the value `filler`.
async fn fill_extra_fields(client: &clickhouse::Client) {
    client
        .query(
            "INSERT INTO core_content_extra_fields \
             SELECT * REPLACE (randomFixedString(16) AS event_id, \
               toNullable(randomFixedString(16)) AS session_id, 'filler' AS value) \
             FROM core_content_extra_fields \
             WHERE session_id IS NOT NULL AND arrayJoin(range(100000)) >= 0",
        )
        .execute()
        .await
        .expect("writes the other sessions' rows");
}

/// Asserts that the one delete from `core_content_extra_fields` in `database` read its sessions'
/// granules, not the whole table.
async fn assert_extra_fields_deleted_by_key(client: &clickhouse::Client, database: &DatabaseName) {
    let (marks_read, marks): (u64, u64) = query_log(
        client,
        OwnQueries::InDatabase(database),
        "ProfileEvents['SelectedMarks'], ProfileEvents['SelectedMarksTotal']",
        "type = 'QueryFinish' AND query LIKE 'DELETE FROM core_content_extra_fields%'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert!(marks_read < marks / 2, "{marks_read} of {marks} marks");
}

async fn assert_no_session_lookup(ch: &ClickHouse, scope: &ReplayScope) {
    assert!(
        ch.read_scope_sessions(scope)
            .await
            .expect("reads")
            .is_empty()
    );
    let session_reads: u64 = query_log(
        &raw_client(Some(ch.database())),
        OwnQueries::InDatabase(ch.database()),
        "count()",
        "type = 'QueryFinish' AND startsWith(query, 'SELECT DISTINCT session FROM')",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(session_reads, 0);
}

// A connector's block step, whose rows may name any session, finds a stored row of a session
// outside its scope both when it stages and when it swaps, so the row isn't written twice.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_connector_block_step_finds_a_stored_row_of_any_session_outside_its_scope() {
    let database = DedicatedDatabase::new("check-connector-blocks");
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let s = Stores {
        ch: clickhouse,
        pg: postgres,
    };
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    // Another owner's stream, whose rows a replay of `stream` leaves stored.
    let (stream, other) = ("test-connector.events", "test-other.events");
    let field = |event: u128, stream: &str, value: &str| {
        let event_id = EventId::from_bytes(event.to_be_bytes());
        CoreRow::ContentExtraFields(Box::new(scry_schema::ContentExtraFieldRow::new(
            header(tenant, event_id, stream),
            Some(session),
            parsed("line"),
            "a.b".to_owned(),
            format!("\"{value}\""),
        )))
    };
    assert_eq!(
        write_rows(
            &s,
            vec![field(1, other, "stored"), field(2, stream, "stored")]
        )
        .await,
        2
    );

    // The step stages its rows but the first event's, stored outside its scope, and its swap
    // leaves out the third's once a live pass stores it.
    let started =
        s.pg.start_replay(&ReplayTrigger::Owner {
            owner: "test-connector".parse().expect("a valid id"),
        })
        .await
        .expect("starts");
    s.pg.list_steps(
        started.replay,
        &[ReplayStep::Blocks {
            tenant_id: tenant,
            owner: "test-connector".parse().expect("a valid id"),
            raw_table: RawTable::Logs,
            blocks: Box::new([1201]),
        }],
    )
    .await
    .expect("lists");
    let step = begin_one(&s.pg).await.expect("a step");
    let scope = ReplayScope::ConnectorBlocks {
        tenant_id: tenant,
        streams: Box::new([stream.parse().expect("a valid stream")]),
        raw_table: RawTable::Logs,
        blocks: Box::new([1201]),
        purge_reach: PurgeReach::default(),
    };
    assert_eq!(
        s.ch.read_scope_sessions(&scope).await.expect("reads"),
        BTreeSet::from([session])
    );
    s.ch.create_staging_tables().await.expect("creates");
    let staged = TableRows::group([1, 2, 3].map(|event| field(event, stream, "replayed")))
        .pop()
        .expect("one table");
    assert_eq!(
        s.ch.stage_replayed_core(staged, step.insert_group(0), &scope)
            .await
            .expect("stages")
            .row_count,
        2
    );
    assert_eq!(write_rows(&s, vec![field(3, other, "late")]).await, 1);
    swap(&s, &scope).await;

    let rows: Vec<(u128, String)> = raw_client(Some(&database))
        .query(
            "SELECT reinterpretAsUInt128(reverse(event_id)), value FROM core_content_extra_fields \
             WHERE tenant_id = {tenant:UUID} ORDER BY event_id",
        )
        .param("tenant", tenant.to_string())
        .fetch_all()
        .await
        .expect("reads");
    assert_eq!(
        rows,
        [
            (1, "\"stored\"".to_owned()),
            (2, "\"replayed\"".to_owned()),
            (3, "\"late\"".to_owned()),
        ]
    );
}

// A swap changes several tables at once, and each table still ends with exactly its staged rows of
// the scope: tables with stored rows and none staged lose them, and another session keeps its own.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_swap_replaces_the_scope_rows_of_every_table_a_few_tables_at_a_time() {
    let database = DedicatedDatabase::new("swap-tables");
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let s = Stores {
        ch: clickhouse,
        pg: postgres,
    };
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let UnitRows { unit, rows: stored } = every_table(tenant);
    let UnitRows {
        unit: other,
        rows: others,
    } = every_table(tenant);
    let session = unit.session();
    write_rows(&s, [stored.clone(), others.clone()].concat()).await;

    // The step stages new rows of the session in most of the tables it holds rows in.
    let turn = TurnId::from_bytes(random_bytes());
    let mut staged = other_table_rows(tenant, session, turn);
    staged.push(llm_call(tenant, session, turn, 9));
    let trigger = ReplayTrigger::Session {
        tenant_id: tenant,
        harness: "test-replay".parse().expect("a valid kind"),
        session_id: session,
    };
    s.pg.start_replay(&trigger).await.expect("starts");
    let step = begin_one(&s.pg).await.expect("a step");
    let streams: BTreeSet<StreamName> = stored
        .iter()
        .chain(&staged)
        .map(|row| row.header().stream.clone())
        .collect();
    let scope = ReplayScope::Sessions {
        tenant_id: tenant,
        session_ids: Box::new([session]),
        streams: streams.into_iter().collect(),
    };
    s.ch.create_staging_tables().await.expect("creates");
    let mut written = 0;
    for rows in TableRows::group(staged.clone()) {
        written +=
            s.ch.stage_replayed_core(rows, step.insert_group(0), &scope)
                .await
                .expect("stages")
                .row_count;
    }
    assert_eq!(written, staged.len());

    swap(&s, &scope).await;

    let sorted = |mut rows: Vec<CoreRow>| {
        rows.sort_by_key(|row| (row.table(), row.header().event_id));
        rows
    };
    // A session's read takes Codex spans by their trace, which both sessions' fixtures share.
    let read = async |session| {
        let mut rows =
            s.ch.read_unit(tenant, Unit::Session(session), CoreTable::ALL)
                .await
                .expect("reads");
        rows.retain(|row| row.session_id() == Some(session));
        sorted(rows)
    };
    assert_eq!(read(session).await, sorted(staged));
    assert_eq!(read(other.session()).await, sorted(others));

    // One table at a time, each table's delete starts right before its own insert; a few at a
    // time, the first tables' deletes start together.
    let mut started: Vec<(i64, i64, String, bool)> = query_log(
        &raw_client(Some(&database)),
        OwnQueries::InDatabase(&database),
        "toUnixTimestamp64Micro(query_start_time_microseconds), \
         toUnixTimestamp64Micro(event_time_microseconds), \
         extract(query, 'core_[a-z0-9_]+'), startsWith(query, 'DELETE')",
        "type = 'QueryFinish' AND is_initial_query \
         AND (Settings['lightweight_delete_mode'] = 'lightweight_update_force' \
           OR Settings['insert_deduplicate'] = '0')",
    )
    .await
    .fetch_all()
    .await
    .expect("reads the query log");
    started.sort();
    assert!(
        started
            .windows(2)
            .any(|pair| matches!(pair, [(_, _, table, true), (_, _, next, _)] if table != next)),
        "{started:?}"
    );

    // No more than 4 tables (`TABLES_SWAPPED_AT_ONCE`) swap at once.
    let (table_count, most_at_once) = swaps_at_once(&started);
    assert!(table_count > 4, "{started:?}");
    assert!(most_at_once <= 4, "{most_at_once} at once: {started:?}");
}

// A batch's swap of a table whose staged rows pass the budget goes a group of sessions at a
// time, so a reader misses a session's rows only while its own group swaps.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_batch_swaps_a_table_in_groups_of_sessions_within_its_byte_budget() {
    let database = DedicatedDatabase::new("swap-groups");
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated((*database).clone(), &[core_migrations()]).await;
    let s = Stores {
        ch: clickhouse,
        pg: postgres,
    };
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let [first, second] = [(); 2].map(|()| every_table(tenant));
    let sessions = [first.unit.session(), second.unit.session()];
    write_rows(&s, [first.rows.clone(), second.rows.clone()].concat()).await;

    // Each session stages a new call; every other row of theirs goes.
    let staged: Vec<CoreRow> = sessions
        .iter()
        .map(|&session| llm_call(tenant, session, TurnId::from_bytes(random_bytes()), 9))
        .collect();
    let steps: Vec<ReplayStep> = sessions
        .iter()
        .map(|&session_id| ReplayStep::Session {
            tenant_id: tenant,
            harness: "test-replay".parse().expect("a valid kind"),
            session_id,
        })
        .collect();
    let run =
        s.pg.start_replay(&ReplayTrigger::All)
            .await
            .expect("starts");
    s.pg.list_steps(run.replay, &steps).await.expect("lists");
    let [step, ..] = &begin_steps(&s.pg, NonZeroU32::new(2).expect("2 is not zero")).await[..]
    else {
        panic!("a batch");
    };
    let streams: BTreeSet<StreamName> = [&first.rows, &second.rows, &staged]
        .into_iter()
        .flatten()
        .map(|row| row.header().stream.clone())
        .collect();
    let scope = ReplayScope::Sessions {
        tenant_id: tenant,
        session_ids: Box::new(sessions),
        streams: streams.into_iter().collect(),
    };
    s.ch.create_staging_tables().await.expect("creates");
    for rows in TableRows::group(staged.clone()) {
        s.ch.stage_replayed_core(rows, step.insert_group(0), &scope)
            .await
            .expect("stages");
    }

    // A budget of 1 byte: each session that stages a row swaps alone.
    let cursors = s.pg.lock_cursors(&[scan_key()]).await.expect("locks");
    let monitor_runs = s.pg.exclude_monitor_runs().await.expect("locks");
    let staged_swap = s.ch.read_staged_swap(&scope).await.expect("reads tables");
    s.ch.swap_staged(staged_swap, 1, &cursors, &monitor_runs)
        .await
        .expect("swaps");
    monitor_runs.release().await.expect("releases");
    cursors.release().await.expect("releases");

    for (session, row) in sessions.into_iter().zip(staged) {
        let mut rows =
            s.ch.read_unit(tenant, Unit::Session(session), CoreTable::ALL)
                .await
                .expect("reads");
        rows.retain(|row| row.session_id() == Some(session));
        assert_eq!(rows, [row]);
    }
    let deletes = |table: CoreTable| {
        let client = raw_client(Some(&database));
        let database = &database;
        async move {
            query_log(
                &client,
                OwnQueries::InDatabase(database),
                "count()",
                "type = 'QueryFinish' AND query_kind = 'Delete' \
                 AND startsWith(query, concat('DELETE FROM ', {table:String}, ' '))",
            )
            .await
            .param("table", table.to_string())
            .fetch_one::<u64>()
            .await
            .expect("reads the query log")
        }
    };
    // The calls' table swaps a group per session; a table they only delete from, in one.
    assert_eq!(deletes(CoreTable::LlmCall).await, 2);
    assert_eq!(deletes(CoreTable::Message).await, 1);
}

/// How many tables the swap's queries, (start, finish, table, is a delete) each, changed, and
/// the most that swapped at once, each from its delete's start to its insert's finish.
fn swaps_at_once(queries: &[(i64, i64, String, bool)]) -> (usize, i32) {
    let mut swaps: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    for (start, finish, table, _) in queries {
        let swap = swaps.entry(table).or_insert((*start, *finish));
        *swap = (swap.0.min(*start), swap.1.max(*finish));
    }
    // A finish sorts before a start at the same instant, so a swap that ends frees its place.
    let mut edges: Vec<(i64, i32)> = swaps
        .values()
        .flat_map(|&(start, finish)| [(start, 1), (finish, -1)])
        .collect();
    edges.sort_unstable();
    let most_at_once = edges
        .iter()
        .scan(0, |running, &(_, step)| {
            *running += step;
            Some(*running)
        })
        .max()
        .unwrap_or(0);
    (swaps.len(), most_at_once)
}

#[tokio::test]
#[ignore = "needs the services"]
async fn held_replay_steps_take_turns() {
    let database = DedicatedDatabase::new("held");
    let pg = connect((*database).clone()).await.pg;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let group = |block| ReplayStep::Blocks {
        tenant_id: tenant,
        owner: "claude-code".parse().expect("a valid id"),
        raw_table: RawTable::Logs,
        blocks: Box::new([block]),
    };
    let run = pg
        .start_replay(&ReplayTrigger::All)
        .await
        .expect("starts")
        .replay;
    pg.list_steps(run, &[group(1), group(2)])
        .await
        .expect("lists");
    let begin_and_hold = async || {
        let step = begin_one(&pg).await.expect("a step");
        pg.hold_step(&step, "waits").await.expect("holds");
        step.ordinal
    };

    assert_eq!(begin_and_hold().await, 0);
    assert_eq!(begin_and_hold().await, 1);
    assert_eq!(begin_and_hold().await, 0, "the longest held goes first");
    assert_eq!(begin_and_hold().await, 1);
}

/// Writes an empty batch of `codex.tier`'s links for `tenant`'s `session`.
async fn write_tier_batch(s: &Stores, tenant: TenantId, session: SessionId) {
    raw_client(Some(s.ch.database()))
        .query(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
                unit_version, unit_digest, kind, child_event_id, parent_event_id) \
             SELECT {tenant:UUID}, {linker:String}, 1, toFixedString(unhex({session:String}), 16), \
                1, 0, toFixedString(unhex(repeat('00', 16)), 16), 'batch', \
                toFixedString(unhex({session:String}), 16), NULL",
        )
        .param("tenant", tenant.to_string())
        .param("linker", scry_schema::CODEX_TIER_LINKER)
        .param("session", session.to_string())
        .execute()
        .await
        .expect("writes a tier batch");
}

/// The stored call lines' columns, as the rule's `INSERT` lists them.
fn call_line_columns() -> String {
    scry_schema::CALL_LINE_COLUMNS
        .iter()
        .map(|column| column.name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The calls whose lines `session`'s newest call lines batch holds, as the readers read them, in
/// hex.
async fn stored_calls(s: &Stores, tenant: TenantId, session: SessionId) -> Vec<String> {
    let sql = format!(
        "SELECT lower(hex(llm_call_id)) FROM {} ORDER BY 1",
        scry_query::stored_call_lines_sql(
            scry_query::TenantCondition::Bound,
            "session_id = toFixedString(unhex({session:String}), 16)"
        )
    );
    raw_client(Some(s.ch.database()))
        .query(&sql)
        .param("tenant_id", tenant.to_string())
        .param("session", session.to_string())
        .fetch_all()
        .await
        .expect("reads the stored lines")
}

/// The call lines' rule as their consumer stores it.
fn call_lines_rule(sql: &str) -> SessionRule<'_> {
    SessionRule {
        sql,
        source: None,
        superseded: Some(PurgedTable::CallLine),
    }
}

/// A rule that stores one call line for each of the bound sessions, whose call has the session's id.
fn one_line_each_sql() -> String {
    format!(
        "INSERT INTO core_llm_call_line (tenant_id, session_id, llm_call_id, line, \
            linker_version, generation, ts) \
         SELECT {{tenant_id:UUID}}, id, id, 1, {{linker_version:UInt32}}, {{generation:UInt64}}, \
            '2100-01-01 01:00:00' \
         FROM (SELECT arrayJoin({}) AS id)",
        scry_query::SESSIONS_PARAM_SQL
    )
}

/// Stores `session`'s call lines as the link loop's consumer does: queues it, then settles its due
/// entry under a generation drawn after the read.
async fn store_session_lines(s: &Stores, tenant: TenantId, session: SessionId) {
    let consumer: LinkerId = scry_query::CALL_LINES_CONSUMER.parse().expect("a valid id");
    let version = scry_query::CALL_LINES_VERSION;
    let unit = Enqueue {
        tenant_id: tenant,
        unit: Unit::Session(session),
        seen_at: time(10),
        ended: true,
    };
    s.pg.enqueue(&consumer, version, CursorPass::Live, &[unit])
        .await
        .expect("enqueues");
    let due =
        s.pg.due(
            &consumer,
            version,
            time(59),
            SettleRule::Idle(Duration::ZERO),
            usize::MAX,
            100,
        )
        .await
        .expect("reads");
    let entry = due
        .into_iter()
        .find(|entry| entry.tenant_id() == tenant)
        .expect("the session is due");
    let pass =
        s.pg.draw_sessions_settle_pass(vec![entry])
            .await
            .expect("draws");
    let sql = scry_query::call_lines_insert_sql(scry_query::SESSIONS_PARAM_SQL);
    let inserted =
        s.ch.settle_sessions(pass, &call_lines_rule(&sql), async |_| Ok(()))
            .await
            .expect("stores the lines");
    for entry in inserted {
        s.pg.dequeue(entry).await.expect("dequeues");
    }
}

// A batch's lines stay readable while its header is its session's newest, through a merge after a
// newer attempt's lines land without a header, as a failed statement leaves them. The next stored
// batch, one statement for both sessions, then deletes every older batch's lines, the failed
// attempt's included, keeping a newer batch whose header isn't in yet and another tenant's lines
// under the same session.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_batchs_call_lines_stay_until_a_newer_header_and_then_go() {
    let s = stores().await;
    let client = raw_client(Some(s.ch.database()));
    let (tenant, other_tenant) = (
        TenantId::from_uuid(Uuid::from_u128(random())),
        TenantId::from_uuid(Uuid::from_u128(random())),
    );
    let (session, other) = (
        SessionId::from_bytes(random_bytes()),
        SessionId::from_bytes(random_bytes()),
    );
    let consumer = scry_query::CALL_LINES_CONSUMER;
    let run = async |sql: String| {
        client
            .query(&sql)
            .param("linker", consumer)
            .execute()
            .await
            .expect("runs");
    };
    let insert_lines_of = |tenant: TenantId, session: SessionId, generation: u64| {
        run(format!(
            "INSERT INTO core_llm_call_line (tenant_id, session_id, llm_call_id, line, \
             linker_version, generation, ts) VALUES ('{tenant}', unhex('{session}'), \
             unhex('{session}'), 1, 1, {generation}, '2100-01-01 01:00:00')"
        ))
    };
    let insert_lines = |session, generation| insert_lines_of(tenant, session, generation);
    let insert_header = |session: SessionId, generation: u64| {
        run(format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
             unit_version, unit_digest, kind, child_event_id) VALUES ('{tenant}', \
             {{linker:String}}, 1, unhex('{session}'), {generation}, 0, \
             unhex(repeat('00', 16)), 'batch', unhex('{session}'))"
        ))
    };
    let generations = async |source: String, tenant: TenantId, session: SessionId| -> Vec<u64> {
        client
            .query(&format!(
                "SELECT generation FROM {source} ORDER BY generation"
            ))
            .param("tenant_id", tenant.to_string())
            .param("session", session.to_string())
            .fetch_all()
            .await
            .expect("reads the lines")
    };
    let read_newest = |session| {
        generations(
            scry_query::stored_call_lines_sql(
                scry_query::TenantCondition::Bound,
                "session_id = toFixedString(unhex({session:String}), 16)",
            ),
            tenant,
            session,
        )
    };
    let read_stored = |tenant, session| {
        generations(
            "core_llm_call_line WHERE tenant_id = {tenant_id:UUID} \
             AND session_id = toFixedString(unhex({session:String}), 16)"
                .to_owned(),
            tenant,
            session,
        )
    };
    // Generations drawn in order, as the earlier batch, then the failed attempt, draw theirs.
    let earlier = s.pg.draw_generation().await.expect("draws");
    for session in [session, other] {
        insert_lines(session, earlier).await;
        insert_header(session, earlier).await;
    }
    // Another tenant's line under the same session id and an older generation.
    insert_lines_of(other_tenant, session, earlier).await;
    // A failed attempt's lines, which no header names.
    let failed = s.pg.draw_generation().await.expect("draws");
    insert_lines(session, failed).await;
    run("OPTIMIZE TABLE core_llm_call_line PARTITION 210001 FINAL".to_owned()).await;
    assert_eq!(read_newest(session).await, [earlier]);

    // The batch, then a newer attempt in flight above it, whose header isn't in yet.
    let batch =
        s.pg.draw_consumer_batch(
            tenant,
            consumer.parse().expect("a valid id"),
            1,
            Box::new([session, other]),
        )
        .await
        .expect("draws");
    let stored = batch.generation();
    insert_lines(session, stored + 1).await;
    let rule = one_line_each_sql();
    s.ch.store_sessions(&batch, &call_lines_rule(&rule), async |_| Ok(()))
        .await
        .expect("stores");
    assert_eq!(read_newest(session).await, [stored]);
    assert_eq!(read_stored(tenant, session).await, [stored, stored + 1]);
    assert_eq!(read_stored(tenant, other).await, [stored]);
    assert_eq!(read_stored(other_tenant, session).await, [earlier]);
}

// The sessions are bound as raw bytes in a quoted text, so every byte value has to survive it, and
// the statement skips a planner pass that costs more than it saves.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_batch_stores_sessions_of_any_bytes_without_the_comparison_chain_pass() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let consumer: LinkerId = random_name("any-bytes");
    // Every byte value once, in order.
    let byte = |value: usize| u8::try_from(value).expect("below 256");
    let sessions: Vec<SessionId> = (0..16)
        .map(|id| SessionId::from_bytes(std::array::from_fn(|index| byte(id * 16 + index))))
        .collect();
    let batch =
        s.pg.draw_consumer_batch(tenant, consumer.clone(), 1, sessions.clone().into())
            .await
            .expect("draws");
    let rule = one_line_each_sql();
    s.ch.store_sessions(&batch, &call_lines_rule(&rule), async |_| Ok(()))
        .await
        .expect("stores");

    let client = raw_client(Some(s.ch.database()));
    let stored: Vec<String> = client
        .query(
            "SELECT lower(hex(session_id)) FROM core_llm_call_line \
             WHERE tenant_id = {tenant:UUID} ORDER BY session_id",
        )
        .param("tenant", tenant.to_string())
        .fetch_all()
        .await
        .expect("reads the lines");
    let expected: Vec<String> = sessions.iter().map(ToString::to_string).collect();
    assert_eq!(stored, expected);
    let applied: Vec<String> = query_log(
        &client,
        OwnQueries::InsertedUnder(&format!("sessions:{consumer}")),
        "Settings['optimize_and_compare_chain']",
        "type = 'QueryFinish' AND query LIKE 'INSERT INTO core_llm_call_line%'",
    )
    .await
    .fetch_all()
    .await
    .expect("reads the query log");
    assert_eq!(applied, ["0"]);
}

/// Writes one call in each of `sessions` of `tenant` and returns each call's id, in hex.
async fn write_one_call_each(s: &Stores, tenant: TenantId, sessions: &[SessionId]) -> Vec<String> {
    let calls: Vec<CoreRow> = sessions
        .iter()
        .map(|&session| llm_call(tenant, session, TurnId::from_bytes(random_bytes()), 1))
        .collect();
    let ids = calls
        .iter()
        .map(|call| call.header().event_id.to_string())
        .collect();
    write_rows(s, calls).await;
    ids
}

// A statement whose headers failed after its lines landed leaves lines no header names; the next
// statement, over a different set of sessions that holds them, stores each session's lines once as
// the readers read them, and its DELETE removes the failed attempt's lines.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_statements_lines_count_once_after_a_different_set_stores_its_sessions() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let sessions = [(); 3].map(|()| SessionId::from_bytes(random_bytes()));
    let calls = write_one_call_each(&s, tenant, &sessions).await;
    let consumer: LinkerId = scry_query::CALL_LINES_CONSUMER.parse().expect("a valid id");
    let sql = scry_query::call_lines_insert_sql(scry_query::SESSIONS_PARAM_SQL);

    // The first two sessions' lines land, and their headers don't.
    let failed = s.pg.draw_generation().await.expect("draws");
    raw_client(Some(s.ch.database()))
        .query(&sql)
        .param("tenant_id", tenant.to_string())
        .with_setting("param_sessions", scry_query::sessions_param(&sessions[..2]))
        .param("linker_version", scry_query::CALL_LINES_VERSION)
        .param("generation", failed)
        .execute()
        .await
        .expect("stores the lines alone");

    let batch =
        s.pg.draw_consumer_batch(
            tenant,
            consumer,
            scry_query::CALL_LINES_VERSION,
            Box::new([sessions[2], sessions[0], sessions[1]]),
        )
        .await
        .expect("draws");
    s.ch.store_sessions(&batch, &call_lines_rule(&sql), async |_| Ok(()))
        .await
        .expect("stores");
    let stored = batch.generation();
    for (session, call) in sessions.iter().zip(&calls) {
        assert_eq!(
            stored_calls(&s, tenant, *session).await,
            std::slice::from_ref(call)
        );
    }
    let generations: Vec<u64> = raw_client(Some(s.ch.database()))
        .query("SELECT DISTINCT generation FROM core_llm_call_line WHERE tenant_id = ? ORDER BY 1")
        .bind(tenant.to_string())
        .fetch_all()
        .await
        .expect("reads the lines");
    assert_eq!(
        generations,
        [stored],
        "the failed attempt's lines are deleted"
    );
}

// A pass draws its generation after its due read, above the generation its entry read, so a row
// that lands after the pass's statement read the session still reaches a newer batch: its enqueue
// moves the entry's generation, the dequeue keeps the entry, and the next pass draws above that
// enqueue.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_row_landing_after_a_pass_read_is_stored_by_the_next_pass_at_a_newer_generation() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    let consumer: LinkerId = scry_query::CALL_LINES_CONSUMER.parse().expect("a valid id");
    let version = scry_query::CALL_LINES_VERSION;
    let sql = scry_query::call_lines_insert_sql(scry_query::SESSIONS_PARAM_SQL);
    let enqueue = async || {
        let unit = Enqueue {
            tenant_id: tenant,
            unit: Unit::Session(session),
            seen_at: time(10),
            ended: true,
        };
        s.pg.enqueue(&consumer, version, CursorPass::Live, &[unit])
            .await
            .expect("enqueues");
    };
    let due = async || {
        s.pg.due(
            &consumer,
            version,
            time(59),
            SettleRule::Idle(Duration::ZERO),
            usize::MAX,
            100,
        )
        .await
        .expect("reads")
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .collect::<Vec<_>>()
    };
    let mut calls = write_one_call_each(&s, tenant, &[session]).await;
    enqueue().await;

    // A pass reads its entry, draws, and stores; a second call lands, and is queued, before its
    // dequeue.
    let [read] = <[QueueEntry; 1]>::try_from(due().await).expect("one entry");
    let read_generation = read.generation();
    let pass =
        s.pg.draw_sessions_settle_pass(vec![read])
            .await
            .expect("draws");
    assert!(
        pass.batch().generation() > read_generation,
        "drawn after the entry's read"
    );
    let inserted =
        s.ch.settle_sessions(pass, &call_lines_rule(&sql), async |_| Ok(()))
            .await
            .expect("stores");
    calls.extend(write_one_call_each(&s, tenant, &[session]).await);
    enqueue().await;
    for entry in inserted {
        s.pg.dequeue(entry).await.expect("dequeues");
    }

    // The entry stays, at the second enqueue's generation, and the next pass stores both calls
    // under a generation drawn above it.
    let [read] = <[QueueEntry; 1]>::try_from(due().await).expect("still queued");
    assert!(
        read.generation() > read_generation,
        "moved by the second enqueue"
    );
    let read_generation = read.generation();
    let pass =
        s.pg.draw_sessions_settle_pass(vec![read])
            .await
            .expect("draws");
    assert!(
        pass.batch().generation() > read_generation,
        "drawn after the entry's read"
    );
    let inserted =
        s.ch.settle_sessions(pass, &call_lines_rule(&sql), async |_| Ok(()))
            .await
            .expect("stores");
    for entry in inserted {
        s.pg.dequeue(entry).await.expect("dequeues");
    }
    calls.sort();
    assert_eq!(stored_calls(&s, tenant, session).await, calls);
    assert_eq!(due().await, [], "dequeued once its newest row is stored");
}

/// Asserts that the call lines' plan `plan` on `database` reads Codex's spans, which are keyed
/// by trace, by their session through the session id's skip index.
fn assert_spans_read_by_their_session(plan: &str, database: &DatabaseName) {
    let span_reads: Vec<&str> = plan
        .split("ReadFromMergeTree (")
        .filter(|read| read.starts_with(&format!("{database}.core_codex_llm_call_span)")))
        .collect();
    assert!(
        !span_reads.is_empty()
            && span_reads
                .iter()
                .all(|read| read.contains("session_id_idx")),
        "{plan}"
    );
}

/// Asserts that the call lines' plan `plan`, read into `conditions`, reads exactly the tables
/// whose rows queue a session's call lines, but the end fact, and the links and the lines a
/// deletion kept, which no later row changes.
fn assert_reads_what_queues(plan: &str, conditions: &[(&str, &str)]) {
    let read: BTreeSet<&str> = conditions
        .iter()
        .map(|(read, _)| read.rsplit('.').next().expect("a table"))
        .collect();
    let queued: BTreeSet<&str> = scry_query::CALL_LINES_READS
        .iter()
        .filter(|&&table| table != CoreTable::SessionEnd)
        .map(|table| table.as_str())
        .chain([LinkRow::TABLE, scry_schema::CALL_LINE_TABLE])
        .collect();
    assert_eq!(read, queued, "{plan}");
}

// A session's rewrite reads its own rows: each table whose key its sessions lead, or whose rows
// they name, is read by the tenant and those sessions or the calls' ids at every read, the Codex
// session samples by their harness, and the account samples a day either side of the session's
// own calls, whatever the tenant's other sessions hold.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_sessions_call_lines_read_by_its_own_key() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let UnitRows { unit, rows } = every_table(tenant);
    // A call and a facet of another session, days after and before this session's, which would
    // widen the samples' span if the rewrite read them.
    let other = SessionId::from_bytes(random_bytes());
    let elsewhere: Vec<CoreRow> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::LlmCall(call) => {
                let mut call = call.clone();
                call.header.event_id = EventId::from_bytes(random_bytes());
                call.header.ts += TimeDelta::days(10);
                call.step.session_id = other;
                Some(CoreRow::LlmCall(call))
            }
            CoreRow::LlmCallOtel(facet) => {
                let mut facet = facet.clone();
                facet.header.event_id = EventId::from_bytes(random_bytes());
                facet.header.ts -= TimeDelta::days(10);
                facet.session_id = other;
                Some(CoreRow::LlmCallOtel(facet))
            }
            _ => None,
        })
        .collect();
    assert_eq!(elsewhere.len(), 2, "one call and one facet elsewhere");
    let calls_at = rows
        .iter()
        .find_map(|row| matches!(row, CoreRow::LlmCall(_)).then(|| row.header().ts))
        .expect("a call");
    write_rows(&s, rows).await;
    write_rows(&s, elsewhere).await;
    // A batch of the session's tier links, so the plan reads them however empty the table is.
    write_tier_batch(&s, tenant, unit.session()).await;
    let insert = scry_query::call_lines_insert_sql("(toFixedString(unhex({session:String}), 16))");
    let select = insert
        .strip_prefix(&format!(
            "INSERT INTO core_llm_call_line ({}) ",
            call_line_columns()
        ))
        .expect("an INSERT … SELECT");
    let plan = raw_client(Some(s.ch.database()))
        .query(&format!("EXPLAIN actions = 1, indexes = 1 {select}"))
        .param("tenant_id", tenant.to_string())
        .param("session", unit.session().to_string())
        .param("linker_version", scry_query::CALL_LINES_VERSION)
        .param("generation", 1_u64)
        .fetch_all::<String>()
        .await
        .expect("explains")
        .join("\n");
    let conditions = key_conditions(&plan);
    assert_reads_what_queues(&plan, &conditions);
    // Each table with the key every read of it carries, and how many of its reads carry another
    // bound instead: the facets' key doesn't hold their session, so the reads of the sessions' own
    // facets and of those their running totals cover show only the tenant, and the account samples
    // are read by instant, checked below. The kept lines of other sessions' calls are read by those
    // calls' ids.
    for (table, key, other_bound) in [
        ("core_llm_call", "session_id in", 0),
        ("core_llm_call_otel", "event_id in", 2),
        ("core_session_metric", "session_id in", 0),
        ("core_claude_code_api_request", "session_id in", 0),
        ("core_turn", "session_id in", 0),
        ("core_claude_code_llm_call_end", "event_id in", 0),
        ("core_claude_code_llm_call_iteration", "session_id in", 0),
        ("core_session_billing", "event_id in", 0),
        ("core_link", "unit in", 0),
        ("core_quota_sample", "harness in", 2),
        ("core_codex_llm_call_span", "tenant_id in", 0),
        ("core_llm_call_line", "session_id in", 1),
    ] {
        let reads: Vec<&str> = conditions
            .iter()
            .filter(|(read, _)| read.ends_with(&format!(".{table}")))
            .map(|(_, condition)| *condition)
            .collect();
        assert!(!reads.is_empty(), "{table} isn't read:\n{plan}");
        assert!(
            reads
                .iter()
                .all(|condition| condition.contains("tenant_id in")),
            "{table}: {reads:?}"
        );
        assert_eq!(
            reads
                .iter()
                .filter(|condition| !condition.contains(key))
                .count(),
            other_bound,
            "{table} by {key}: {reads:?}"
        );
    }
    assert_spans_read_by_their_session(&plan, s.ch.database());
    // The account samples are read from a day before the session's first call to a day after its
    // last. A Codex session's own snapshots are read by its key over its whole history, since its
    // first snapshot after a call decides the call however far after it lies.
    let instant =
        |ts: DateTime<Utc>| format!("'{}.{:09}'", ts.timestamp(), ts.timestamp_subsec_nanos());
    let (start, end) = (
        format!("ts in [{}, +Inf)", instant(calls_at - TimeDelta::days(1))),
        format!("ts in (-Inf, {})", instant(calls_at + TimeDelta::days(1))),
    );
    for (read, condition) in &conditions {
        if read.ends_with(".core_quota_sample") && !condition.contains("harness in") {
            assert!(condition.contains(&start), "starts at {start}: {condition}");
            assert!(condition.contains(&end), "ends at {end}: {condition}");
        }
    }
}

/// Writes the turn of the root session `root`'s prompt, which a person started at `time(0)`, and
/// a Claude Code subagent's call naming it in a session of its own under `root`, as the harness
/// writes them, and returns the subagent's session.
async fn write_prompted_subagent_call(s: &Stores, tenant: TenantId, root: SessionId) -> SessionId {
    let (subagent, turn) = (
        SessionId::from_bytes(random_bytes()),
        TurnId::from_bytes(random_bytes()),
    );
    let CoreRow::LlmCall(mut call) = llm_call(tenant, subagent, turn, 3) else {
        unreachable!("a call");
    };
    call.step.root_session_id = Some(root);
    let prompt = CoreRow::Turn(Box::new(TurnRow {
        header: header(tenant, turn.into(), "synthetic.transcript"),
        step: StepHeader {
            start_time: time(0),
            ..step(root, None)
        },
        native_id: "t-1".parse().expect("valid id"),
        started_by: Some(TurnStarter::Person),
        codex_model_context_window: None,
    }));
    write_rows(s, vec![prompt, CoreRow::LlmCall(call)]).await;
    subagent
}

/// The starter and turn start of each line `session`'s newest call lines batch holds, as the
/// readers read them.
async fn stored_turns(s: &Stores, tenant: TenantId, session: SessionId) -> Vec<(String, String)> {
    let sql = format!(
        "SELECT started_by, toString(turn_start) FROM {} ORDER BY llm_call_id, line",
        scry_query::stored_call_lines_sql(
            scry_query::TenantCondition::Bound,
            "session_id = toFixedString(unhex({session:String}), 16)"
        )
    );
    raw_client(Some(s.ch.database()))
        .query(&sql)
        .param("tenant_id", tenant.to_string())
        .param("session", session.to_string())
        .fetch_all()
        .await
        .expect("reads the stored lines")
}

// A Claude Code subagent's calls name the turn of the user's prompt, which sits in the root
// session, so the subagent's session stored alone, as the consumer stores it, still carries the
// turn's starter and start.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_subagent_session_stored_alone_takes_its_turn_from_its_root_session() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let subagent =
        write_prompted_subagent_call(&s, tenant, SessionId::from_bytes(random_bytes())).await;
    store_session_lines(&s, tenant, subagent).await;
    assert_eq!(
        stored_turns(&s, tenant, subagent).await,
        [(
            "person".to_owned(),
            "2026-01-02 03:04:00.123456789".to_owned()
        )]
    );
}

// A batch that also holds the root session, whose turn its subagent's calls name, stores the
// subagent's lines as the subagent's own batch does.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_batch_holding_the_root_session_stores_a_subagents_lines_as_its_own_batch_does() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let root = SessionId::from_bytes(random_bytes());
    let subagent = write_prompted_subagent_call(&s, tenant, root).await;
    write_rows(
        &s,
        vec![llm_call(
            tenant,
            root,
            TurnId::from_bytes(random_bytes()),
            5,
        )],
    )
    .await;
    store_session_lines(&s, tenant, subagent).await;
    let alone = stored_turns(&s, tenant, subagent).await;
    // One batch of every session of the tenant, the root's included.
    store_call_lines_on(
        &raw_client(Some(s.ch.database())),
        tenant,
        &[root, subagent],
    )
    .await;
    assert_eq!(
        stored_calls(&s, tenant, root).await.len(),
        1,
        "the root is in the batch"
    );
    assert_eq!(stored_turns(&s, tenant, subagent).await, alone);
}

// A root's late turn changes the call lines only of the sessions under that root, at any depth,
// whose calls name the turn, and only within the tenant: another tenant's session row or call,
// with the same ids, counts for neither.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_sessions_naming_a_turn_are_read_under_its_root_at_any_depth_within_the_tenant() {
    let s = stores().await;
    let (a, b) = (
        TenantId::from_uuid(Uuid::from_u128(random())),
        TenantId::from_uuid(Uuid::from_u128(random())),
    );
    let [
        root,
        middle,
        deep,
        other_root,
        elsewhere,
        row_in_b,
        call_in_b,
    ] = [(); 7].map(|()| SessionId::from_bytes(random_bytes()));
    let [turn, other_turn] = [(); 2].map(|()| TurnId::from_bytes(random_bytes()));
    let under = |tenant: TenantId, id: SessionId, parent: SessionId, top: SessionId| {
        CoreRow::Session(Box::new(SessionRow {
            parent_session_id: Some(parent),
            root_session_id: Some(top),
            relation: Some(Relation::Delegate),
            ..root_session(tenant, id, "synthetic.transcript")
        }))
    };
    write_rows(
        &s,
        vec![
            // The middle session's call names another turn of the root; the session below it
            // names the turn.
            under(a, middle, root, root),
            llm_call(a, middle, other_turn, 3),
            under(a, deep, middle, root),
            llm_call(a, deep, turn, 3),
            // A session under another root whose call names the turn.
            under(a, elsewhere, other_root, other_root),
            llm_call(a, elsewhere, turn, 3),
            // A session under the root whose call naming the turn is another tenant's.
            under(a, call_in_b, root, root),
            // A call naming the turn whose session's row under the root is another tenant's.
            llm_call(a, row_in_b, turn, 3),
        ],
    )
    .await;
    write_rows(
        &s,
        vec![
            under(b, row_in_b, root, root),
            llm_call(b, call_in_b, turn, 3),
        ],
    )
    .await;

    assert_eq!(
        s.ch.read_sessions_naming_turns(a, [root], [turn])
            .await
            .expect("reads"),
        [deep]
    );
}

// Two passes over one generation read the same rows, so the batch's token stores its lines once;
// and readers keep only a session's newest batch, so a call a later batch no longer holds, as
// after a replay that drops it, leaves no line, even before a merge.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_sessions_call_lines_store_once_per_generation_and_its_newest_batch_wins() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let (session, turn) = (
        SessionId::from_bytes(random_bytes()),
        TurnId::from_bytes(random_bytes()),
    );
    let calls = [
        llm_call(tenant, session, turn, 1),
        llm_call(tenant, session, turn, 2),
    ];
    let ids: Vec<String> = calls
        .iter()
        .map(|call| call.header().event_id.to_string())
        .collect();
    write_rows(&s, calls.to_vec()).await;
    // One batch stored twice, as a retry of its statement stores it.
    let consumer: LinkerId = scry_query::CALL_LINES_CONSUMER.parse().expect("a valid id");
    let batch =
        s.pg.draw_consumer_batch(
            tenant,
            consumer,
            scry_query::CALL_LINES_VERSION,
            Box::new([session]),
        )
        .await
        .expect("draws");
    let sql = scry_query::call_lines_insert_sql(scry_query::SESSIONS_PARAM_SQL);
    for _ in 0..2 {
        s.ch.store_sessions(&batch, &call_lines_rule(&sql), async |_| Ok(()))
            .await
            .expect("stores the lines");
    }
    let mut expected = ids.clone();
    expected.sort();
    assert_eq!(stored_calls(&s, tenant, session).await, expected);
    let stored: u64 = raw_client(Some(s.ch.database()))
        .query("SELECT count() FROM core_llm_call_line WHERE tenant_id = {tenant:UUID}")
        .param("tenant", tenant.to_string())
        .fetch_one()
        .await
        .expect("counts");
    assert_eq!(stored, 2, "the retry's lines count once");

    let delete = |id: &str| {
        format!(
            "DELETE FROM core_llm_call WHERE tenant_id = '{tenant}' \
             AND event_id = toFixedString(unhex('{id}'), 16)"
        )
    };
    let client = raw_client(Some(s.ch.database()));
    client
        .query(&delete(&ids[0]))
        .execute()
        .await
        .expect("deletes");
    store_session_lines(&s, tenant, session).await;
    assert_eq!(stored_calls(&s, tenant, session).await, [ids[1].clone()]);

    client
        .query(&delete(&ids[1]))
        .execute()
        .await
        .expect("deletes");
    store_session_lines(&s, tenant, session).await;
    assert_eq!(
        stored_calls(&s, tenant, session).await,
        Vec::<String>::new(),
        "an empty newest batch holds no lines"
    );
}

// A quota sample of an account queues the sessions with a stored line of that account and
// harness from the account's sample before its previous one, or the reach before it when there is
// none in it, to the reach after it, and no other.
#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::too_many_lines,
    reason = "one line or sample per bound of the read"
)]
async fn the_sessions_a_quota_sample_bills_are_its_accounts_since_the_sample_before_its_previous() {
    let s = stores().await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let sessions: Vec<SessionId> = (0..13)
        .map(|_| SessionId::from_bytes(random_bytes()))
        .collect();
    let line = |session: SessionId, harness: &str, account: &str, ts: &str| {
        format!(
            "('{tenant}', toFixedString(unhex('{session}'), 16), \
              toFixedString(unhex('{:032x}'), 16), 1, 1, 1, '{ts}', '{harness}', '{account}')",
            random()
        )
    };
    raw_client(Some(s.ch.database()))
        .query(&format!(
            "INSERT INTO core_llm_call_line (tenant_id, session_id, llm_call_id, line, \
             linker_version, generation, ts, harness, account) VALUES {}",
            [
                line(sessions[0], "claude-code", "acct-a", "2026-01-02 03:00:00"),
                line(sessions[1], "claude-code", "acct-a", "2026-01-02 05:00:00"),
                line(sessions[2], "claude-code", "acct-b", "2026-01-02 03:00:00"),
                line(sessions[3], "codex", "acct-a", "2026-01-02 03:00:00"),
                line(sessions[4], "claude-code", "acct-a", "2026-01-02 02:37:00"),
                line(sessions[11], "claude-code", "acct-a", "2026-01-02 02:42:00"),
                line(sessions[7], "claude-code", "acct-a", "2026-01-02 02:47:00"),
                line(sessions[8], "claude-code", "acct-a", "2026-01-02 05:16:00"),
                line(sessions[9], "claude-code", "acct-c", "2026-01-02 01:25:00"),
                line(sessions[10], "claude-code", "acct-c", "2026-01-02 01:05:00"),
                line(sessions[12], "claude-code", "acct-d", "2026-01-02 01:25:00"),
            ]
            .join(", ")
        ))
        .execute()
        .await
        .expect("inserts");
    // A session whose lines aren't stored yet is found by its OTel facets, of its harness only.
    let facet = |session: SessionId, stream: &str| {
        format!(
            "('{tenant}', toFixedString(unhex('{:032x}'), 16), '2026-01-02 03:30:00', \
              '{stream}', toFixedString(unhex('{session}'), 16), 'acct-a')",
            random()
        )
    };
    raw_client(Some(s.ch.database()))
        .query(&format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, account) \
             VALUES {}, {}",
            facet(sessions[5], "claude-code.otel"),
            facet(sessions[6], "codex.otel"),
        ))
        .execute()
        .await
        .expect("inserts");
    // The account's sample before its previous one, at 02:40, bounds the read, so the line at
    // 02:42 is read and the one at 02:37, after the sample at 02:35, isn't. The previous sample's
    // two windows count as one sample, and another account's, harness's or tenant's later one,
    // and the sample's own other window, don't count, so the line at 02:47 is read too.
    let other_tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let sample = |tenant: TenantId, harness: &str, account: &str, ts: &str, window: &str| {
        format!("('{tenant}', '{ts}', '{harness}', '{account}', '{window}', '{ts}')")
    };
    raw_client(Some(s.ch.database()))
        .query(&format!(
            "INSERT INTO core_quota_sample (tenant_id, ts, harness, account, window, fetched_at) \
             VALUES {}",
            [
                sample(
                    tenant,
                    "claude-code",
                    "acct-a",
                    "2026-01-02 02:35:00",
                    "five_hour"
                ),
                sample(
                    tenant,
                    "claude-code",
                    "acct-a",
                    "2026-01-02 02:40:00",
                    "five_hour"
                ),
                sample(
                    tenant,
                    "claude-code",
                    "acct-a",
                    "2026-01-02 02:45:00",
                    "five_hour"
                ),
                sample(
                    tenant,
                    "claude-code",
                    "acct-a",
                    "2026-01-02 02:45:00",
                    "seven_day"
                ),
                sample(
                    tenant,
                    "claude-code",
                    "acct-b",
                    "2026-01-02 02:50:00",
                    "five_hour"
                ),
                sample(
                    other_tenant,
                    "claude-code",
                    "acct-a",
                    "2026-01-02 02:55:00",
                    "five_hour"
                ),
                sample(
                    tenant,
                    "codex",
                    "acct-a",
                    "2026-01-02 03:00:00",
                    "seven_day"
                ),
                sample(
                    tenant,
                    "claude-code",
                    "acct-a",
                    "2026-01-02 03:15:00",
                    "seven_day"
                ),
                sample(
                    tenant,
                    "claude-code",
                    "acct-d",
                    "2026-01-02 03:00:00",
                    "five_hour"
                ),
            ]
            .join(", ")
        ))
        .execute()
        .await
        .expect("inserts");
    let last = Utc
        .with_ymd_and_hms(2026, 1, 2, 3, 15, 0)
        .single()
        .expect("a time");
    let read_since = |account: &'static str, first| {
        s.ch.read_account_sessions(
            tenant,
            &HarnessKind::ClaudeCode,
            account,
            first..=last,
            TimeDelta::hours(2),
        )
    };
    let read = |account| read_since(account, last);
    // The line at 05:16 lies past the reach after the fetch.
    let mut expected = [
        sessions[0],
        sessions[1],
        sessions[5],
        sessions[7],
        sessions[11],
    ];
    expected.sort_by_key(ToString::to_string);
    assert_eq!(read("acct-a").await.expect("reads"), expected);
    // Read with the sample at 02:45, whose sample before its previous one is at 02:35, it also
    // reaches the line at 02:37.
    let mut both = [&expected[..], &[sessions[4]]].concat();
    both.sort_by_key(ToString::to_string);
    assert_eq!(
        read_since("acct-a", last - TimeDelta::minutes(30))
            .await
            .expect("reads"),
        both
    );
    // An account with no earlier sample reads back the reach: 1 h 50 min before the fetch, not
    // 2 h 10 min.
    assert_eq!(read("acct-c").await.expect("reads"), [sessions[9]]);
    // So does an account with only its previous sample in reach, at 03:00, since a call before
    // that sample can wait on this one as its next.
    assert_eq!(read("acct-d").await.expect("reads"), [sessions[12]]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn guarded_tool_input_reveals_match_the_selected_row_and_session() {
    let s = stores().await;
    let UnitRows { unit, mut rows } = every_table(site_tenant());
    let call = rows
        .iter_mut()
        .find_map(|row| match row {
            CoreRow::ContentToolIo(input) => {
                input.arguments = "[secret:test:0]".into();
                input.secrets = vec!["synthetic-tool-input".into()].into_boxed_slice();
                input.header.normalizer_version = 2;
                Some(input.header.event_id)
            }
            _ => None,
        })
        .expect("a tool input fixture");
    write_rows(&s, rows).await;
    let source = SecretsRow::ToolInput(call);
    let expected = content_revision(&s.ch, unit.session(), source).await;
    assert_eq!(
        s.ch.read_content_secrets(site_tenant(), unit.session(), source, expected)
            .await
            .expect("guarded reveal"),
        Some(vec!["synthetic-tool-input".to_owned()])
    );
    let other_tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    assert_eq!(
        s.ch.read_content_secrets(other_tenant, unit.session(), source, expected)
            .await
            .expect("another tenant's read"),
        None
    );
    let stale = scry_query::PickedRevision {
        normalizer_version: expected.normalizer_version + 1,
        ..expected
    };
    assert_eq!(
        s.ch.read_content_secrets(site_tenant(), unit.session(), source, stale)
            .await
            .expect("stale guarded read"),
        None
    );
    let changed_content = scry_query::PickedRevision {
        content_hash: expected.content_hash ^ 1,
        ..expected
    };
    assert_eq!(
        s.ch.read_content_secrets(site_tenant(), unit.session(), source, changed_content)
            .await
            .expect("same-version content change"),
        None
    );
    assert_eq!(
        s.ch.read_content_secrets(
            site_tenant(),
            "ffffffffffffffffffffffffffffffff"
                .parse()
                .expect("another session"),
            source,
            expected
        )
        .await
        .expect("other session"),
        None
    );
    let error =
        s.ch.fetch(&query::<serde_json::Value>(
            "SELECT secrets FROM core_content_tool_io",
            vec![],
        ))
        .await
        .expect_err("feature reader cannot read tool secrets");
    assert!(matches!(error, ClickHouseQueryError::Run { .. }));
}

/// The built-in loop monitor, which every tenant has, as the match monitor the fence tests keep
/// runs of.
const LOOP_MONITOR: Uuid = Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0019);

/// A certified SQL's SHA-256, which the store keeps as the runner gives it.
const SQL_SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

// The purge fence: a purge's end waits for a run's write in flight and deletes its rows. Rows of a
// session the purge doesn't name stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn a_purges_end_waits_for_a_match_write_in_flight_and_deletes_its_rows() {
    let database = DedicatedDatabase::new("match-fence");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let pg = Arc::new(pg);
    let mut holder = pg_connection(database.as_str()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    add_tenant(&pg, tenant).await;
    let [purged, kept] = [(); 2].map(|()| SessionId::from_bytes(random_bytes()));
    let began = pg
        .take_fence_generation()
        .await
        .expect("takes a generation");
    let at = |minute: i64| {
        Utc.timestamp_opt(1_700_000_000 + minute * 60, 0)
            .single()
            .expect("a valid time")
    };
    assert_eq!(
        pg.keep_match_run(&match_run(
            tenant,
            LOOP_MONITOR,
            SQL_SHA256,
            at(0),
            began,
            &[purged, kept]
        ))
        .await
        .expect("writes"),
        MatchRunStatus::Kept
    );

    // A run's write in flight: it holds the lock shared and has written a row of the session.
    let mut in_flight = holder.begin().await.expect("begins");
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
        .bind(format!("scry.monitor_matches:{tenant}"))
        .execute(&mut *in_flight)
        .await
        .expect("locks");
    sqlx::query(
        "INSERT INTO monitor_match_runs (tenant_id, monitor_id, scheduled_at, ran_at, \
           sql_sha256, columns, row_count, rows_kept) \
         SELECT tenant_id, monitor_id, $2, $2, sql_sha256, columns, 1, 1 \
         FROM monitor_match_runs WHERE tenant_id = $1",
    )
    .bind(tenant.as_uuid())
    .bind(at(1))
    .execute(&mut *in_flight)
    .await
    .expect("writes the run");
    sqlx::query(
        "INSERT INTO monitor_match_rows (tenant_id, monitor_id, scheduled_at, ordinal, \
           session_id, cells) \
         SELECT tenant_id, monitor_id, $2, 0, $3, '[]' FROM monitor_match_runs \
         WHERE tenant_id = $1 AND scheduled_at = $2",
    )
    .bind(tenant.as_uuid())
    .bind(at(1))
    .bind(purged.as_bytes().as_slice())
    .execute(&mut *in_flight)
    .await
    .expect("writes the row");

    let harness: HarnessKind = "claude-code".parse().expect("a harness");
    let started = pg
        .start_session_purge(tenant, &harness, purged, "local")
        .await
        .expect("starts the purge");
    pg.add_purge_monitor_match_sessions(started.replay, &[purged])
        .await
        .expect("records the session");
    let end = {
        let pg = Arc::clone(&pg);
        tokio::spawn(async move { pg.end_purge(started.replay).await })
    };
    wait_for_blocked_advisory_lock(&pg).await;
    assert!(!end.is_finished(), "the end went ahead of a write");
    in_flight.commit().await.expect("commits");
    tokio::time::timeout(Duration::from_secs(5), end)
        .await
        .expect("the end goes ahead once the write is done")
        .expect("joins")
        .expect("ends");
    assert_eq!(kept_match_sessions(&pg, tenant).await, [kept]);

    holder.close().await.expect("closes");
}

// The purge fence: a run whose query began before a purge ended keeps no rows, whether it writes
// while the purge runs or after it ended; one whose query began after the end keeps them.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_run_whose_query_began_before_a_purge_ended_keeps_no_rows() {
    let database = DedicatedDatabase::new("match-withheld");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    add_tenant(&pg, tenant).await;
    let session = SessionId::from_bytes(random_bytes());
    let run = |minute: i64, began: FenceGeneration| {
        let at = Utc
            .timestamp_opt(1_700_000_000 + minute * 60, 0)
            .single()
            .expect("a valid time");
        match_run(tenant, LOOP_MONITOR, SQL_SHA256, at, began, &[session])
    };
    let began = pg
        .take_fence_generation()
        .await
        .expect("takes a generation");
    let harness: HarnessKind = "claude-code".parse().expect("a harness");
    let started = pg
        .start_session_purge(tenant, &harness, session, "local")
        .await
        .expect("starts the purge");
    let purge = pg
        .read_purge(tenant, started.key)
        .await
        .expect("reads the purge")
        .expect("the purge");
    let withheld = MatchRunStatus::Withheld {
        since: purge.requested_at,
    };

    // While the purge runs.
    assert_eq!(
        pg.keep_match_run(&run(0, began)).await.expect("writes"),
        withheld
    );
    // Once it has ended, since it ended after the query began, even when the database's clock
    // stepped back an hour before the end: the fence orders them by generation.
    pg.end_purge(started.replay).await.expect("ends");
    let mut clock = pg_connection(database.as_str()).await;
    sqlx::query("UPDATE replays SET ended_at = ended_at - interval '1 hour' WHERE replay_id = $1")
        .bind(started.replay.0)
        .execute(&mut clock)
        .await
        .expect("steps the end back");
    clock.close().await.expect("closes");
    assert_eq!(
        pg.keep_match_run(&run(1, began)).await.expect("writes"),
        withheld
    );
    // A query that began after the end keeps its rows.
    let after = pg
        .take_fence_generation()
        .await
        .expect("takes a generation");
    assert_eq!(
        pg.keep_match_run(&run(2, after)).await.expect("writes"),
        MatchRunStatus::Kept
    );
    // A retry of a slot already written writes nothing, though the fence would withhold it now.
    assert_eq!(
        pg.keep_match_run(&run(2, began)).await.expect("writes"),
        MatchRunStatus::AlreadyWritten
    );
    assert_eq!(kept_match_sessions(&pg, tenant).await, [session]);
}

// A run's write takes its tenant's monitor-matches lock shared before it looks for purges, so a
// purge admitted while the write waits on a delete's hold of the lock withholds its rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn a_runs_write_looks_for_purges_once_it_holds_the_match_lock() {
    let database = DedicatedDatabase::new("match-lock");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let pg = Arc::new(pg);
    let mut holder = pg_connection(database.as_str()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    add_tenant(&pg, tenant).await;
    let session = SessionId::from_bytes(random_bytes());
    let began = pg
        .take_fence_generation()
        .await
        .expect("takes a generation");
    let at = Utc
        .timestamp_opt(1_700_000_000, 0)
        .single()
        .expect("a valid time");

    // An earlier purge's delete holds the lock alone.
    let mut delete = holder.begin().await.expect("begins");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("scry.monitor_matches:{tenant}"))
        .execute(&mut *delete)
        .await
        .expect("locks");
    let write = {
        let pg = Arc::clone(&pg);
        let run = match_run(tenant, LOOP_MONITOR, SQL_SHA256, at, began, &[session]);
        tokio::spawn(async move { pg.keep_match_run(&run).await })
    };
    wait_for_blocked_advisory_lock(&pg).await;
    let harness: HarnessKind = "claude-code".parse().expect("a harness");
    let started = pg
        .start_session_purge(tenant, &harness, session, "local")
        .await
        .expect("starts the purge");
    delete.commit().await.expect("commits");

    let purge = pg
        .read_purge(tenant, started.key)
        .await
        .expect("reads the purge")
        .expect("the purge");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), write)
            .await
            .expect("the write goes ahead once the delete is done")
            .expect("joins")
            .expect("writes"),
        MatchRunStatus::Withheld {
            since: purge.requested_at
        }
    );
    assert_eq!(kept_match_sessions(&pg, tenant).await, []);
    holder.close().await.expect("closes");
}

/// A purge of `session`, which `tenant`'s run of the loop monitor kept a row of, with the session
/// recorded as one whose kept match rows it deletes.
async fn purge_of_a_kept_match(
    pg: &Postgres,
    tenant: TenantId,
    session: SessionId,
) -> StartedReplay {
    add_tenant(pg, tenant).await;
    let began = pg
        .take_fence_generation()
        .await
        .expect("takes a generation");
    let at = Utc
        .timestamp_opt(1_700_000_000, 0)
        .single()
        .expect("a valid time");
    pg.keep_match_run(&match_run(
        tenant,
        LOOP_MONITOR,
        SQL_SHA256,
        at,
        began,
        &[session],
    ))
    .await
    .expect("writes");
    let harness: HarnessKind = "claude-code".parse().expect("a harness");
    let started = pg
        .start_session_purge(tenant, &harness, session, "local")
        .await
        .expect("starts the purge");
    pg.add_purge_monitor_match_sessions(started.replay, &[session])
        .await
        .expect("records the session");
    started
}

// A purge deletes only its own tenant's kept match rows, though another tenant's name the same
// session.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_deletes_none_of_another_tenants_match_rows_of_its_session() {
    let database = DedicatedDatabase::new("match-tenants");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let [tenant, other] = [(); 2].map(|()| TenantId::from_uuid(Uuid::from_u128(random())));
    let session = SessionId::from_bytes(random_bytes());
    let started = purge_of_a_kept_match(&pg, tenant, session).await;
    add_tenant(&pg, other).await;
    let generation = pg
        .take_fence_generation()
        .await
        .expect("takes a generation");
    let at = Utc
        .timestamp_opt(1_700_000_000, 0)
        .single()
        .expect("a valid time");
    let run = match_run(other, LOOP_MONITOR, SQL_SHA256, at, generation, &[session]);
    assert_eq!(
        pg.keep_match_run(&run).await.expect("writes"),
        MatchRunStatus::Kept
    );

    pg.end_purge(started.replay).await.expect("ends");
    assert_eq!(kept_match_sessions(&pg, tenant).await, []);
    assert_eq!(kept_match_sessions(&pg, other).await, [session]);
}

// A purge deletes its sessions' kept match rows in the transaction that ends it: while the end
// waits after its delete, another session still sees the rows and the purge unended, and a run's
// write queues behind the end's lock; once the end commits, the rows are gone, and the write,
// whose query began before the end, finds the purge ended at a later generation and keeps none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the services"]
async fn a_purge_deletes_its_match_rows_in_the_transaction_that_ends_it() {
    let database = DedicatedDatabase::new("match-end");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let pg = Arc::new(pg);
    let mut holder = pg_connection(database.as_str()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    let started = purge_of_a_kept_match(&pg, tenant, session).await;
    let began = pg
        .take_fence_generation()
        .await
        .expect("takes a generation");

    // Another session holds the purge's run, so the end stops at its last statement.
    let mut hold = holder.begin().await.expect("begins");
    sqlx::query("SELECT FROM replays WHERE replay_id = $1 FOR UPDATE")
        .bind(started.replay.0)
        .execute(&mut *hold)
        .await
        .expect("holds the run");
    let end = {
        let pg = Arc::clone(&pg);
        tokio::spawn(async move { pg.end_purge(started.replay).await })
    };
    let mut watcher = pg_connection(database.as_str()).await;
    let waits_on_the_run = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_stat_activity \
               WHERE datname = current_database() AND wait_event_type = 'Lock' \
                 AND wait_event IN ('transactionid', 'tuple'))",
        )
        .fetch_one(&mut watcher)
        .await
        .expect("reads the waits")
        {
            // test-wait: poll lock contention until the deadline.
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), waits_on_the_run)
        .await
        .expect("the end waits on the run");
    let write = {
        let pg = Arc::clone(&pg);
        let at = Utc
            .timestamp_opt(1_700_000_060, 0)
            .single()
            .expect("a valid time");
        let run = match_run(tenant, LOOP_MONITOR, SQL_SHA256, at, began, &[session]);
        tokio::spawn(async move { pg.keep_match_run(&run).await })
    };
    wait_for_blocked_advisory_lock(&pg).await;
    let purge = pg
        .read_purge(tenant, started.key)
        .await
        .expect("reads the purge")
        .expect("the purge");
    assert_eq!(purge.ended_at, None);
    assert_eq!(
        kept_match_sessions(&pg, tenant).await,
        [session],
        "the delete is uncommitted"
    );
    assert!(!write.is_finished(), "the write went ahead of the end");

    hold.commit().await.expect("commits");
    tokio::time::timeout(Duration::from_secs(5), end)
        .await
        .expect("the end goes ahead once the run is free")
        .expect("joins")
        .expect("ends");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), write)
            .await
            .expect("the write goes ahead once the end commits")
            .expect("joins")
            .expect("writes"),
        MatchRunStatus::Withheld {
            since: purge.requested_at
        }
    );
    assert_eq!(kept_match_sessions(&pg, tenant).await, []);
    // Ended before the write read it, so only the end's later generation withheld the write.
    let ended = pg
        .read_purge(tenant, started.key)
        .await
        .expect("reads the purge")
        .expect("the purge");
    assert!(ended.ended_at.is_some());
    watcher.close().await.expect("closes");
    holder.close().await.expect("closes");
}

// A purge two runners both end is ended once: the second end deletes no row a run kept after the
// first, and takes no later generation, so a run whose query began between the ends keeps its
// rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn ending_an_ended_purge_again_deletes_no_later_match_rows() {
    let database = DedicatedDatabase::new("match-end-twice");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    let started = purge_of_a_kept_match(&pg, tenant, session).await;
    pg.end_purge(started.replay).await.expect("ends");
    assert_eq!(kept_match_sessions(&pg, tenant).await, []);
    let began = pg
        .take_fence_generation()
        .await
        .expect("takes a generation");
    let run = |seconds: i64| {
        let at = Utc
            .timestamp_opt(1_700_000_000 + seconds, 0)
            .single()
            .expect("a valid time");
        match_run(tenant, LOOP_MONITOR, SQL_SHA256, at, began, &[session])
    };
    assert_eq!(
        pg.keep_match_run(&run(60)).await.expect("writes"),
        MatchRunStatus::Kept
    );

    pg.end_purge(started.replay).await.expect("ends again");
    assert_eq!(kept_match_sessions(&pg, tenant).await, [session]);
    assert_eq!(
        pg.keep_match_run(&run(120)).await.expect("writes"),
        MatchRunStatus::Kept
    );
}

// The end and the delete of a purge's kept match rows commit together: an end whose delete fails
// leaves the purge unended with its rows, so the next pass ends it again and deletes them.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_whose_match_rows_fail_to_delete_stays_unended() {
    let database = DedicatedDatabase::new("match-end-fails");
    let Stores { ch: _, pg } = connect(database.clone()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random_bytes());
    let started = purge_of_a_kept_match(&pg, tenant, session).await;
    execute_as_owner(
        &pg,
        "CREATE FUNCTION refuse_delete() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
           RAISE EXCEPTION 'refused'; END $$",
    )
    .await;
    execute_as_owner(
        &pg,
        "CREATE TRIGGER refuse_delete BEFORE DELETE ON monitor_match_rows FOR EACH ROW \
         EXECUTE FUNCTION refuse_delete()",
    )
    .await;
    let ended_at = async || {
        pg.read_purge(tenant, started.key)
            .await
            .expect("reads the purge")
            .expect("the purge")
            .ended_at
    };

    pg.end_purge(started.replay)
        .await
        .expect_err("the delete fails");
    assert_eq!(ended_at().await, None);
    assert_eq!(kept_match_sessions(&pg, tenant).await, [session]);

    execute_as_owner(&pg, "DROP TRIGGER refuse_delete ON monitor_match_rows").await;
    pg.end_purge(started.replay).await.expect("ends");
    assert!(ended_at().await.is_some());
    assert_eq!(kept_match_sessions(&pg, tenant).await, []);
}

/// The insert of `columns` and each row's values into `table`.
fn insert_values(table: &str, columns: &str, rows: impl Iterator<Item = String>) -> String {
    let rows: Vec<_> = rows.map(|values| format!("({values})")).collect();
    format!("INSERT INTO {table} ({columns}) VALUES {}", rows.join(", "))
}

/// Each session with its root, remote, first branch and thread's branch, empty when unknown.
fn work_facts(tenant: TenantId, rows: &[(u32, u32, &str, &str, &str)]) -> String {
    insert_values(
        "core_session_fact",
        "tenant_id, session_id, root_session_id, harness, start, git_repository_url, git_branch, \
         orchestrator_branch",
        rows.iter().map(|(session, root, remote, branch, thread)| {
            format!(
                "'{tenant}', {}, {}, 'claude-code', '2026-11-01 09:00:00', nullIf('{remote}', ''), \
                 '{branch}', '{thread}'",
                id_literal(*session),
                id_literal(*root)
            )
        }),
    )
}

/// Each session's move to a branch at a time of day.
fn branch_moves(tenant: TenantId, rows: &[(u32, &str, &str)]) -> String {
    insert_values(
        "core_session_event",
        "tenant_id, event_id, ts, stream, session_id, kind, title",
        (1..).zip(rows).map(|(n, (session, time, branch))| {
            format!(
                "'{tenant}', {}, '2026-11-01 {time}:00', 'claude-code.transcript', {}, \
                 'git_branch', '{branch}'",
                id_literal(n),
                id_literal(*session)
            )
        }),
    )
}

/// Each session's link at a time of day to a repository's pull request, with its title.
fn request_links(tenant: TenantId, rows: &[(u32, &str, &str, u64, &str)]) -> String {
    insert_values(
        "core_artifact",
        "tenant_id, event_id, ts, stream, session_id, kind, url, repository, number, title",
        (1..)
            .zip(rows)
            .map(|(n, (session, time, repository, number, title))| {
                format!(
                    "'{tenant}', {}, '2026-11-01 {time}:00', 'claude-code.transcript', {}, \
                 'pull_request', 'https://github.com/{repository}/pull/{number}', '{repository}', \
                 {number}, nullIf('{title}', '')",
                    id_literal(n),
                    id_literal(*session)
                )
            }),
    )
}

/// The rules by which the server's count names the work of a call.
#[tokio::test]
#[ignore = "needs the services"]
#[expect(clippy::too_many_lines, reason = "one history holds every rule")]
async fn a_call_works_on_its_roots_branch_toward_the_pull_request_that_branch_led_to() {
    let s = stores().await;
    let client = raw_client(Some(&test_database()));
    let [tenant, other] = [(); 2].map(|()| TenantId::from_uuid(Uuid::from_bytes(random_bytes())));
    let repo = |name: &str| format!("git@github.com:{name}.git");
    let [main, first, second, titles, tied] = [
        "Org/Repo",
        "Org/First",
        "Org/Second",
        "Org/Titles",
        "Org/Tied",
    ]
    .map(repo);
    for insert in [
        work_facts(
            tenant,
            &[
                // On its thread's branch before its first move. Its child started elsewhere.
                (1, 1, &main, "t3/0a1b2c3d", "feat/thread"),
                (2, 1, "", "feat/sub", ""),
                (3, 3, &first, "main", ""),
                (4, 3, "", "feat/a", ""),
                // A detached start and an empty thread branch name no branch.
                (5, 5, &second, "HEAD", ""),
                (6, 6, &second, "main", ""),
                (7, 7, &titles, "main", ""),
                (8, 8, &titles, "main", ""),
                (9, 9, &tied, "main", ""),
            ],
        ),
        branch_moves(
            tenant,
            &[
                (1, "10:00", "main"),
                (1, "10:20", "feat/a"),
                (1, "10:50", "HEAD"),
                (3, "10:20", "feat/a"),
            ],
        ),
        request_links(
            tenant,
            &[
                (1, "10:25", "Org/Repo", 9, "Nine"),
                (1, "10:45", "Org/Repo", 9, "Nine"),
                (2, "10:40", "Org/Repo", 7, "Seven"),
                (1, "10:15", "other/elsewhere", 8, "Eight"),
                // A pull request belongs to the branch and time of its first link.
                (3, "10:05", "Org/First", 5, "Five"),
                (4, "10:40", "Org/First", 5, "Five"),
                (5, "10:00", "Org/Second", 6, "Six"),
                (6, "11:00", "Org/Second", 6, "Six"),
                // One pull request whatever the case of its URL, by its newest title.
                (7, "10:00", "Org/Titles", 3, "Old three"),
                (8, "10:10", "org/titles", 3, "Three"),
                (7, "10:20", "Org/Titles", 3, ""),
                // Links of one instant.
                (9, "10:00", "Org/Tied", 3, ""),
                (9, "10:00", "Org/Tied", 9, ""),
                (9, "10:00", "Org/Tied", 5, ""),
                // Another owner whose name this one's ends with.
                (9, "10:20", "rg/Tied", 4, ""),
            ],
        ),
        work_facts(other, &[(1, 1, &main, "other", "other/thread")]),
        branch_moves(other, &[(1, "10:05", "other/branch")]),
        request_links(other, &[(1, "10:23", "Org/Repo", 1, "Other")]),
    ] {
        client.query(&insert).execute().await.expect("writes");
    }
    let projects = s.ch.read_call_projects(tenant).await.expect("reads");
    let work = |session: u128, time: &str| {
        let at: DateTime<Utc> = format!("2026-11-01T{time}:00Z").parse().expect("a time");
        let at = at.timestamp_nanos_opt().expect("in range");
        let checkout = projects
            .checkout(SessionId::from_bytes(session.to_be_bytes()))
            .expect("facts");
        let repository = checkout.repository.as_deref().expect("a remote");
        let branch = checkout.branch_at(at);
        let request = branch.and_then(|branch| projects.pull_request(repository, branch, at));
        format!(
            "{repository} {} {}",
            branch.unwrap_or("-"),
            request.map_or("-".to_owned(), |pr| format!(
                "{} {}",
                pr.url.trim_start_matches("https://github.com/"),
                pr.title.as_deref().unwrap_or("-")
            ))
        )
    };
    for (session, time, expected) in [
        (1, "09:30", "github.com/org/repo feat/thread -"),
        (1, "10:10", "github.com/org/repo main -"),
        (
            1,
            "10:22",
            "github.com/org/repo feat/a Org/Repo/pull/9 Nine",
        ),
        // The child counts on its root's branch, and a detached `HEAD` keeps the last one.
        (
            2,
            "10:30",
            "github.com/org/repo feat/a Org/Repo/pull/7 Seven",
        ),
        (
            1,
            "10:55",
            "github.com/org/repo feat/a Org/Repo/pull/7 Seven",
        ),
        (
            3,
            "10:10",
            "github.com/org/first main Org/First/pull/5 Five",
        ),
        (3, "10:30", "github.com/org/first feat/a -"),
        (5, "10:05", "github.com/org/second - -"),
        (6, "10:30", "github.com/org/second main -"),
        (
            7,
            "10:05",
            "github.com/org/titles main Org/Titles/pull/3 Three",
        ),
        (9, "09:50", "github.com/org/tied main Org/Tied/pull/9 -"),
        (9, "10:10", "github.com/org/tied main Org/Tied/pull/9 -"),
    ] {
        assert_eq!(work(session, time), expected, "{session} at {time}");
    }
}
