//! attention's endpoints: the inbox of open waits and monitor alerts (`GET /attention/inbox`),
//! and a person's acknowledgements and mutes of its items.

#[cfg(test)]
pub(crate) mod stored_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use scry_feature_attention as attention;
use scry_query::{CompiledQuery, Param, ParamValue, Statement};
use scry_schema::{
    CoreTable, EventId, InboxFingerprint, InboxProducer, InvalidSubjectRefError, Owner, SessionId,
    SessionState, SubjectKind, SubjectRef, TenantId,
};
use scry_store::ReaderPool;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::sessions::{SessionPath, ToolKind, first_prompt_lines};
use super::{JsonBody, ListRange, Params, PathParams, RangeParams};
use crate::caller::Caller;
use crate::monitors::{self, Alert};
use crate::problem::FieldError;
use crate::{App, Problem, ProblemKind};

/// What a person is waited on for, and the call it waits for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct InboxWait {
    /// The turn it waits in; null when its harness keys it on the session alone (Codex).
    #[schema(required = true)]
    pub(crate) turn_id: Option<String>,
    /// The harness, such as `claude-code`.
    pub(crate) harness: String,
    /// What the person is waited on for.
    pub(crate) wait_kind: InboxWaitKind,
    /// First question, when available and readable.
    pub(crate) question: Option<String>,
    /// The tool call it waits for, by the name tool semantics gives it; null when unpaired.
    #[schema(required = true)]
    pub(crate) tool: Option<String>,
    /// That call's kind; null when unpaired.
    #[schema(required = true)]
    pub(crate) tool_kind: Option<ToolKind>,
    /// That call's MCP server; null for a call to no MCP server.
    #[schema(required = true)]
    pub(crate) mcp_server: Option<String>,
}

/// Why a session asks for attention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InboxWaitKind {
    Permission,
    UserInput,
    HitLimit,
    WentOn,
}

/// A wait observed locally, independent of whether its session has reached storage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub(crate) struct LiveWait {
    /// Identifies this occurrence even when two calls start together.
    #[schema(value_type = String)]
    pub(crate) id: EventId,
    #[schema(value_type = String)]
    pub(crate) session_id: SessionId,
    #[schema(value_type = String)]
    pub(crate) harness: scry_schema::HarnessKind,
    pub(crate) since: DateTime<Utc>,
    pub(crate) wait_kind: InboxWaitKind,
    label: String,
    /// Tool or question. Absent without permission or when the source gives only a state.
    #[schema(required = true)]
    pub(crate) detail: Option<String>,
}

impl LiveWait {
    pub(crate) fn from_session(
        id: SessionId,
        session: &scry_agent::LiveSession,
        caller: Caller,
    ) -> Option<Self> {
        use SessionState::{AskedQuestion, HitLimit, NeedsApproval, WentOn};
        if !session.state.needs_person() {
            return None;
        }
        // The root mirrors its descendant. Only the session actually waiting owns an item.
        let (since, wait_kind) = match session.state {
            NeedsApproval {
                since,
                in_subagent: None,
            } => (since, InboxWaitKind::Permission),
            AskedQuestion {
                since,
                in_subagent: None,
            } => (since, InboxWaitKind::UserInput),
            HitLimit { since, .. } => (since, InboxWaitKind::HitLimit),
            WentOn { since } => (since, InboxWaitKind::WentOn),
            _ => return None,
        };
        let episode = session.wait_id.unwrap_or_else(|| {
            let key = format!("{id}:{}", since.to_rfc3339())
                .parse()
                .expect("hex and RFC 3339 form a native id");
            EventId::derive_in(CoreTable::Wait, Owner::Harness(&session.harness), &[&key])
        });
        Some(Self {
            id: episode,
            session_id: id,
            harness: session.harness.clone(),
            since,
            wait_kind,
            label: session.state.words().label.into(),
            detail: caller
                .require_content_permission()
                .ok()
                .and_then(|()| session.wait_detail.as_deref().map(str::to_owned)),
        })
    }

    fn fingerprint(&self) -> InboxFingerprint {
        InboxFingerprint::new(InboxProducer::AttentionWait, self.session_id.to_string())
            .expect("a session id is never empty")
    }

    // A click is about one occurrence. The agent's clock can be ahead of the server's
    // or behind it, and two writes to Postgres can complete in either order.
    fn seen_key(&self) -> InboxFingerprint {
        let key = match self.wait_kind {
            // The agent needs the exact timeout time when it folds the file again on restart.
            InboxWaitKind::WentOn => {
                format!("{}:went_on:{}", self.session_id, self.since.to_rfc3339())
            }
            _ => format!("{}:{}", self.session_id, self.id),
        };
        InboxFingerprint::new(InboxProducer::AttentionWait, key)
            .expect("a session id is never empty")
    }

    pub(crate) fn into_item(self) -> (scry_schema::InboxItem, InboxDetail) {
        let fingerprint = self.fingerprint();
        let (tool, question) = match self.wait_kind {
            InboxWaitKind::Permission => (self.detail, None),
            InboxWaitKind::UserInput | InboxWaitKind::WentOn => (None, self.detail),
            InboxWaitKind::HitLimit => (None, None),
        };
        let subject = tool.as_deref().and_then(|name| {
            SubjectRef::new(SubjectKind::Tool, &format!("{}/{name}", self.harness)).ok()
        });
        let item = scry_schema::InboxItem {
            id: self.id.into(),
            fingerprint,
            other_subjects: subject.into_iter().collect(),
            session_id: Some(self.session_id),
            title: self.label.into(),
            is_urgent: true,
            opened_at: self.since,
            resolved_at: None,
        };
        (
            item,
            InboxDetail::Wait(InboxWait {
                turn_id: None,
                harness: self.harness.to_string(),
                wait_kind: self.wait_kind,
                question,
                tool,
                tool_kind: None,
                mcp_server: None,
            }),
        )
    }
}

pub(crate) struct Attention {
    pub(crate) waits: Vec<LiveWait>,
    pub(crate) coverage: String,
    acknowledgements: BTreeMap<InboxFingerprint, DateTime<Utc>>,
}

pub(crate) async fn live_waits(
    app: &App,
    tenant: TenantId,
    caller: Caller,
) -> Result<Attention, Problem> {
    let table = app.state_table(tenant);
    let coverage = if tenant != app.states.tenant {
        "Live waits are unavailable for this tenant."
    } else if table.number == 0 {
        "Scry is starting. Live waits are still loading."
    } else {
        "Only waits visible on this machine are listed. Without hooks, some approvals are invisible. For other machines, recent shared file activity counts as live for 60 seconds."
    };
    let mut waits: Vec<_> = table
        .sessions
        .iter()
        .filter_map(|(&id, session)| LiveWait::from_session(id, session, caller))
        .collect();
    let acknowledgements = fetch_acknowledgements(app, tenant, &waits).await?;
    waits.retain(|wait| {
        !acknowledgements.contains_key(&wait.seen_key())
            && acknowledgements
                .get(&wait.fingerprint())
                .is_none_or(|at| *at < wait.since)
    });
    waits.sort_by_key(|wait| (std::cmp::Reverse(wait.since), wait.session_id));
    Ok(Attention {
        waits,
        coverage: coverage.into(),
        acknowledgements,
    })
}

/// The producer that put an item in the inbox, with that producer's detail; `kind` names it.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum InboxDetail {
    /// A session waiting on a person.
    Wait(InboxWait),
    /// A monitor's alert that fired.
    Alert {
        /// The alert, firing or resolved.
        alert: Alert,
    },
}

/// The session an item happened in, as the inbox labels it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct InboxSession {
    /// The session's id.
    pub(crate) id: String,
    /// The harness, such as `claude-code`; null when scry holds no row for the session.
    #[schema(required = true)]
    pub(crate) harness: Option<String>,
    /// Its title, from the harness, else its orchestrator's thread; null when none.
    #[schema(required = true)]
    pub(crate) title: Option<String>,
    /// The first line a person typed into it, for the web app to show in the title's place; null
    /// when it has a title or no readable prompt, and for a subagent.
    #[schema(required = true)]
    pub(crate) first_prompt: Option<String>,
    /// Its working folder; null when unknown.
    #[schema(required = true)]
    pub(crate) cwd: Option<String>,
    /// Its git branch at the start; null when unknown.
    #[schema(required = true)]
    pub(crate) git_branch: Option<String>,
}

/// What an inbox item is about: a kind and its id within the kind, as a mute names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct InboxSubject {
    /// Its kind.
    pub(crate) kind: InboxSubjectKind,
    /// Its id, in its kind's form: a session, turn or call by its event id in lowercase hex, a
    /// tool as `<harness>/<name>`, a monitor by its lowercase, hyphenated UUID, and anything else
    /// by its name.
    pub(crate) id: String,
}

impl From<&SubjectRef> for InboxSubject {
    fn from(subject: &SubjectRef) -> Self {
        Self {
            kind: subject.kind().into(),
            id: subject.id().to_owned(),
        }
    }
}

impl TryFrom<InboxSubject> for SubjectRef {
    type Error = InvalidSubjectRefError;

    fn try_from(InboxSubject { kind, id }: InboxSubject) -> Result<Self, Self::Error> {
        Self::new(kind.into(), &id)
    }
}

/// The kind of thing an inbox item is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InboxSubjectKind {
    /// A session.
    Session,
    /// A turn.
    Turn,
    /// A model call.
    Call,
    /// A tool of one harness.
    Tool,
    /// An MCP server.
    McpServer,
    /// A skill.
    Skill,
    /// A monitor.
    Monitor,
    /// A harness.
    Harness,
    /// A hook, by a digest of its harness, event and command.
    Hook,
}

impl From<SubjectKind> for InboxSubjectKind {
    fn from(kind: SubjectKind) -> Self {
        match kind {
            SubjectKind::Session => Self::Session,
            SubjectKind::Turn => Self::Turn,
            SubjectKind::Call => Self::Call,
            SubjectKind::Tool => Self::Tool,
            SubjectKind::McpServer => Self::McpServer,
            SubjectKind::Skill => Self::Skill,
            SubjectKind::Monitor => Self::Monitor,
            SubjectKind::Harness => Self::Harness,
            SubjectKind::Hook => Self::Hook,
        }
    }
}

impl From<InboxSubjectKind> for SubjectKind {
    fn from(kind: InboxSubjectKind) -> Self {
        match kind {
            InboxSubjectKind::Session => Self::Session,
            InboxSubjectKind::Turn => Self::Turn,
            InboxSubjectKind::Call => Self::Call,
            InboxSubjectKind::Tool => Self::Tool,
            InboxSubjectKind::McpServer => Self::McpServer,
            InboxSubjectKind::Skill => Self::Skill,
            InboxSubjectKind::Monitor => Self::Monitor,
            InboxSubjectKind::Harness => Self::Harness,
            InboxSubjectKind::Hook => Self::Hook,
        }
    }
}

/// A subject whose id isn't in its kind's form, refused as a request that doesn't parse.
fn refused_subject(error: &InvalidSubjectRefError) -> Problem {
    Problem::detailed(ProblemKind::InvalidRequest, error.to_string())
}

/// A mute of every inbox item about one subject.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct InboxMute {
    /// The subject muted.
    pub(crate) subject: InboxSubject,
    /// When it was muted.
    pub(crate) muted_at: DateTime<Utc>,
    /// When the mute ends; null for good.
    #[schema(required = true)]
    pub(crate) muted_until: Option<DateTime<Utc>>,
}

/// One thing in the inbox.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct InboxItem {
    /// Its episode's id within its producer: a wait's `event_id`, an alert's `alert_id`. Every
    /// episode of one group shares the fingerprint, and has an id of its own.
    pub(crate) id: String,
    /// Its stable identity, `producer:key`, which an acknowledgement names.
    pub(crate) fingerprint: String,
    /// What it is about, each a subject a mute can name: an alert's monitor or a wait's tool,
    /// then the session it happened in, if any.
    pub(crate) subjects: Vec<InboxSubject>,
    /// The session it happened in; null when it is about no one session.
    #[schema(required = true)]
    pub(crate) session: Option<InboxSession>,
    /// A line naming it, from metadata only.
    pub(crate) title: String,
    /// Whether it needs a person now: a wait, or a critical alert.
    pub(crate) is_urgent: bool,
    /// When it opened: a wait's start, an alert's firing.
    pub(crate) opened_at: DateTime<Utc>,
    /// When it resolved; null while it is open.
    #[schema(required = true)]
    pub(crate) resolved_at: Option<DateTime<Utc>>,
    /// When a person acknowledged it; null when no one has since it opened.
    #[schema(required = true)]
    pub(crate) acknowledged_at: Option<DateTime<Utc>>,
    /// The mute in force over one of its subjects, the longest when several are; null when none.
    #[schema(required = true)]
    pub(crate) mute: Option<InboxMute>,
    /// Its producer, with that producer's detail.
    pub(crate) detail: InboxDetail,
}

// The cap the inbox's doc states, which the OpenAPI document carries.
const _: () = assert!(monitors::INBOX_RESOLVED_ALERTS_MAX == 200);

/// The inbox: the waits open now and the alerts that fired, every open one and at most the 200
/// that resolved in the range most recently.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct Inbox {
    /// Open items first, then by opening time, newest first.
    pub(crate) items: Vec<InboxItem>,
    /// Which waits this server can see. An empty list does not imply every agent is free.
    pub(crate) wait_coverage: Option<String>,
}

/// Lists the inbox: each wait open now, each alert of a monitor shown in Attention that fired and
/// is open, and each that resolved in the range.
#[utoipa::path(
    get,
    path = "/api/v0/attention/inbox",
    tag = "attention",
    params(RangeParams),
    responses(
        (status = 200, description = "The inbox", body = Inbox),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "A query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn inbox(
    State(app): State<Arc<App>>,
    caller: Caller,
    ListRange(range): ListRange,
) -> Result<Json<Inbox>, Problem> {
    let tenant = app.tenant(caller).await?;
    let now = clock();

    let (
        alerts,
        Attention {
            waits,
            coverage,
            acknowledgements,
        },
        mutes,
    ) = tokio::try_join!(
        monitors::fetch_inbox_alerts(&app, tenant, range),
        live_waits(&app, tenant, caller),
        fetch_mutes(&app, tenant, now, caller.require_content_permission()),
    )?;
    let produced: Vec<(scry_schema::InboxItem, InboxDetail)> = waits
        .into_iter()
        .map(LiveWait::into_item)
        .chain(alerts.into_iter().filter_map(|alert| {
            let item = alert.to_inbox_item()?;
            Some((item, InboxDetail::Alert { alert }))
        }))
        .collect();

    let session_ids: Vec<SessionId> = produced
        .iter()
        // Reuse labels fetched for alerts, but a wait can precede its first stored record.
        .filter(|(_, detail)| matches!(detail, InboxDetail::Alert { .. }))
        .filter_map(|(item, _)| item.session_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let sessions = fetch_sessions(&app, caller, tenant, &session_ids).await?;

    // Each item with its acknowledgement and the mute in force over it. An item owns a copy of
    // its session's label and of its mute, since the API sends both with each item.
    let mut items: Vec<InboxItem> = produced
        .into_iter()
        .map(|(item, detail)| InboxItem {
            id: item.id.to_string(),
            fingerprint: item.fingerprint.to_string(),
            session: item.session_id.map(|id| {
                sessions.get(&id).cloned().unwrap_or_else(|| InboxSession {
                    id: id.to_string(),
                    harness: match &detail {
                        InboxDetail::Wait(wait) => Some(wait.harness.clone()),
                        InboxDetail::Alert { .. } => None,
                    },
                    title: None,
                    first_prompt: None,
                    cwd: None,
                    git_branch: None,
                })
            }),
            // An acknowledgement covers the episode open when it was made.
            acknowledged_at: acknowledgements.get(&item.fingerprint).copied().filter(
                |acknowledged_at| was_open_at(item.opened_at, item.resolved_at, *acknowledged_at),
            ),
            mute: item
                .subjects()
                .filter_map(|subject| mutes.get(&subject))
                .max_by_key(|mute| (mute.muted_until.is_none(), mute.muted_until))
                .cloned(),
            subjects: item
                .subjects()
                .map(|subject| InboxSubject::from(&subject))
                .collect(),
            title: item.title.into(),
            is_urgent: item.is_urgent,
            opened_at: item.opened_at,
            resolved_at: item.resolved_at,
            detail,
        })
        .collect();

    // Open items first, then the newest; the id breaks ties, so the order is total.
    items.sort_by(|a, b| {
        (
            a.resolved_at.is_some(),
            std::cmp::Reverse(a.opened_at),
            &a.id,
        )
            .cmp(&(
                b.resolved_at.is_some(),
                std::cmp::Reverse(b.opened_at),
                &b.id,
            ))
    });
    Ok(Json(Inbox {
        items,
        wait_coverage: Some(coverage),
    }))
}

/// The labels of the sessions `ids` name, by id, in one read of what names them and one of the
/// untitled ones' first prompts; none for a session scry holds no row for.
async fn fetch_sessions(
    app: &App,
    caller: Caller,
    tenant: TenantId,
    ids: &[SessionId],
) -> Result<BTreeMap<SessionId, InboxSession>, Problem> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    app.stores
        .clickhouse
        .check_reader_tenant(tenant)
        .await
        .map_err(Problem::internal)?;
    let mut sessions: BTreeMap<SessionId, InboxSession> = app
        .stores
        .clickhouse
        .fetch(&attention::inbox_sessions(tenant, ids))
        .await
        .map_err(Problem::internal)?
        .into_iter()
        .map(|row| {
            (
                row.id,
                InboxSession {
                    id: row.id.to_string(),
                    harness: Some(row.harness.to_string()),
                    title: row.title,
                    first_prompt: None,
                    cwd: row.cwd,
                    git_branch: row.git_branch,
                },
            )
        })
        .collect();
    let names = sessions
        .values()
        .map(|session| (session.id.as_str(), session.title.as_deref()));
    let prompts = first_prompt_lines(app, caller, ReaderPool::Shared, names).await?;
    for session in sessions.values_mut() {
        session.first_prompt = prompts.get(&session.id).cloned();
    }
    Ok(sessions)
}

/// Whether an episode that opened at `opened_at` and resolved at `resolved_at` (null while it is
/// open) was open at `at`.
fn was_open_at(
    opened_at: DateTime<Utc>,
    resolved_at: Option<DateTime<Utc>>,
    at: DateTime<Utc>,
) -> bool {
    opened_at <= at && resolved_at.is_none_or(|resolved_at| at < resolved_at)
}

/// When each of `tenant`'s acknowledged items was last acknowledged, by fingerprint.
async fn fetch_acknowledgements(
    app: &App,
    tenant: TenantId,
    waits: &[LiveWait],
) -> Result<BTreeMap<InboxFingerprint, DateTime<Utc>>, Problem> {
    #[derive(Deserialize)]
    struct Row {
        fingerprint: InboxFingerprint,
        acknowledged_at: DateTime<Utc>,
    }
    let rows: Vec<Row> = app
        .stores
        .postgres
        .fetch(
            tenant,
            &CompiledQuery::new(
                "SELECT fingerprint, acknowledged_at FROM inbox_acknowledgements \
                 WHERE fingerprint LIKE 'monitors:%' OR fingerprint = ANY($1) ORDER BY fingerprint",
                vec![Param::new(
                    "waits",
                    ParamValue::TextList(
                        waits
                            .iter()
                            .flat_map(|wait| {
                                [wait.seen_key().to_string(), wait.fingerprint().to_string()]
                            })
                            .collect(),
                    ),
                )],
            ),
        )
        .await
        .map_err(Problem::internal)?;
    Ok(rows
        .into_iter()
        .map(|row| (row.fingerprint, row.acknowledged_at))
        .collect())
}

/// `tenant`'s mutes in force at `now`, by subject.
async fn fetch_mutes(
    app: &App,
    tenant: TenantId,
    now: DateTime<Utc>,
    content: Result<(), Problem>,
) -> Result<BTreeMap<SubjectRef, InboxMute>, Problem> {
    #[derive(Deserialize)]
    struct Row {
        subject: SubjectRef,
        muted_at: DateTime<Utc>,
        muted_until: Option<DateTime<Utc>>,
    }
    let rows: Vec<Row> = app
        .stores
        .postgres
        .fetch(
            tenant,
            &CompiledQuery::new(
                "SELECT subject, muted_at, muted_until FROM inbox_mutes \
                 WHERE muted_until IS NULL OR muted_until > $1 ORDER BY subject",
                vec![Param::new("now", ParamValue::Instant(now))],
            ),
        )
        .await
        .map_err(Problem::internal)?;
    // A tool mute can repeat the name from a permission prompt in its subject.
    Ok(rows
        .into_iter()
        .filter(|row| content.is_ok() || row.subject.kind() != SubjectKind::Tool)
        .map(|row| {
            let mute = InboxMute {
                subject: InboxSubject::from(&row.subject),
                muted_at: row.muted_at,
                muted_until: row.muted_until,
            };
            (row.subject, mute)
        })
        .collect())
}

/// An inbox item to acknowledge.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewAcknowledgement {
    /// The item's fingerprint, `producer:key`.
    #[schema(value_type = String)]
    pub(crate) fingerprint: InboxFingerprint,
}

/// Acknowledges an inbox item until it opens again: an alert that fires after now shows again.
#[utoipa::path(
    post,
    path = "/api/v0/attention/acknowledgements",
    tag = "attention",
    request_body = NewAcknowledgement,
    responses(
        (status = 204, description = "The item is acknowledged"),
        (status = 400, description = "The body doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn acknowledge(
    State(app): State<Arc<App>>,
    caller: Caller,
    JsonBody(NewAcknowledgement { fingerprint }): JsonBody<NewAcknowledgement>,
) -> Result<StatusCode, Problem> {
    let tenant = app.tenant(caller).await?;
    save_acknowledgement(&app, caller, tenant, &fingerprint, clock()).await
}

/// Record the wait a reader saw. A delayed click must not clear the next prompt.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct LookedParams {
    /// The item's id, to distinguish calls with the same opening time.
    #[param(value_type = Option<String>)]
    episode: Option<EventId>,
    /// The opening time displayed by the client, when known.
    since: Option<DateTime<Utc>>,
}

/// Takes the current live wait off the inbox without answering the agent.
#[utoipa::path(
    post,
    path = "/api/v0/sessions/{session_id}/looked",
    tag = "attention",
    params(("session_id" = String, Path, description = "The session's id"), LookedParams),
    responses(
        (status = 204, description = "The wait is no longer listed"),
        (status = 400, description = "Invalid session or opening time", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Live waits are still loading", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn looked(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(SessionPath { session_id }): PathParams<SessionPath>,
    Params(params): Params<LookedParams>,
) -> Result<StatusCode, Problem> {
    let tenant = app.tenant(caller).await?;
    let session_id = session_id.find(&app, tenant).await?;
    let table = app.state_table(tenant);
    // Before the first snapshot an empty table cannot tell us a wait has ended.
    if tenant == app.states.tenant && table.number == 0 {
        return Err(Problem::busy(
            "Live waits are still loading.".into(),
            std::time::Duration::from_secs(1),
        ));
    }
    let Some(wait) = table
        .sessions
        .get(&session_id)
        .and_then(|session| LiveWait::from_session(session_id, session, caller))
        .filter(|wait| params.episode.is_none_or(|id| id == wait.id))
        .filter(|wait| params.since.is_none_or(|since| since == wait.since))
    else {
        return Ok(StatusCode::NO_CONTENT);
    };
    save_acknowledgement(&app, caller, tenant, &wait.seen_key(), clock()).await?;
    if wait.wait_kind == InboxWaitKind::WentOn {
        app.states.agent.looked(session_id, wait.since);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn save_acknowledgement(
    app: &App,
    caller: Caller,
    tenant: TenantId,
    fingerprint: &InboxFingerprint,
    at: DateTime<Utc>,
) -> Result<StatusCode, Problem> {
    let statement = Statement::new(
        "INSERT INTO inbox_acknowledgements (tenant_id, fingerprint, acknowledged_at, actor) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (tenant_id, fingerprint) \
         DO UPDATE SET acknowledged_at = EXCLUDED.acknowledged_at, actor = EXCLUDED.actor",
        vec![
            Param::new("tenant_id", ParamValue::Tenant(tenant)),
            Param::new("fingerprint", ParamValue::Text(fingerprint.to_string())),
            Param::new("acknowledged_at", ParamValue::Instant(at)),
            Param::new("actor", ParamValue::Text(caller.actor().to_owned())),
        ],
    );
    app.stores
        .postgres
        .execute(tenant, &statement)
        .await
        .map_err(Problem::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The item whose acknowledgement to withdraw.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct AcknowledgementParams {
    /// The item's fingerprint, `producer:key`.
    #[param(value_type = String)]
    pub(crate) fingerprint: InboxFingerprint,
}

/// Withdraws an inbox item's acknowledgement; withdrawing one that isn't there does nothing.
#[utoipa::path(
    delete,
    path = "/api/v0/attention/acknowledgements",
    tag = "attention",
    params(AcknowledgementParams),
    responses(
        (status = 204, description = "The item isn't acknowledged"),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn withdraw_acknowledgement(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(AcknowledgementParams { fingerprint }): Params<AcknowledgementParams>,
) -> Result<StatusCode, Problem> {
    let tenant = app.tenant(caller).await?;
    let statement = Statement::new(
        "DELETE FROM inbox_acknowledgements WHERE fingerprint = $1",
        vec![Param::new(
            "fingerprint",
            ParamValue::Text(fingerprint.to_string()),
        )],
    );
    app.stores
        .postgres
        .execute(tenant, &statement)
        .await
        .map_err(Problem::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// A subject to mute.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewMute {
    /// The subject.
    pub(crate) subject: InboxSubject,
    /// When the mute ends, in the future; null for good.
    #[schema(required = true)]
    pub(crate) muted_until: Option<DateTime<Utc>>,
}

/// Mutes every inbox item about a subject, replacing any mute it has: muted items leave "Needs
/// you" and "Everything else" and show under "All".
#[utoipa::path(
    post,
    path = "/api/v0/attention/mutes",
    tag = "attention",
    request_body = NewMute,
    responses(
        (status = 204, description = "The subject is muted"),
        (status = 400, description = "The body doesn't parse, or the subject's id isn't one of its kind's", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "The mute ends in the past", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn mute(
    State(app): State<Arc<App>>,
    caller: Caller,
    JsonBody(NewMute {
        subject,
        muted_until,
    }): JsonBody<NewMute>,
) -> Result<StatusCode, Problem> {
    let subject = SubjectRef::try_from(subject).map_err(|error| refused_subject(&error))?;
    let now = clock();
    if muted_until.is_some_and(|until| until <= now) {
        return Err(Problem::validation(vec![FieldError {
            field: "/muted_until".to_owned(),
            message: "must be in the future, or null for good".to_owned(),
        }]));
    }
    let tenant = app.tenant(caller).await?;
    // A mute for good binds no end, since an instant parameter can't be null.
    let muted_until_sql = if muted_until.is_some() { "$5" } else { "NULL" };
    let params = [
        Param::new("tenant_id", ParamValue::Tenant(tenant)),
        Param::new("subject", ParamValue::Text(subject.to_string())),
        Param::new("muted_at", ParamValue::Instant(now)),
        Param::new("actor", ParamValue::Text(caller.actor().to_owned())),
    ]
    .into_iter()
    .chain(muted_until.map(|until| Param::new("muted_until", ParamValue::Instant(until))))
    .collect();
    let statement = Statement::new(
        format!(
            "INSERT INTO inbox_mutes (tenant_id, subject, muted_at, actor, muted_until) \
             VALUES ($1, $2, $3, $4, {muted_until_sql}) \
             ON CONFLICT (tenant_id, subject) DO UPDATE SET muted_at = EXCLUDED.muted_at, \
             muted_until = EXCLUDED.muted_until, actor = EXCLUDED.actor"
        ),
        params,
    );
    app.stores
        .postgres
        .execute(tenant, &statement)
        .await
        .map_err(Problem::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Ends a subject's mute; ending one that isn't there does nothing.
#[utoipa::path(
    delete,
    path = "/api/v0/attention/mutes",
    tag = "attention",
    params(InboxSubject),
    responses(
        (status = 204, description = "The subject isn't muted"),
        (status = 400, description = "A parameter doesn't parse, or the subject's id isn't one of its kind's", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn unmute(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(subject): Params<InboxSubject>,
) -> Result<StatusCode, Problem> {
    let subject = SubjectRef::try_from(subject).map_err(|error| refused_subject(&error))?;
    let tenant = app.tenant(caller).await?;
    let statement = Statement::new(
        "DELETE FROM inbox_mutes WHERE subject = $1",
        vec![Param::new("subject", ParamValue::Text(subject.to_string()))],
    );
    app.stores
        .postgres
        .execute(tenant, &statement)
        .await
        .map_err(Problem::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The mutes in force now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct InboxMuteList {
    /// By subject kind (session, turn, call, tool, MCP server, skill, monitor, harness, hook),
    /// then id.
    pub(crate) mutes: Vec<InboxMute>,
}

/// Lists the mutes in force now, each with when it ends: the Monitors page's mutes list.
#[utoipa::path(
    get,
    path = "/api/v0/attention/mutes",
    tag = "attention",
    responses(
        (status = 200, description = "The mutes in force", body = InboxMuteList),
        (status = 500, description = "The read failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_mutes(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<InboxMuteList>, Problem> {
    let tenant = app.tenant(caller).await?;
    let mutes = fetch_mutes(&app, tenant, clock(), caller.require_content_permission()).await?;
    Ok(Json(InboxMuteList {
        mutes: mutes.into_values().collect(),
    }))
}

/// The time a person acknowledged or muted an item.
#[expect(
    clippy::disallowed_methods,
    reason = "a person's action takes effect at the current time"
)]
pub(crate) fn clock() -> DateTime<Utc> {
    Utc::now()
}
