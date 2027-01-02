//! Stored own/descendant lifetime cost, allocated only through proved launch paths.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, Utc};
use scry_feature_sessions::{self as sessions, CostScope, TurnAllocation, UnattributedReason};
use scry_schema::{SessionId, TenantId};
use serde::Serialize;
use utoipa::ToSchema;

use super::SessionPath;
use crate::api::PathParams;
use crate::api::usage_cost::CostByBillingKind;
use crate::caller::Caller;
use crate::{App, Problem, ProblemKind};

// A thousand hex IDs stay below ClickHouse's 128 KiB bound on one form field.
const SESSION_BATCH_MAX: usize = 1_000;

#[cfg(test)]
mod stored_tests;

/// Whole-lifetime stored usage, with allocation and processing observations kept separate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct SessionTurnCosts {
    /// Own and descendant iteration-line groups, including unattributed known usage.
    items: Box<[TurnCostGroup]>,
    /// One observation per discovered session; not a currentness or shared-snapshot guarantee.
    coverage: Box<[TurnCostCoverage]>,
}

/// The session that owns the usage; descendant amounts may overlap later work in wall time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum TurnCostOrigin {
    /// The viewed session's own usage.
    Own,
    /// A recorded descendant's own lifetime usage.
    Descendant,
}

/// Why known usage cannot be assigned to a proved originating turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum TurnCostReason {
    /// A retained association or ancestor does not prove an initial launch.
    MissingLaunchEvidence,
    /// A call, launch or delegation has no captured turn.
    MissingTurn,
    /// Claude Code's running total counts the tokens and its transcripts list no call with them, such
    /// as a compaction's.
    Unlisted,
    /// A Codex rollout's running total counts the tokens, of no known model or turn.
    Unexplained,
    /// Distinct recorded associations compete.
    AmbiguousPath,
    /// The association path touches a cycle.
    Cycle,
}

impl From<UnattributedReason> for TurnCostReason {
    fn from(reason: UnattributedReason) -> Self {
        match reason {
            UnattributedReason::MissingLaunchEvidence => Self::MissingLaunchEvidence,
            UnattributedReason::MissingTurn => Self::MissingTurn,
            UnattributedReason::Unlisted => Self::Unlisted,
            UnattributedReason::Unexplained => Self::Unexplained,
            UnattributedReason::AmbiguousPath => Self::AmbiguousPath,
            UnattributedReason::Cycle => Self::Cycle,
        }
    }
}

impl From<sessions::TurnCostOrigin> for TurnCostOrigin {
    fn from(origin: sessions::TurnCostOrigin) -> Self {
        match origin {
            sessions::TurnCostOrigin::Own => Self::Own,
            sessions::TurnCostOrigin::Descendant => Self::Descendant,
        }
    }
}

/// Where grouped usage is allocated: a proved originating turn, or the reason it has none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum TurnCostAllocation {
    /// The viewed session's own captured turn, or a descendant's unique originating launch turn.
    Turn { turn_id: String },
    /// Known usage kept without a turn; distinct from missing prices or processing observations.
    Unattributed { reason: TurnCostReason },
}

impl From<TurnAllocation> for TurnCostAllocation {
    fn from(allocation: TurnAllocation) -> Self {
        match allocation {
            TurnAllocation::Turn(turn) => Self::Turn {
                turn_id: turn.to_string(),
            },
            TurnAllocation::Unattributed(reason) => Self::Unattributed {
                reason: reason.into(),
            },
        }
    }
}

/// An actual iteration model's known priced subtotal and line-price coverage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
struct TurnCostGroup {
    /// The originating turn, or why the usage has none.
    allocation: TurnCostAllocation,
    /// Actual iteration-line model; null when absent, never borrowed from a session headline.
    #[schema(required = true)]
    model: Option<Box<str>>,
    /// Whether the usage belongs to the viewed session or a discovered descendant.
    origin: TurnCostOrigin,
    /// Known priced subtotals, including zero; unknown lines contribute no fabricated amount.
    cost_estimated_nano_usd: CostByBillingKind,
    /// Actual usage-line records with a non-null price, including a known zero.
    priced_line_count: u64,
    /// Actual usage-line records with a null price; not a count of missing batches or calls.
    unpriced_line_count: u64,
}

impl From<sessions::TurnCostGroup> for TurnCostGroup {
    fn from(group: sessions::TurnCostGroup) -> Self {
        let sessions::TurnCostGroup {
            allocation,
            origin,
            model,
            included_nano_usd,
            overflow_nano_usd,
            metered_nano_usd,
            unknown_nano_usd,
            priced_line_count,
            unpriced_line_count,
        } = group;
        Self {
            allocation: allocation.into(),
            model,
            origin: origin.into(),
            cost_estimated_nano_usd: CostByBillingKind {
                included: included_nano_usd,
                overflow: overflow_nano_usd,
                metered: metered_nano_usd,
                unknown: unknown_nano_usd,
            },
            priced_line_count,
            unpriced_line_count,
        }
    }
}

/// Request-time stored observations, without settling or proving that processing has drained.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
struct TurnCostCoverage {
    /// The discovered session, once even when several associations name it.
    session_id: String,
    /// Existing session-fact write clock; null when its fact row is absent.
    #[schema(required = true)]
    session_facts_settled_at: Option<DateTime<Utc>>,
    /// A visible call-line batch header exists, including a newest empty batch.
    has_call_batch: bool,
    /// A visible stored-step batch header exists, including a newest empty batch.
    has_step_batch: bool,
    /// Observed pending/replaying mark; null when no stored harness permits the bulk check.
    #[schema(required = true)]
    has_active_replay: Option<bool>,
}

/// Reads stored lifetime allocation; it neither settles sessions nor claims exact causal work.
#[utoipa::path(
    get,
    path = "/api/v0/sessions/{session_id}/turn-costs",
    tag = "sessions",
    params(("session_id" = String, Path, description = "The session: its `event_id`, 32 hex characters, its harness's own id, or the start of either")),
    responses(
        (status = 200, description = "Stored launch-turn lifetime allocation and unattributed usage; coverage is not a currentness or shared-snapshot guarantee", body = SessionTurnCosts),
        (status = 400, description = "No session's id starts so, or more than one does", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No session has this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn turn_costs(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(SessionPath { session_id }): PathParams<SessionPath>,
) -> Result<Json<SessionTurnCosts>, Problem> {
    let tenant = app.reader_tenant(caller).await?;
    let session_id = session_id.find(&app, tenant).await?;
    let scope = read_scope(&app, tenant, session_id).await?;
    let allocations = scope.allocations();
    let ids: Vec<_> = scope.sessions().iter().copied().collect();
    let mut costs = Vec::new();
    let mut observations = Vec::new();
    for batch in ids.chunks(SESSION_BATCH_MAX) {
        let costs_query = sessions::turn_costs(tenant, batch);
        let coverage_query = sessions::turn_cost_coverage(tenant, batch);
        let (lines, coverage) = tokio::try_join!(
            app.stores.clickhouse.fetch(&costs_query),
            app.stores.clickhouse.fetch(&coverage_query),
        )
        .map_err(Problem::internal)?;
        costs.extend(lines);
        observations.extend(coverage);
    }
    let marked: Vec<_> = observations
        .iter()
        // Replay keys own their harness while coverage retains the unknown-harness distinction.
        .filter_map(|row| row.harness.clone().map(|harness| (row.id, harness)))
        .collect();
    let replays = app
        .stores
        .postgres
        .read_session_replays(tenant, &marked)
        .await
        .map_err(Problem::internal)?;
    let coverage = observations
        .into_iter()
        .map(|row| TurnCostCoverage {
            session_id: row.id.to_string(),
            session_facts_settled_at: row.settled_at,
            has_call_batch: row.has_call_batch,
            has_step_batch: row.has_step_batch,
            has_active_replay: row.harness.map(|_| replays.contains_key(&row.id)),
        })
        .collect();
    Ok(Json(SessionTurnCosts {
        items: sessions::turn_cost_groups(session_id, costs, &allocations)
            .into_iter()
            .map(TurnCostGroup::from)
            .collect(),
        coverage,
    }))
}

async fn read_scope(app: &App, tenant: TenantId, viewed: SessionId) -> Result<CostScope, Problem> {
    let mut scope = CostScope::new(viewed);
    let mut read = BTreeSet::new();
    loop {
        let frontier: Vec<_> = scope.sessions().difference(&read).copied().collect();
        if frontier.is_empty() {
            return Ok(scope);
        }
        for batch in frontier.chunks(SESSION_BATCH_MAX) {
            let members_query = sessions::turn_cost_sessions(tenant, batch);
            let edge_sessions_query = sessions::turn_cost_edge_sessions(tenant, batch);
            let (members, found) = tokio::try_join!(
                app.stores.clickhouse.fetch(&members_query),
                app.stores.clickhouse.fetch(&edge_sessions_query),
            )
            .map_err(Problem::internal)?;
            if read.is_empty() && !members.iter().any(|row| row.id == viewed) {
                return Err(Problem::new(ProblemKind::NotFound));
            }
            let launched: Vec<_> = members
                .iter()
                .filter(|row| row.spawned_by.is_some())
                .cloned()
                .collect();
            for part in launched.chunks(SESSION_BATCH_MAX) {
                let launches = app
                    .stores
                    .clickhouse
                    .fetch(&sessions::turn_cost_launches(tenant, part))
                    .await
                    .map_err(Problem::internal)?;
                scope.add_associations(launches);
            }
            scope.add_native(members);
            let edge_sessions = sessions::EdgeSessions::new(batch, &found);
            for part in edge_sessions.parts(SESSION_BATCH_MAX) {
                let edges = app
                    .stores
                    .clickhouse
                    .fetch(&sessions::turn_cost_associations(tenant, &part))
                    .await
                    .map_err(Problem::internal)?;
                scope.add_associations(edges);
            }
        }
        read.extend(frontier);
        // Boundary metadata never grants membership or reads its sessions' costs/coverage.
        loop {
            let frontier = scope.native_frontier();
            if frontier.is_empty() {
                break;
            }
            for batch in frontier.chunks(SESSION_BATCH_MAX) {
                let query = sessions::turn_cost_sessions(tenant, batch);
                let rows = app
                    .stores
                    .clickhouse
                    .fetch(&query)
                    .await
                    .map_err(Problem::internal)?;
                scope.add_boundary(batch, rows);
            }
        }
        scope.expand().map_err(Problem::internal)?;
    }
}
