//! sessions' endpoints: the list, search, and one session with its tree, timeline and messages,
//! each running queries the feature crate builds. A lookup by id takes no time range, since the
//! tenant and the id find the session.

pub(crate) mod activity;
pub(crate) mod markdown;
mod ranked;
pub(crate) mod request;
pub(crate) mod tool_content;
pub(crate) mod turn_cost;

use std::collections::BTreeMap;
use std::iter;
use std::ops::AddAssign;
use std::sync::Arc;

use axum::extract::{FromRequestParts, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderName, header};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, NaiveDate, Utc};
use scry_feature_sessions::{
    self as sessions, CallCostRow, Cursor, HitRow, MessageRow, Origin, RootCursor, RootFilter,
    RootOrder, RootPage, RootSort, SessionTrees, SortDirection, StepFacts, StepRow, StoredArtifact,
    StoredSessionRow, ThreadCursor,
};
use scry_query::{CompiledQuery, TimeRange};
use scry_schema::{EventId, HarnessKind, SessionId, TenantId};
use scry_store::ReaderPool;
use scry_store::server::secrets::SecretsRow;
use serde::de::IntoDeserializer as _;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::usage_cost::{CostByBillingKind, ExactCost, PriceSpeed, SpendBasis};
use super::{ListRange, PageLimit, PageParams, Params, PathParams, RangeParams};
use crate::caller::Caller;
use crate::metrics::{invalid, parse_instant, set_once};
use crate::replay::SessionReplay;
use crate::session_ref::SessionRef;
use crate::{App, Problem, ProblemKind};

/// The routes of the sessions, each session's views and the message search.
pub(crate) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/v0/sessions", get(list_sessions))
        .route("/api/v0/activity/buckets", get(activity::buckets))
        .route("/api/v0/activity/sessions", get(activity::sessions))
        .route("/api/v0/activity/repositories", get(activity::repositories))
        .route("/api/v0/sessions/{session_id}", get(get_session))
        .route("/api/v0/sessions/{session_id}/timeline", get(timeline))
        .route(
            "/api/v0/sessions/{session_id}/turn-costs",
            get(turn_cost::turn_costs),
        )
        .route("/api/v0/sessions/{session_id}/messages", get(messages))
        .route(
            "/api/v0/sessions/{session_id}/markdown",
            get(markdown::session_markdown),
        )
        .route(
            "/api/v0/sessions/{session_id}/tools/{call_id}/content",
            get(tool_content::tool_content),
        )
        .route(
            "/api/v0/sessions/{session_id}/llm-calls/{call_id}/request",
            get(request::call_request),
        )
        .route(
            "/api/v0/sessions/{session_id}/secrets/{source}/{id}",
            get(reveal_secrets),
        )
        .route("/api/v0/search", get(search))
}

/// The items a list page holds when the request names no limit.
const DEFAULT_PAGE_LIMIT: u32 = 50;

/// How a step or a session ended. Only a turn takes `superseded`; a session never does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StepStatus {
    /// It finished.
    Ok,
    /// It failed.
    Error,
    /// It was interrupted or cancelled.
    Cancelled,
    /// A permission check refused it: a person, a rule, a hook or a classifier; it never ran.
    Denied,
    /// A turn with no end of its own that a later turn of its session followed; it ends when that
    /// turn starts. Only a turn takes it.
    Superseded,
    /// No record says: it runs, or its harness records no end.
    Unknown,
}

impl From<scry_schema::StepStatus> for StepStatus {
    fn from(status: scry_schema::StepStatus) -> Self {
        match status {
            scry_schema::StepStatus::Ok => Self::Ok,
            scry_schema::StepStatus::Error => Self::Error,
            scry_schema::StepStatus::Cancelled => Self::Cancelled,
            scry_schema::StepStatus::Denied => Self::Denied,
            scry_schema::StepStatus::Superseded => Self::Superseded,
            scry_schema::StepStatus::Unknown => Self::Unknown,
        }
    }
}

impl From<StepStatus> for scry_schema::StepStatus {
    fn from(status: StepStatus) -> Self {
        match status {
            StepStatus::Ok => Self::Ok,
            StepStatus::Error => Self::Error,
            StepStatus::Cancelled => Self::Cancelled,
            StepStatus::Denied => Self::Denied,
            StepStatus::Superseded => Self::Superseded,
            StepStatus::Unknown => Self::Unknown,
        }
    }
}

/// How a session relates to its parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Relation {
    /// Started by a tool call of the parent as a subagent.
    Subagent,
    /// Copied from the parent's history and continued apart.
    Fork,
    /// The parent continued under a new id.
    Resume,
    /// Handed to another session by an orchestrator.
    Delegate,
}

impl From<scry_schema::Relation> for Relation {
    fn from(relation: scry_schema::Relation) -> Self {
        match relation {
            scry_schema::Relation::Subagent => Self::Subagent,
            scry_schema::Relation::Fork => Self::Fork,
            scry_schema::Relation::Resume => Self::Resume,
            scry_schema::Relation::Delegate => Self::Delegate,
        }
    }
}

/// A harness the list can filter on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum HarnessFilter {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
    /// Antigravity.
    Antigravity,
    /// Grok Build.
    GrokBuild,
}

impl From<HarnessFilter> for HarnessKind {
    fn from(harness: HarnessFilter) -> Self {
        match harness {
            HarnessFilter::ClaudeCode => Self::ClaudeCode,
            HarnessFilter::Codex => Self::Codex,
            HarnessFilter::Antigravity => Self::Antigravity,
            HarnessFilter::GrokBuild => Self::GrokBuild,
        }
    }
}

/// Filters on the session list, beside its range and page. The sets may repeat: one filter's
/// values match any of them, and every filter given must match. `tool` names one tool-page identity. [`SessionListQuery`] reads
/// them; a test keeps these fields and the keys it reads in step.
#[derive(Clone, Debug, Default, PartialEq, Eq, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct SessionFilterParams {
    /// Only sessions of these harnesses.
    #[param(required = false, inline)]
    pub(crate) harness: Vec<HarnessFilter>,
    /// Only sessions that ended so.
    #[param(required = false, inline)]
    pub(crate) status: Vec<StepStatus>,
    /// Only sessions whose own calls ran this model most.
    #[param(required = false)]
    pub(crate) model: Vec<String>,
    /// Only sessions started in this working folder.
    #[param(required = false)]
    pub(crate) cwd: Vec<String>,
    /// Only sessions with these canonical repository identities; empty text selects unknown.
    #[param(required = false)]
    pub(crate) project: Vec<String>,
    /// Literal case-insensitive title, session id or canonical project text. Whitespace is trimmed.
    #[param(required = false)]
    pub(crate) search: Option<String>,
    /// Only trees whose root or a descendant ran this tool-page identity: `builtin:Bash`,
    /// `shell:git status`, `mcp:example` (a server), `skill:review`, `subagent:explorer`, or
    /// `hook:PreToolUse: check`. Matches the tree's whole life in its newest visible stored
    /// steps; `from` and `to` still bound the root's start, not the tool's time. A shell
    /// program or hook event with no subcommand or command keeps all of its parts.
    #[param(required = false, value_type = Option<String>)]
    pub(crate) tool: Option<sessions::ToolFilter>,
    /// Which origins to include: person (default), background, or all.
    #[param(required = false, schema_with = origin_schema)]
    pub(crate) origin: Origin,
}

/// The session list's order, beside its filters. [`SessionListQuery`] reads it; a test keeps
/// these fields and the keys it reads in step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct SessionOrderParams {
    /// Authoritative sort: status, title, harness, model, project, started (default), duration,
    /// turns, tools, tokens, cost or errors. Tree counters cover the tree's whole life.
    #[param(required = false, schema_with = root_sort_schema)]
    pub(crate) sort: RootSort,
    /// Sort direction: asc or desc (default). A root with no value for the sort key, such as no
    /// title or no cost, sorts last in either direction; status sorts by its text, so `unknown`
    /// takes its alphabetical place.
    #[param(required = false, schema_with = sort_direction_schema)]
    pub(crate) direction: SortDirection,
    /// Put currently running roots first; false by default for chronological consumers.
    #[param(required = false)]
    pub(crate) running_first: bool,
    /// The billing kinds `sort=cost` adds; `total` when absent. A tree with no priced line, only
    /// unpriced ones, sorts as no cost under every basis.
    #[param(required = false, inline)]
    pub(crate) basis: SpendBasis,
}

fn origin_schema() -> utoipa::openapi::schema::Object {
    utoipa::openapi::schema::ObjectBuilder::new()
        .schema_type(utoipa::openapi::schema::Type::String)
        .enum_values(Some(
            [Origin::Person, Origin::Background, Origin::All].map(Origin::as_str),
        ))
        .build()
}

fn root_sort_schema() -> utoipa::openapi::schema::Object {
    utoipa::openapi::schema::ObjectBuilder::new()
        .schema_type(utoipa::openapi::schema::Type::String)
        .enum_values(Some(
            [
                RootSort::Status,
                RootSort::Title,
                RootSort::Harness,
                RootSort::Model,
                RootSort::Project,
                RootSort::Started,
                RootSort::Duration,
                RootSort::Turns,
                RootSort::Tools,
                RootSort::Tokens,
                RootSort::Cost,
                RootSort::Errors,
            ]
            .map(RootSort::as_str),
        ))
        .build()
}

fn sort_direction_schema() -> utoipa::openapi::schema::Object {
    utoipa::openapi::schema::ObjectBuilder::new()
        .schema_type(utoipa::openapi::schema::Type::String)
        .enum_values(Some(
            [SortDirection::Asc, SortDirection::Desc].map(SortDirection::as_str),
        ))
        .build()
}

impl From<SessionOrderParams> for RootOrder {
    fn from(order: SessionOrderParams) -> Self {
        let SessionOrderParams {
            sort,
            direction,
            running_first,
            basis,
        } = order;
        Self {
            sort,
            direction,
            running_first,
            cost_basis: basis.into(),
        }
    }
}

impl SessionFilterParams {
    fn root_filter(self) -> RootFilter {
        RootFilter {
            harnesses: self.harness.iter().map(|&harness| harness.into()).collect(),
            statuses: self.status.iter().map(|&status| status.into()).collect(),
            models: self.model,
            cwds: self.cwd,
            projects: self.project,
            search: self.search,
            tool: self.tool,
        }
    }
}

/// A query parameter the session list takes: the one list of keys its parser reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListParam {
    From,
    To,
    Harness,
    Status,
    Model,
    Cwd,
    Project,
    Search,
    Tool,
    Origin,
    Sort,
    Direction,
    RunningFirst,
    Basis,
    FirstPrompts,
    PageToken,
    Limit,
}

impl ListParam {
    const ALL: [Self; 17] = [
        Self::From,
        Self::To,
        Self::Harness,
        Self::Status,
        Self::Model,
        Self::Cwd,
        Self::Project,
        Self::Search,
        Self::Tool,
        Self::Origin,
        Self::Sort,
        Self::Direction,
        Self::RunningFirst,
        Self::Basis,
        Self::FirstPrompts,
        Self::PageToken,
        Self::Limit,
    ];

    const fn as_str(self) -> &'static str {
        match self {
            Self::From => "from",
            Self::To => "to",
            Self::Harness => "harness",
            Self::Status => "status",
            Self::Model => "model",
            Self::Cwd => "cwd",
            Self::Project => "project",
            Self::Search => "search",
            Self::Tool => "tool",
            Self::Origin => "origin",
            Self::Sort => "sort",
            Self::Direction => "direction",
            Self::RunningFirst => "running_first",
            Self::Basis => "basis",
            Self::FirstPrompts => "first_prompts",
            Self::PageToken => "page_token",
            Self::Limit => "limit",
        }
    }

    fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|param| param.as_str() == key)
    }
}

/// A session list request, parsed where it enters: its range ([`RangeParams`]), its filters
/// ([`SessionFilterParams`]), its order ([`SessionOrderParams`]), whether it reads first prompts and
/// its page ([`PageParams`]). The harness, status, model and cwd
/// sets may repeat; tool and every other scalar key may appear once. Unknown keys are refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionListQuery {
    /// The range the sessions started in: a continuation's first page's, which its token
    /// carries, else the request's.
    pub(crate) range: TimeRange,
    /// The filters the sessions match.
    pub(crate) filters: SessionFilterParams,
    /// The order the sessions are listed in.
    pub(crate) order: SessionOrderParams,
    /// Whether the untitled sessions' first prompts, which are message text, are read.
    pub(crate) first_prompts: bool,
    after: Option<RootCursor>,
    size: PageSize,
}

impl SessionListQuery {
    /// The query of `pairs`, a query string's keys and values in order; an invalid-request
    /// problem naming the key when one is unknown, repeated where it may appear once, missing, or
    /// holds a value that doesn't parse, or when the range is empty or outside what ClickHouse
    /// stores.
    pub(crate) fn parse(pairs: Vec<(String, String)>) -> Result<Self, Problem> {
        let (mut from, mut to, mut origin) = (None, None, None);
        let (mut sort, mut direction, mut running_first, mut search) = (None, None, None, None);
        let (mut basis, mut first_prompts) = (None, None);
        let (mut after, mut limit) = (None, None);
        let mut filters = SessionFilterParams::default();
        for (key, value) in pairs {
            let Some(param) = ListParam::parse(&key) else {
                return Err(invalid(format!("unknown parameter `{key}`")));
            };
            let name = param.as_str();
            match param {
                ListParam::From => set_once(&mut from, name, parse_instant(name, &value)?)?,
                ListParam::To => set_once(&mut to, name, parse_instant(name, &value)?)?,
                ListParam::Harness => filters.harness.push(parse_choice(param, &value)?),
                ListParam::Status => filters.status.push(parse_choice(param, &value)?),
                ListParam::Model => filters.model.push(value),
                ListParam::Cwd => filters.cwd.push(value),
                // ASCII only, as ClickHouse's lower() puts a project in lowercase.
                ListParam::Project => filters.project.push(value.to_ascii_lowercase()),
                ListParam::Search => set_once(&mut search, name, value.trim().to_owned())?,
                ListParam::Origin => set_once(&mut origin, name, parse_choice(param, &value)?)?,
                ListParam::Sort => set_once(&mut sort, name, parse_choice(param, &value)?)?,
                ListParam::Direction => {
                    set_once(&mut direction, name, parse_choice(param, &value)?)?;
                }
                ListParam::Basis => set_once(&mut basis, name, parse_choice(param, &value)?)?,
                ListParam::Tool => {
                    let tool = value
                        .parse()
                        .map_err(|error: sessions::InvalidToolFilter| {
                            invalid(format!("invalid `tool`: {error}"))
                        })?;
                    set_once(&mut filters.tool, name, tool)?;
                }
                ListParam::RunningFirst => {
                    set_once(&mut running_first, name, parse_flag(name, &value)?)?;
                }
                ListParam::FirstPrompts => {
                    set_once(&mut first_prompts, name, parse_flag(name, &value)?)?;
                }
                ListParam::PageToken => set_once(&mut after, name, parse_root_page_token(&value)?)?,
                ListParam::Limit => {
                    let page_limit = value
                        .parse::<u32>()
                        .map_err(|_| {
                            invalid(format!("`limit` must be a whole number, not `{value}`"))
                        })
                        .and_then(|limit| {
                            PageLimit::try_from(limit).map_err(|err| invalid(err.to_string()))
                        })?;
                    set_once(&mut limit, name, page_limit)?;
                }
            }
        }
        let missing = |param: ListParam| invalid(format!("missing parameter `{}`", param.as_str()));
        let from = from.ok_or_else(|| missing(ListParam::From))?;
        let to = to.ok_or_else(|| missing(ListParam::To))?;
        filters.origin = origin.unwrap_or_default();
        filters.search = search.filter(|text| !text.is_empty());
        let order = SessionOrderParams {
            sort: sort.unwrap_or_default(),
            direction: direction.unwrap_or_default(),
            running_first: running_first.unwrap_or(false),
            basis: basis.unwrap_or_default(),
        };
        // A continuation reads its first page's range; the request's must still be valid.
        let requested = TimeRange::new(from, to)?;
        Ok(Self {
            range: after.as_ref().map_or(requested, |cursor| cursor.range),
            filters,
            order,
            first_prompts: first_prompts.unwrap_or(true),
            after,
            size: PageSize::new(limit),
        })
    }
}

impl<S: Send + Sync> FromRequestParts<S> for SessionListQuery {
    type Rejection = Problem;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Problem>> + Send {
        // A sequence of pairs keeps every repeated key.
        let query = Query::<Vec<(String, String)>>::try_from_uri(&parts.uri)
            .map_err(|_| invalid("the query string doesn't parse".to_owned()))
            .and_then(|Query(pairs)| Self::parse(pairs));
        std::future::ready(query)
    }
}

/// `value` of the parameter `name` as a boolean.
fn parse_flag(name: &str, value: &str) -> Result<bool, Problem> {
    value
        .parse()
        .map_err(|_| invalid(format!("`{name}` must be true or false, not `{value}`")))
}

/// `value` of the parameter `param` as `T`, an enum named in snake or kebab case.
fn parse_choice<T: for<'de> Deserialize<'de>>(param: ListParam, value: &str) -> Result<T, Problem> {
    T::deserialize(value.into_deserializer()).map_err(|_: serde::de::value::Error| {
        invalid(format!("`{}` doesn't take `{value}`", param.as_str()))
    })
}

/// Tokens of one session or tree, by bucket.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct TokenCounts {
    /// Uncached input.
    pub(crate) input_uncached: u64,
    /// Read from the prompt cache.
    pub(crate) cache_read: u64,
    /// Written to the five-minute cache.
    pub(crate) cache_write_5m: u64,
    /// Written to the one-hour cache.
    pub(crate) cache_write_1h: u64,
    /// Written to a cache whose lifetime the harness didn't report.
    pub(crate) cache_write_unspecified: u64,
    /// Output, thinking included.
    pub(crate) output: u64,
}

impl TokenCounts {
    /// The count of the bucket named `name`, as a token metric's `kind` names it; `None` for no
    /// bucket's name.
    pub(crate) fn bucket_mut(&mut self, name: &str) -> Option<&mut u64> {
        Some(match name {
            "input_uncached" => &mut self.input_uncached,
            "cache_read" => &mut self.cache_read,
            "cache_write_5m" => &mut self.cache_write_5m,
            "cache_write_1h" => &mut self.cache_write_1h,
            "cache_write_unspecified" => &mut self.cache_write_unspecified,
            "output" => &mut self.output,
            _ => return None,
        })
    }

    /// Every bucket added.
    pub(crate) const fn total(&self) -> u64 {
        self.input_uncached
            + self.cache_read
            + self.cache_write_5m
            + self.cache_write_1h
            + self.cache_write_unspecified
            + self.output
    }
}

impl AddAssign<&Self> for TokenCounts {
    fn add_assign(&mut self, other: &Self) {
        let &Self {
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            cache_write_unspecified,
            output,
        } = other;
        self.input_uncached += input_uncached;
        self.cache_read += cache_read;
        self.cache_write_5m += cache_write_5m;
        self.cache_write_1h += cache_write_1h;
        self.cache_write_unspecified += cache_write_unspecified;
        self.output += output;
    }
}

/// Whether a session opened a pull request or only referenced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ArtifactRole {
    /// The session opened it.
    Opened,
    /// The session named it without opening it: it viewed, linked or reviewed it.
    Referenced,
}

impl From<scry_schema::ArtifactRole> for ArtifactRole {
    fn from(role: scry_schema::ArtifactRole) -> Self {
        match role {
            scry_schema::ArtifactRole::Opened => Self::Opened,
            scry_schema::ArtifactRole::Referenced => Self::Referenced,
        }
    }
}

/// What a session published or named, with the facts only that kind of artifact has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Artifact {
    /// A pull request.
    PullRequest {
        /// Its repository, such as `acme/notes`.
        repository: String,
        /// Its number in the repository.
        number: u64,
        /// Whether the session opened it or only referenced it.
        role: ArtifactRole,
    },
    /// A published frame.
    Frame,
}

impl Artifact {
    /// The API's form of `artifact`, which the session took `role` in.
    fn new(artifact: scry_schema::Artifact, role: scry_schema::ArtifactRole) -> Self {
        match artifact {
            scry_schema::Artifact::PullRequest { repository, number } => Self::PullRequest {
                repository: repository.into(),
                number,
                role: role.into(),
            },
            scry_schema::Artifact::Frame => Self::Frame,
        }
    }
}

/// An artifact a session published, such as a pull request, and when it named it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct PublishedArtifact {
    /// What it is.
    #[serde(flatten)]
    pub(crate) artifact: Artifact,
    /// Where it lives.
    pub(crate) url: String,
    /// Its title; null when the harness gave none.
    #[schema(required = true)]
    pub(crate) title: Option<String>,
    /// When the session first named it.
    pub(crate) first_seen_at: DateTime<Utc>,
    /// When the session last named it.
    pub(crate) last_seen_at: DateTime<Utc>,
}

impl From<&StoredArtifact> for PublishedArtifact {
    fn from(stored: &StoredArtifact) -> Self {
        let StoredArtifact {
            artifact,
            url,
            title,
            first_seen_at,
            last_seen_at,
            role,
        } = stored;
        Self {
            artifact: Artifact::new(artifact.clone(), *role),
            url: url.clone(),
            title: title.clone(),
            first_seen_at: *first_seen_at,
            last_seen_at: *last_seen_at,
        }
    }
}

/// What an orchestrator's store says about a session (T3 Code's thread).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct Orchestrator {
    /// The connector that read it, such as `t3code`.
    pub(crate) id: String,
    /// The thread's title; null when none.
    #[schema(required = true)]
    pub(crate) thread_title: Option<String>,
    /// The worktree it ran in; null when unknown.
    #[schema(required = true)]
    pub(crate) worktree: Option<String>,
    /// The branch it ran on; null when unknown.
    #[schema(required = true)]
    pub(crate) git_branch: Option<String>,
}

/// One session: what it is, and its own counts, tokens and cost, its child sessions' apart.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct SessionSummary {
    /// The session's `event_id`, 32 hex characters.
    pub(crate) id: String,
    /// The harness, such as `claude-code`.
    pub(crate) harness: String,
    /// The harness version at its start; null when unknown.
    #[schema(required = true)]
    pub(crate) harness_version: Option<String>,
    /// The wrapper that ran it (`cli`, `sdk-ts`, `T3 Code`); null when unknown.
    #[schema(required = true)]
    pub(crate) entrypoint: Option<String>,
    /// Its latest title, from the harness, else its orchestrator's thread; null when none.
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
    /// Codex's commit at the start; null for other harnesses or when unknown.
    #[schema(required = true)]
    pub(crate) codex_git_commit: Option<String>,
    /// The repository's remote URL the harness captured (Codex, and Claude Code with
    /// `OTEL_METRICS_INCLUDE_REPOSITORY` on); null when unknown.
    #[schema(required = true)]
    pub(crate) git_repository_url: Option<String>,
    /// Canonical repository host/path from the captured remote; null when unavailable.
    #[schema(required = true)]
    pub(crate) project: Option<String>,
    /// When it started.
    pub(crate) start: DateTime<Utc>,
    /// When it ended; null while it runs, when no end fact exists, or when it was active after its
    /// latest one.
    #[schema(required = true)]
    pub(crate) end: Option<DateTime<Utc>>,
    /// How it ended; `unknown` while it runs, without an end fact, or when it was active after its
    /// latest end.
    pub(crate) status: StepStatus,
    /// Unknown status with activity strictly within six minutes of this response's clock.
    pub(crate) is_running: bool,
    /// Why it ended, as the harness put it; null when it gave no reason or has no end.
    #[schema(required = true)]
    pub(crate) end_reason: Option<String>,
    /// When its latest turn, call, tool call or message started, or a call's OTel facet was
    /// recorded (when its request completed); null when none has.
    #[schema(required = true)]
    pub(crate) last_activity_at: Option<DateTime<Utc>>,
    /// When the session's stored figures (its header, counts, tokens, cost and artifacts) were
    /// last stored. A replay, a late record, or a price or model-alias edit's re-price stores them
    /// again, so a page holding an ended session reads it again once this passes the session's end
    /// or its replay's finish.
    pub(crate) settled_at: DateTime<Utc>,
    /// The session it sits below; null for a root.
    #[schema(required = true)]
    pub(crate) parent_session_id: Option<String>,
    /// Its tree's root, its own id for a root: the root its newest root link names, else the one
    /// its row names.
    pub(crate) root_session_id: String,
    /// How it relates to its parent; null for a root.
    #[schema(required = true)]
    pub(crate) relation: Option<Relation>,
    /// The parent's tool call that started it, when the session's own records lead to one, as a
    /// Claude Code Workflow agent's do; null for any other, whose call names it as its
    /// `spawned_session_id`.
    #[schema(required = true)]
    pub(crate) spawned_by_tool_call_id: Option<String>,
    /// Whether a program started it and its harness never persisted it, such as a Guardian
    /// review or a `codex exec --ephemeral` run; the list groups these as Background.
    pub(crate) is_background: bool,
    /// What an orchestrator's store says about it; null when none ran it.
    #[schema(required = true)]
    pub(crate) orchestrator: Option<Orchestrator>,
    /// The models its calls ran, the most-used first.
    pub(crate) models: Vec<String>,
    /// The accounts its calls billed, as the harness's login names them.
    pub(crate) accounts: Vec<String>,
    /// The harness installs that ran its calls on no login (an API key or a cloud provider), by
    /// install id; never one of `accounts`.
    pub(crate) installs: Vec<String>,
    /// The names of the hosts that ran its `installs`' calls, as their agents report them; empty
    /// when no such host's agent has reported a name.
    pub(crate) install_host_names: Vec<String>,
    /// The emails its calls' telemetry carried.
    pub(crate) account_emails: Vec<String>,
    /// The people its calls are attributed to, by person id.
    pub(crate) person_ids: Vec<String>,
    /// Its turns.
    pub(crate) turn_count: u64,
    /// Its turns the harness started rather than a person.
    pub(crate) harness_turn_count: u64,
    /// Its model calls.
    pub(crate) llm_call_count: u64,
    /// Its tool calls.
    pub(crate) tool_call_count: u64,
    /// Its tool calls that ended in an error.
    pub(crate) failed_tool_call_count: u64,
    /// Its tool calls a person or a permission rule denied; never counted as failures.
    pub(crate) denied_tool_call_count: u64,
    /// Its errors: failed model requests and their attempts.
    pub(crate) error_count: u64,
    /// Its errors the harness marked retryable.
    pub(crate) retryable_error_count: u64,
    /// Its waits on a person: permission prompts and questions.
    pub(crate) wait_count: u64,
    /// The time its ended waits took, in milliseconds.
    pub(crate) wait_ms: u64,
    /// Its compactions.
    pub(crate) compaction_count: u64,
    /// Its hook runs.
    pub(crate) hook_run_count: u64,
    /// Its tokens, by bucket.
    pub(crate) tokens: TokenCounts,
    /// Its estimated cost, per billing kind, each kind apart, at the prices in force when its
    /// figures were stored.
    pub(crate) cost_estimated_nano_usd: CostByBillingKind,
    /// Call lines excluded from the stored estimate because all counts or a required rate
    /// were missing.
    pub(crate) unpriced_line_count: u64,
    /// The cost its harness reported, in nano-dollars; null when it reported none.
    #[schema(required = true)]
    pub(crate) cost_reported_nano_usd: Option<u64>,
    /// The largest input one of its calls sent, in tokens; null without a call.
    #[schema(required = true)]
    pub(crate) context_peak_tokens: Option<u64>,
    /// That call's model's context window, in tokens; null when unknown.
    #[schema(required = true)]
    pub(crate) context_window_tokens: Option<u64>,
    /// The frames it published, by URL, then its pull requests: the repository it last named one
    /// of first, each repository's highest number first.
    pub(crate) artifacts: Vec<PublishedArtifact>,
    /// Where it stands in a replay run that hasn't ended, pending from the run's start, before
    /// the run has listed its steps too; null when no such run will replay it, so its rows are
    /// the running normalizers'.
    #[schema(required = true)]
    pub(crate) replay: Option<SessionReplay>,
}

impl SessionSummary {
    /// Its id and title, as [`first_prompt_lines`] takes them.
    fn named(&self) -> (&str, Option<&str>) {
        (&self.id, self.title.as_deref())
    }

    /// Where it stands in one word: `running`, else how it ended.
    pub(crate) fn status_word(&self) -> &'static str {
        if self.is_running {
            return "running";
        }
        scry_schema::StepStatus::from(self.status).as_str()
    }
}

/// What a session and every session below it add up to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct TreeRollup {
    /// The sessions below it.
    pub(crate) child_session_count: u64,
    /// The sessions below it that ended in an error.
    pub(crate) failed_child_session_count: u64,
    /// The sessions below it that were interrupted or cancelled.
    pub(crate) cancelled_child_session_count: u64,
    /// The wall-clock time from the first start to the last end or activity, in milliseconds.
    pub(crate) duration_ms: u64,
    /// Model calls.
    pub(crate) llm_call_count: u64,
    /// Tool calls.
    pub(crate) tool_call_count: u64,
    /// Tool calls that ended in an error.
    pub(crate) failed_tool_call_count: u64,
    /// Errors: failed model requests and their attempts.
    pub(crate) error_count: u64,
    /// Tokens, by bucket.
    pub(crate) tokens: TokenCounts,
    /// Estimated cost, per billing kind, at the prices in force when each session's figures were
    /// stored.
    pub(crate) cost_estimated_nano_usd: CostByBillingKind,
    /// Call lines excluded from the stored estimates because all counts or a required rate
    /// were missing.
    pub(crate) unpriced_line_count: u64,
    /// The cost its sessions' harnesses reported; null when none of its sessions reported one.
    #[schema(required = true)]
    pub(crate) cost_reported: Option<ReportedCost>,
}

/// The cost the harnesses of some sessions reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ReportedCost {
    /// The sum of their reports, in nano-dollars.
    pub(crate) nano_usd: u64,
    /// How many sessions reported one, so a part of a tree can tell none from $0.
    pub(crate) session_count: u64,
}

impl From<sessions::TreeRollup> for TreeRollup {
    fn from(rollup: sessions::TreeRollup) -> Self {
        let sessions::TreeRollup {
            child_session_count,
            failed_child_session_count,
            cancelled_child_session_count,
            duration_ms,
            llm_call_count,
            tool_call_count,
            failed_tool_call_count,
            error_count,
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            cache_write_unspecified,
            output,
            included_nano_usd,
            overflow_nano_usd,
            metered_nano_usd,
            unknown_nano_usd,
            unpriced_line_count,
            cost_reported,
        } = rollup;
        Self {
            child_session_count,
            failed_child_session_count,
            cancelled_child_session_count,
            duration_ms,
            llm_call_count,
            tool_call_count,
            failed_tool_call_count,
            error_count,
            tokens: TokenCounts {
                input_uncached,
                cache_read,
                cache_write_5m,
                cache_write_1h,
                cache_write_unspecified,
                output,
            },
            cost_estimated_nano_usd: CostByBillingKind {
                included: included_nano_usd,
                overflow: overflow_nano_usd,
                metered: metered_nano_usd,
                unknown: unknown_nano_usd,
            },
            unpriced_line_count,
            cost_reported: cost_reported.map(ReportedCost::from),
        }
    }
}

impl From<sessions::ReportedCost> for ReportedCost {
    fn from(reported: sessions::ReportedCost) -> Self {
        let sessions::ReportedCost {
            nano_usd,
            session_count,
        } = reported;
        Self {
            nano_usd,
            session_count,
        }
    }
}

/// A root session in a list, with its tree's rollup.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct SessionListItem {
    /// Exact lifetime costs on usage-sorted pages, before rounding for display.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tree_cost_usd: Option<ExactCost>,
    /// The root's own part of the exact lifetime costs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) own_cost_usd: Option<ExactCost>,
    /// The root session.
    pub(crate) session: SessionSummary,
    /// It and every session below it.
    pub(crate) tree: TreeRollup,
}

/// How many sessions of a list hold one value of a filter, under the other filters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct FacetCount {
    /// The value, as the filter takes it; empty for an unknown folder or no model.
    pub(crate) value: String,
    /// The sessions.
    pub(crate) session_count: u64,
}

impl From<sessions::FacetCount> for FacetCount {
    fn from(count: sessions::FacetCount) -> Self {
        let sessions::FacetCount {
            value,
            session_count,
        } = count;
        Self {
            value,
            session_count,
        }
    }
}

/// The list's facets: each filter's values with their counts, the most sessions first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct SessionFacets {
    /// By harness.
    pub(crate) harness: Vec<FacetCount>,
    /// By end status.
    pub(crate) status: Vec<FacetCount>,
    /// By the model the session's own calls ran most.
    pub(crate) model: Vec<FacetCount>,
    /// By working folder.
    pub(crate) cwd: Vec<FacetCount>,
    /// By canonical repository identity, with empty text for unavailable values.
    pub(crate) project: Vec<FacetCount>,
}

/// A page of root sessions in the requested order.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct SessionPage {
    /// Count used for a cost, token or tool sort. The next page uses it while it is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) table: Option<String>,
    /// The first page's effective clock, retained by continuation tokens for running state.
    pub(crate) as_of: DateTime<Utc>,
    /// The root sessions.
    pub(crate) items: Vec<SessionListItem>,
    /// The next page's token; null on the last page.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
    /// The roots the filters keep, over every page.
    pub(crate) session_count: u64,
    /// The filters' values over the range.
    pub(crate) facets: SessionFacets,
}

/// A normalizer version that wrote some of a session's rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct NormalizerVersion {
    /// The stream it read, such as `claude-code.transcript`.
    pub(crate) stream: String,
    /// The version.
    pub(crate) version: u32,
}

/// How a session's provider bills it, from its harness's billing facet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct Billing {
    /// The provider, such as `openai`; null when unknown.
    #[schema(required = true)]
    pub(crate) provider: Option<String>,
    /// How it signed in, such as `ApiKey`; null when unknown.
    #[schema(required = true)]
    pub(crate) auth_mode: Option<String>,
    /// Claude Code's fast-mode state; null for other harnesses or when unknown.
    #[schema(required = true)]
    pub(crate) claude_code_fast_mode_state: Option<String>,
    /// Why Claude Code's fast mode was off; null when it wasn't or nobody said.
    #[schema(required = true)]
    pub(crate) claude_code_fast_mode_disabled_reason: Option<String>,
}

/// The name of a fork's original, which belongs to another tree.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct ForkParent {
    /// The original's current title, when named.
    #[schema(required = true)]
    title: Option<String>,
    /// Its first prompt line when untitled and readable.
    #[schema(required = true)]
    first_prompt: Option<String>,
}

/// One session in full.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct SessionDetail {
    /// What the list shows.
    pub(crate) session: SessionSummary,
    /// It and every session below it.
    pub(crate) tree: TreeRollup,
    /// The tree it belongs to, from its root, when the request asked for it (`include_tree`);
    /// null otherwise.
    #[schema(required = true)]
    pub(crate) root_tree: Option<SessionTree>,
    /// The fork's original when requested with the tree and readable. Null after deletion.
    #[schema(required = true)]
    pub(crate) fork_parent: Option<ForkParent>,
    /// Each normalizer version that wrote its rows, by stream.
    pub(crate) normalizer_versions: Vec<NormalizerVersion>,
    /// Its billing facet; null when its harness wrote none.
    #[schema(required = true)]
    pub(crate) billing: Option<Billing>,
}

/// What a session's read answers besides the session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct SessionReadParams {
    /// Whether to answer the tree the session belongs to, from its root, in `root_tree`, as the
    /// session page shows it; false by default.
    #[serde(default)]
    #[param(required = false)]
    pub(crate) include_tree: bool,
}

/// The id path of every per-session endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct SessionPath {
    /// The session.
    pub(crate) session_id: SessionRef,
}

/// One step of a session's timeline, a row of one step table: the step header every table shares,
/// and the facts of its kind.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct TimelineStep {
    /// The step's `event_id`.
    pub(crate) id: String,
    /// Its turn; null for a turn itself and for a step outside every turn.
    #[schema(required = true)]
    pub(crate) turn_id: Option<String>,
    /// The step containing it, such as the tool call a wait or a subagent's model call sits
    /// under; null at the top of its turn.
    #[schema(required = true)]
    pub(crate) parent_id: Option<String>,
    /// When it started.
    pub(crate) start: DateTime<Utc>,
    /// When it ended, from its latest end fact else its own row, or for a superseded turn the
    /// next turn's start; null while it runs or when no record says.
    #[schema(required = true)]
    pub(crate) end: Option<DateTime<Utc>>,
    /// How it ended.
    pub(crate) status: StepStatus,
    /// Its canonical model/tool p95 comparison; null without a duration or supported baseline,
    /// or for another step kind. A missing classification does not mean the call was fast.
    #[schema(required = true)]
    pub(crate) slow: Option<SlowTag>,
    /// What kind of step it is, with the facts that kind has.
    pub(crate) detail: StepDetail,
}

/// One model or tool call against the tenant's canonical preceding-seven-UTC-day p95.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct SlowTag {
    /// The canonical call's UTC day, independent of its displayed start/end span.
    pub(crate) day: NaiveDate,
    /// The preceding seven UTC days' p95 duration, in milliseconds.
    #[schema(minimum = 0)]
    pub(crate) threshold_ms: f64,
    /// The timed calls behind the threshold, at least 20.
    #[schema(minimum = 20)]
    pub(crate) samples: u64,
    /// Whether its canonical duration strictly exceeds the threshold; equality is false.
    pub(crate) is_slow: bool,
}

impl From<sessions::SlowTagRow> for SlowTag {
    fn from(row: sessions::SlowTagRow) -> Self {
        Self {
            day: row.day,
            threshold_ms: row.threshold_ms,
            samples: row.samples,
            is_slow: row.is_slow != 0,
        }
    }
}

/// What kind of step a timeline row is, with that kind's own facts.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum StepDetail {
    /// A prompt to its final response.
    Turn {
        /// Who started it: a person, or the harness; null when the harness recorded no starter.
        #[schema(required = true)]
        started_by: Option<TurnStarter>,
        /// Codex's time to its first token, in milliseconds; null for other harnesses.
        #[schema(required = true)]
        codex_ttft_ms: Option<u64>,
        /// The model selected for the turn, when recorded separately from its calls.
        #[schema(required = true)]
        requested_model: Option<String>,
        /// Whole-turn input including cache reads and writes. Never added to the call counts.
        #[schema(required = true)]
        reported_input_tokens: Option<u64>,
        /// Whole-turn output including reasoning. Null if absent or marked incomplete.
        #[schema(required = true)]
        reported_output_tokens: Option<u64>,
    },
    /// A model call.
    LlmCall {
        /// The model asked for; null when unknown.
        #[schema(required = true)]
        requested_model: Option<String>,
        /// The model that answered; null when unknown.
        #[schema(required = true)]
        served_model: Option<String>,
        /// Its tokens, by bucket; all zero when none of its lines was read (then
        /// `unpriced_line_count` is 1).
        tokens: TokenCounts,
        /// Its estimated cost, per billing kind.
        cost_estimated_nano_usd: CostByBillingKind,
        /// Lines excluded from the estimate because all counts or a required rate are missing.
        /// Counts one when the pricing read missed the call.
        unpriced_line_count: u64,
        /// Its measured duration from the request or sampling span, in milliseconds.
        /// Null without timing evidence, even if the step starts and ends at the same instant.
        #[schema(required = true)]
        duration_ms: Option<u64>,
        /// The cost its harness reported, in nano-dollars; null when it reported none.
        #[schema(required = true)]
        cost_reported_nano_usd: Option<u64>,
        /// Its time to first token, in milliseconds; null when no record says.
        #[schema(required = true)]
        ttft_ms: Option<u64>,
        /// Why the model stopped, as the harness wrote it (`end_turn`, `tool_use`); null when
        /// unknown.
        #[schema(required = true)]
        stop_reason: Option<String>,
        /// Its service tier, such as `priority`; null when unknown.
        #[schema(required = true)]
        service_tier: Option<String>,
        /// Its speed; null when unknown.
        #[schema(required = true)]
        speed: Option<PriceSpeed>,
        /// The failed attempts before it answered.
        failed_attempt_count: u64,
    },
    /// A tool call.
    ToolCall {
        /// The tool's name, such as `Bash` or `mcp__playwright__click`.
        name: String,
        /// What runs it.
        tool_kind: ToolKind,
        /// What it does, as its harness declares it; null for a tool its harness doesn't declare,
        /// such as a built-in name its pinned version doesn't define.
        #[schema(required = true)]
        category: Option<ToolCategory>,
        /// Its MCP server; null for a tool that isn't an MCP tool.
        #[schema(required = true)]
        server: Option<String>,
        /// How its permission was decided, as the harness wrote it; null when nothing was asked.
        #[schema(required = true)]
        permission_decision: Option<String>,
        /// Who decided it, such as `config` or `user_reject`; null when nothing was asked.
        #[schema(required = true)]
        decision_source: Option<String>,
        /// A shell command's exit code; null for other tools or when unknown.
        #[schema(required = true)]
        exit_code: Option<i64>,
        /// Its result's size in bytes; null when unknown.
        #[schema(required = true)]
        result_size_bytes: Option<u64>,
        /// The session it started, such as a subagent's; null when it started none.
        #[schema(required = true)]
        spawned_session_id: Option<String>,
        /// Whether the tool ran, as Codex's OTel reports it for a model-level call, apart from the
        /// call's status: true when a command ran though it may have failed. Null for an inner
        /// command, another harness, or a call OTel didn't report.
        #[schema(required = true)]
        codex_has_run: Option<bool>,
        /// A shell command's pipeline stages, each a program and its subcommand; empty for other
        /// tools or a command the parser couldn't read.
        shell_stages: Vec<ShellStage>,
    },
    /// A wait on a person.
    Wait {
        /// What it waited for.
        wait_kind: WaitKind,
        /// What the person or a rule decided, as the harness wrote it; null while it waits.
        #[schema(required = true)]
        permission_decision: Option<String>,
        /// Who decided it; null while it waits.
        #[schema(required = true)]
        decision_source: Option<String>,
    },
    /// A hook run.
    HookRun {
        /// The hook event, such as `PreToolUse`.
        event: String,
        /// The command it ran; null when the harness didn't record it.
        #[schema(required = true)]
        command: Option<String>,
        /// Its exit code; null when unknown.
        #[schema(required = true)]
        exit_code: Option<i64>,
    },
    /// A compaction.
    Compaction {
        /// What started it; null when the harness records none, as Codex doesn't.
        #[schema(required = true)]
        trigger: Option<CompactionTrigger>,
        /// The context's tokens before it; null when unknown.
        #[schema(required = true)]
        tokens_before: Option<u64>,
        /// The context's tokens after it; null when unknown.
        #[schema(required = true)]
        tokens_after: Option<u64>,
        /// Whether `tokens_after` is the harness's estimate (Codex) rather than its count.
        is_tokens_after_estimated: bool,
    },
}

/// Who started a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TurnStarter {
    /// A person, at the harness's prompt or an SDK host's.
    Person,
    /// The harness itself: a scheduled task, a notification, an automatic continuation.
    Harness,
}

impl From<scry_schema::TurnStarter> for TurnStarter {
    fn from(starter: scry_schema::TurnStarter) -> Self {
        match starter {
            scry_schema::TurnStarter::Person => Self::Person,
            scry_schema::TurnStarter::Harness => Self::Harness,
        }
    }
}

/// What started a compaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompactionTrigger {
    /// The person asked for it.
    Manual,
    /// The harness started it at its context threshold.
    Auto,
}

impl From<scry_schema::CompactionTrigger> for CompactionTrigger {
    fn from(trigger: scry_schema::CompactionTrigger) -> Self {
        match trigger {
            scry_schema::CompactionTrigger::Manual => Self::Manual,
            scry_schema::CompactionTrigger::Auto => Self::Auto,
        }
    }
}

impl From<scry_schema::Speed> for PriceSpeed {
    fn from(speed: scry_schema::Speed) -> Self {
        match speed {
            scry_schema::Speed::Standard => Self::Standard,
            scry_schema::Speed::Fast => Self::Fast,
            scry_schema::Speed::Ultrafast => Self::Ultrafast,
        }
    }
}

/// What runs a tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolKind {
    /// The harness's own tool.
    Builtin,
    /// An MCP server's tool.
    Mcp,
    /// A skill.
    Skill,
    /// A subagent.
    Subagent,
}

impl From<scry_schema::ToolKind> for ToolKind {
    fn from(kind: scry_schema::ToolKind) -> Self {
        match kind {
            scry_schema::ToolKind::Builtin => Self::Builtin,
            scry_schema::ToolKind::Mcp => Self::Mcp,
            scry_schema::ToolKind::Skill => Self::Skill,
            scry_schema::ToolKind::Subagent => Self::Subagent,
        }
    }
}

/// What a tool does, shared across harnesses where they mean the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolCategory {
    /// Runs a shell command.
    Shell,
    /// Reads a file.
    FileRead,
    /// Edits a file in place.
    FileEdit,
    /// Writes a whole file.
    FileWrite,
    /// Searches code or files.
    CodeSearch,
    /// Searches the web.
    WebSearch,
    /// Fetches a web page.
    WebFetch,
    /// Writes or updates a plan.
    Plan,
    /// Asks the person a question.
    Question,
    /// Schedules work.
    Schedule,
    /// Messages another agent.
    AgentMessage,
    /// Reads or makes an image.
    Image,
    /// A tool its harness declares, but with no category that fits.
    Other,
}

impl From<scry_schema::ToolCategory> for ToolCategory {
    fn from(category: scry_schema::ToolCategory) -> Self {
        use scry_schema::ToolCategory as Stored;
        match category {
            Stored::Shell => Self::Shell,
            Stored::FileRead => Self::FileRead,
            Stored::FileEdit => Self::FileEdit,
            Stored::FileWrite => Self::FileWrite,
            Stored::CodeSearch => Self::CodeSearch,
            Stored::WebSearch => Self::WebSearch,
            Stored::WebFetch => Self::WebFetch,
            Stored::Plan => Self::Plan,
            Stored::Question => Self::Question,
            Stored::Schedule => Self::Schedule,
            Stored::AgentMessage => Self::AgentMessage,
            Stored::Image => Self::Image,
            Stored::Other => Self::Other,
        }
    }
}

/// What a wait waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WaitKind {
    /// A permission prompt.
    Permission,
    /// A question to the person.
    UserInput,
}

impl From<scry_schema::WaitKind> for WaitKind {
    fn from(kind: scry_schema::WaitKind) -> Self {
        match kind {
            scry_schema::WaitKind::Permission => Self::Permission,
            scry_schema::WaitKind::UserInput => Self::UserInput,
        }
    }
}

/// One stage of a shell pipeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ShellStage {
    /// The program, such as `git`.
    pub(crate) program: String,
    /// Its subcommand, such as `status`, for a program on the declared list; null otherwise.
    #[schema(required = true)]
    pub(crate) subcommand: Option<String>,
}

/// A page of a session's steps, by start, then id.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct TimelinePage {
    /// The steps.
    pub(crate) items: Vec<TimelineStep>,
    /// The next page's token; null on the last page.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
}

/// One message of a session's transcript.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct Message {
    /// The message's `event_id`.
    pub(crate) id: String,
    /// Its turn; null outside one.
    #[schema(required = true)]
    pub(crate) turn_id: Option<String>,
    /// The message it answers or follows (Claude Code's `parentUuid`); null for a thread's first.
    #[schema(required = true)]
    pub(crate) parent_id: Option<String>,
    /// When it was written.
    pub(crate) ts: DateTime<Utc>,
    /// Who wrote it.
    pub(crate) role: MessageRole,
    /// Whether it sits on a side chain, off the main thread (Claude Code's `isSidechain`).
    pub(crate) is_sidechain: bool,
    /// Whether the harness wrote it into the conversation rather than a person or the model,
    /// such as a system reminder or a compaction summary; null when the harness records no such
    /// mark.
    #[schema(required = true)]
    pub(crate) is_injected: Option<bool>,
    /// Whether Claude Code wrote it to end a request that failed for good.
    pub(crate) is_api_error: bool,
    /// The `id` of the model-call step that wrote it, from the record that holds the message:
    /// Claude Code response lines and Antigravity planner responses identify their calls.
    /// Null on input, API error lines and Codex or Grok Build messages that name no call.
    #[schema(required = true)]
    pub(crate) llm_call_id: Option<String>,
    /// What it holds.
    pub(crate) content: MessageContent,
    /// Its place in thread order, which sorts as a string with the others' and with a live
    /// feed's transcript `from`; as a `page_token`, it reads the messages after it.
    pub(crate) position: String,
}

/// What a message holds: its blocks, the fact that no content row holds any, or the fact that
/// its harness withheld them.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum MessageContent {
    /// The content, block by block. Each secret the sanitizer tagged reads as a
    /// `[secret:<rule>:<index>]` placeholder in the blocks' text, which
    /// `GET /api/v0/sessions/{session_id}/secrets/{source}/{id}` reveals.
    Blocks {
        /// The blocks, in order.
        blocks: Vec<ContentBlock>,
        /// The revision of the content row the blocks come from, which a reveal through the
        /// `message` source sends.
        revision: ContentRevision,
    },
    /// No content row holds its blocks: an empty prompt, or a message whose content row a replay
    /// is swapping.
    Unstored,
    /// The harness didn't send the content.
    Withheld {
        /// The harness, such as `codex`.
        harness: String,
        /// The setting that would capture it, as the harness spells it (`log_user_prompt`).
        setting: String,
        /// Its length in the harness's own unit, when it sent one: characters for Codex, UTF-16
        /// code units for Claude Code; null otherwise.
        #[schema(required = true)]
        length: Option<u64>,
    },
}

/// One block of a message, in a form the harnesses share.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ContentBlock {
    /// Text.
    Text {
        /// The text.
        text: String,
    },
    /// The model's reasoning.
    Thinking {
        /// The reasoning; null when the provider redacted it.
        #[schema(required = true)]
        text: Option<String>,
    },
    /// The model asks for a tool call.
    ToolUse {
        /// The tool call's `event_id`, so the page can join its timeline step; null when no
        /// stored tool call matches.
        #[schema(required = true)]
        tool_call_id: Option<String>,
        /// The tool's name.
        name: String,
        /// Its arguments, as the JSON text the model sent.
        input: String,
    },
    /// A tool call's result, sent back to the model.
    ToolResult {
        /// The tool call's `event_id`; null when no stored tool call matches.
        #[schema(required = true)]
        tool_call_id: Option<String>,
        /// Its text and the row that holds it, or the row it names while that isn't stored yet.
        content: ToolResultContent,
        /// Whether the harness marked it an error.
        is_error: bool,
    },
    /// An image.
    Image {
        /// Its media type, such as `image/png`; null when unknown.
        #[schema(required = true)]
        media_type: Option<String>,
    },
    /// A block of a type no other variant covers, as the harness wrote it.
    Other {
        /// Its type, as the harness named it; empty when the block names none or the content
        /// isn't JSON.
        block_type: String,
        /// The whole block, as JSON text.
        raw: String,
    },
}

/// Where a tool result's text comes from: the row that holds the text, its text parts joined,
/// whose secrets its placeholders name, or the row it names while that isn't stored yet.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ToolResultContent {
    /// The message holds the text: its secrets reveal through the `message` source.
    Inline {
        /// The result's text parts as the message holds them, joined by newlines.
        text: String,
    },
    /// A tool call's stored result holds the text: its secrets reveal through the
    /// `tool_result` source.
    Stored {
        /// The tool call whose stored result it is, as `event_id`.
        row_id: String,
        /// The stored result: its text as stored, or its JSON content's text parts joined.
        text: String,
        /// The revision of the stored result row, which a reveal through the `tool_result`
        /// source sends.
        revision: ContentRevision,
    },
    /// It names a result row the server hasn't stored yet, so it has no text.
    Unstored {
        /// The tool call whose stored result it names, as `event_id`.
        row_id: String,
    },
}

impl From<sessions::MessageContent> for MessageContent {
    fn from(content: sessions::MessageContent) -> Self {
        match content {
            sessions::MessageContent::Blocks { blocks, revision } => Self::Blocks {
                blocks: blocks.into_iter().map(ContentBlock::from).collect(),
                revision: revision.into(),
            },
            sessions::MessageContent::Unstored => Self::Unstored,
            sessions::MessageContent::Withheld {
                harness,
                setting,
                length,
            } => Self::Withheld {
                harness: harness.to_string(),
                setting,
                length,
            },
        }
    }
}

impl From<sessions::ContentBlock> for ContentBlock {
    fn from(block: sessions::ContentBlock) -> Self {
        let id = |call: Option<EventId>| call.map(|call| call.to_string());
        match block {
            sessions::ContentBlock::Text(text) => Self::Text { text },
            sessions::ContentBlock::Thinking(text) => Self::Thinking { text },
            sessions::ContentBlock::ToolUse {
                tool_call_id,
                name,
                input,
            } => Self::ToolUse {
                tool_call_id: id(tool_call_id),
                name,
                input,
            },
            sessions::ContentBlock::ToolResult {
                tool_call_id,
                content,
                is_error,
            } => Self::ToolResult {
                tool_call_id: id(tool_call_id),
                content: content.into(),
                is_error,
            },
            sessions::ContentBlock::Image(media_type) => Self::Image { media_type },
            sessions::ContentBlock::Other { block_type, raw } => Self::Other { block_type, raw },
        }
    }
}

impl From<sessions::ToolResultContent> for ToolResultContent {
    fn from(content: sessions::ToolResultContent) -> Self {
        match content {
            sessions::ToolResultContent::Inline(text) => Self::Inline { text },
            sessions::ToolResultContent::Stored {
                row_id,
                text,
                revision,
            } => Self::Stored {
                row_id: row_id.to_string(),
                text,
                revision: revision.into(),
            },
            sessions::ToolResultContent::Unstored { row_id } => Self::Unstored {
                row_id: row_id.to_string(),
            },
        }
    }
}

/// A page of a session's messages, in thread order: each message after the one it follows.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MessagePage {
    /// The messages.
    pub(crate) items: Vec<Message>,
    /// The next page's token; null on the last page.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
}

/// One session of a tree, with what its subtree adds up to.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct TreeNode {
    /// The session.
    pub(crate) session: SessionSummary,
    /// It and every session below it.
    pub(crate) tree: TreeRollup,
    /// The session it hangs from in this tree, the one its rollups count it in: the parent its
    /// row names when that parent is in the tree, else the root, which also takes a session
    /// whose named parents loop; null for the root. It differs from `session.parent_session_id`
    /// when that parent is outside the tree or closes a loop.
    #[schema(required = true)]
    pub(crate) tree_parent_session_id: Option<String>,
}

/// A session tree: its root and every session below it, each parent before its children,
/// siblings by start. Each node's `tree_parent_session_id` names its parent among the nodes, or
/// the root, whose node is absent when the root has no row.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct SessionTree {
    /// The root session's id.
    pub(crate) root_session_id: String,
    /// The sessions, the root first.
    pub(crate) nodes: Vec<TreeNode>,
}

/// What a search looks for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct SearchParams {
    /// The words to find in messages; a message matches when it holds every one.
    pub(crate) q: String,
}

/// Who wrote a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MessageRole {
    /// The person, or a harness speaking for them.
    User,
    /// The model.
    Assistant,
    /// The harness's own instructions or notices.
    System,
    /// Codex's developer instructions.
    Developer,
}

impl From<scry_schema::MessageRole> for MessageRole {
    fn from(role: scry_schema::MessageRole) -> Self {
        match role {
            scry_schema::MessageRole::User => Self::User,
            scry_schema::MessageRole::Assistant => Self::Assistant,
            scry_schema::MessageRole::System => Self::System,
            scry_schema::MessageRole::Developer => Self::Developer,
        }
    }
}

/// One message that matched a search.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct SearchHit {
    /// The session it belongs to.
    pub(crate) session_id: String,
    /// The message.
    pub(crate) message_id: String,
    /// When it was written.
    pub(crate) ts: DateTime<Utc>,
    /// Who wrote it; null while its message row hasn't arrived.
    #[schema(required = true)]
    pub(crate) role: Option<MessageRole>,
    /// Whether the harness wrote it into the conversation: true for a line the harness wrote,
    /// false for a person's prompt or the model's line, null when the harness records no such
    /// marker or the message row hasn't arrived.
    #[schema(required = true)]
    pub(crate) is_injected: Option<bool>,
    /// Up to 240 characters of its text around the first word searched for.
    pub(crate) snippet: String,
}

/// A page of search hits, newest first.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct SearchPage {
    /// The hits.
    pub(crate) items: Vec<SearchHit>,
    /// The next page's token; null on the last page.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
}

/// `cursor` as a page token, `<nanoseconds since the epoch>.<id>`; none for an instant past
/// 2262, which no stored row holds.
fn page_token(cursor: Cursor) -> Option<String> {
    let Cursor { at, id } = cursor;
    at.timestamp_nanos_opt().map(|ns| format!("{ns}.{id}"))
}

/// The refusal of a page token this API didn't write.
fn refused_page_token() -> Problem {
    invalid("`page_token` isn't a token this endpoint returned".to_owned())
}

/// The cursor a page token names; refused when this API didn't write it.
pub(super) fn parse_page_token(token: &str) -> Result<Cursor, Problem> {
    let (ns, id) = token.split_once('.').ok_or_else(refused_page_token)?;
    Ok(Cursor {
        at: DateTime::from_timestamp_nanos(ns.parse().map_err(|_| refused_page_token())?),
        id: id.parse().map_err(|_| refused_page_token())?,
    })
}

/// A root-list cursor, retaining its typed fact and effective clock. Other endpoints keep
/// their own tokens; neither a transcript cursor nor a malformed fact is a list position.
fn parse_root_page_token(token: &str) -> Result<RootCursor, Problem> {
    let cursor: RootCursor = serde_json::from_str(token).map_err(|_| refused_page_token())?;
    if cursor.position.at.timestamp_nanos_opt().is_none()
        || cursor.as_of.timestamp_nanos_opt().is_none()
    {
        return Err(refused_page_token());
    }
    Ok(cursor)
}

/// The opaque JSON form of an evaluated root-list position.
fn root_page_token(cursor: &RootCursor) -> Option<String> {
    serde_json::to_string(cursor).ok()
}

/// The established activity window, including future captured activity and its strict boundary.
fn is_running(
    status: StepStatus,
    last_activity_at: Option<DateTime<Utc>>,
    as_of: DateTime<Utc>,
) -> bool {
    status == StepStatus::Unknown
        && last_activity_at.is_some_and(|at| {
            as_of - at < chrono::Duration::minutes(sessions::RUNNING_WINDOW_MINUTES.into())
        })
}

/// The API boundary's clock, passed into list ordering and every summary's activity policy.
#[expect(
    clippy::disallowed_methods,
    reason = "the server captures current time at its API edge; feature queries and summaries take it as a parameter"
)]
fn clock() -> DateTime<Utc> {
    Utc::now()
}

/// The items a page holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PageSize(u32);

impl PageSize {
    /// The size `limit` asks for, else [`DEFAULT_PAGE_LIMIT`].
    fn new(limit: Option<PageLimit>) -> Self {
        Self(limit.map_or(DEFAULT_PAGE_LIMIT, |limit| limit.get().get()))
    }

    /// The rows to fetch for the page: its own, and one more, which shows that another page
    /// follows.
    const fn fetch(self) -> u32 {
        self.0 + 1
    }

    /// `rows`, fetched by [`Self::fetch`], cut to the page, with the token `token` writes for its
    /// last row when a row past it shows another page follows.
    fn rows<T>(self, mut rows: Vec<T>, token: impl FnOnce(&T) -> Option<String>) -> PageRows<T> {
        let size = usize::try_from(self.0).unwrap_or(usize::MAX);
        let another_follows = rows.len() > size;
        rows.truncate(size);
        let next_page_token = rows.last().filter(|_| another_follows).and_then(token);
        PageRows {
            rows,
            next_page_token,
        }
    }
}

/// One page of rows and the token of the page after it.
struct PageRows<T> {
    /// The page's rows.
    rows: Vec<T>,
    /// The token after its last row; null on the last page.
    next_page_token: Option<String>,
}

/// Lists the root sessions that started in a range, newest first, each with its tree's
/// rollup, and the filters' facets. A `page_token` carries its first page's range and clock, so
/// every page of one list reads that range at that clock: with a token, `from` and `to` must
/// still form a valid range but are ignored, and a token sent with another tenant's request or
/// other filters, origin or order is refused. Each page reads the current stored facts, so a
/// root whose facts change between two reads can move across the token. Cost, token
/// and tool sorts use one numbered count across all pages while it is kept, else the latest.
#[utoipa::path(
    get,
    path = "/api/v0/sessions",
    tag = "sessions",
    params(
        RangeParams,
        SessionFilterParams,
        SessionOrderParams,
        ("first_prompts" = Option<bool>, Query, description = "Whether to read the untitled sessions' `first_prompt`: true when absent. A caller that shows no session's name sends false, which leaves each null and reads no message text."),
        PageParams,
    ),
    responses(
        (status = 200, description = "A page of sessions", body = SessionPage),
        (status = 410, description = "The count was deleted during the read. Repeat the request.", body = Problem, content_type = "application/problem+json"),
        (status = 400, description = "A parameter doesn't parse, or the `page_token` was returned for another request", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_sessions(
    State(app): State<Arc<App>>,
    caller: Caller,
    query: SessionListQuery,
) -> Result<axum::response::Response, Problem> {
    let (page, read) = session_page(&app, caller, query).await?;
    crate::metrics::counted::json(&app, read, page).await
}

pub(crate) async fn session_page(
    app: &Arc<App>,
    caller: Caller,
    query: SessionListQuery,
) -> Result<(SessionPage, Option<crate::counter::UsageRead>), Problem> {
    let SessionListQuery {
        range,
        filters,
        order,
        first_prompts,
        after,
        size,
    } = query;
    let tenant = app.reader_tenant(caller).await?;
    let origin = filters.origin;
    let root_filter = filters.root_filter();
    let first_page = RootPage::first(
        range,
        origin,
        root_filter.clone(),
        order.into(),
        clock(),
        size.fetch(),
    );
    // A continuation reads its first page's range and clock, so a caller whose relative range
    // slides between pages still pages through one list.
    let page = match after.clone() {
        Some(cursor) => first_page
            .continued(cursor, tenant)
            .map_err(|_| refused_page_token())?,
        None => first_page,
    };
    let clickhouse = &app.stores.clickhouse;
    let facet_query = sessions::root_facets(page.range, page.origin, &root_filter);
    let (
        (
            PageRows {
                rows: roots,
                next_page_token,
            },
            usage,
        ),
        facet_rows,
    ) = tokio::try_join!(ranked::roots(app, tenant, &page, after, size), async {
        clickhouse
            .fetch(&facet_query)
            .await
            .map_err(Problem::internal)
    })?;
    let (session_count, facets) = list_facets(sessions::count_facets(&facet_rows, &root_filter));
    let root_ids: Vec<SessionId> = roots.iter().map(|root| root.id).collect();
    // The prompts are read beside the trees, so a page takes as long as the slower of the two.
    let (trees, prompts) = tokio::try_join!(
        async {
            if root_ids.is_empty() {
                return Ok(Trees::default());
            }
            Trees::read(app, ReaderPool::Shared, tenant, |tenant| {
                sessions::stored_sessions(tenant, &root_ids)
            })
            .await
        },
        async {
            if !first_prompts {
                return Ok(BTreeMap::new());
            }
            let ids: Vec<String> = root_ids.iter().map(ToString::to_string).collect();
            let titles = roots.iter().map(|root| root.title.as_deref());
            let names = ids.iter().map(String::as_str).zip(titles);
            first_prompt_lines(app, caller, ReaderPool::Shared, names).await
        }
    )?;
    let items = root_ids
        .iter()
        .filter_map(|&root| {
            let mut session = trees.summary(root, page.as_of)?;
            session.first_prompt = prompts.get(&session.id).cloned();
            let mut item = SessionListItem {
                session,
                tree: trees.rollup(root),
                tree_cost_usd: None,
                own_cost_usd: None,
            };
            if let Some((totals, _)) = &usage {
                return Some(totals.fill(root, &mut item).map(|()| item));
            }
            Some(Ok(item))
        })
        .collect::<Result<_, Problem>>()?;
    Ok((
        SessionPage {
            table: usage.as_ref().map(|(_, read)| read.number.to_string()),
            as_of: page.as_of,
            items,
            next_page_token,
            session_count,
            facets,
        },
        usage.map(|(_, read)| read),
    ))
}

fn list_facets(counts: sessions::RootFacets) -> (u64, SessionFacets) {
    let sessions::RootFacets {
        session_count,
        harness,
        status,
        model,
        cwd,
        project,
    } = counts;
    let facet_counts =
        |counts: Vec<sessions::FacetCount>| counts.into_iter().map(FacetCount::from).collect();
    let facets = SessionFacets {
        harness: facet_counts(harness),
        status: facet_counts(status),
        model: facet_counts(model),
        cwd: facet_counts(cwd),
        project: facet_counts(project),
    };
    (session_count, facets)
}

/// The most untitled sessions one read finds the first prompts of, a list's largest page.
const UNTITLED_MAX: usize = PageLimit::MAX as usize;

/// The line of the first prompt a person typed into each of `sessions` that has no title, by its
/// id, in one read on a turn of `pool`; none without one, without stored content, or for a caller
/// who may not read message text. `sessions` are ids with their titles, and past the first 1,000
/// untitled ones the rest go without, so the read's parameters fit in ClickHouse's limits.
///
/// Only the web app's own routes call it. The text is a person's message, so it's never stored
/// outside the content tables nor answered by an MCP tool that lists sessions.
pub(crate) async fn first_prompt_lines<'a>(
    app: &App,
    caller: Caller,
    pool: ReaderPool,
    sessions: impl Iterator<Item = (&'a str, Option<&'a str>)>,
) -> Result<BTreeMap<String, String>, Problem> {
    let untitled: Vec<SessionId> = sessions
        .filter(|(_, title)| title.is_none_or(|title| title.trim().is_empty()))
        .map(|(id, _)| id.parse())
        .take(UNTITLED_MAX)
        .collect::<Result<_, _>>()
        .map_err(Problem::internal)?;
    if untitled.is_empty() || caller.require_content_permission().is_err() {
        return Ok(BTreeMap::new());
    }
    let tenant = app.content_reader_tenant(caller).await?;
    let prompts = app
        .stores
        .clickhouse
        .fetch_in(pool, &sessions::first_prompts(tenant, &untitled))
        .await
        .map_err(Problem::internal)?;
    Ok(prompts
        .iter()
        .filter_map(|prompt| Some((prompt.session_id.to_string(), prompt.line()?)))
        .collect())
}

/// The stored sessions of some trees: their shape, and each one's stored row and replay mark.
#[derive(Default)]
struct Trees {
    shape: SessionTrees,
    stored: BTreeMap<SessionId, StoredSessionRow>,
    replays: BTreeMap<SessionId, SessionReplay>,
}

impl Trees {
    /// Reads the trees of `tenant`'s stored sessions that `trees` builds the read of for `tenant`,
    /// whole trees of at most a page, on a turn of `pool`.
    async fn read(
        app: &App,
        pool: ReaderPool,
        tenant: TenantId,
        trees: impl FnOnce(TenantId) -> CompiledQuery<StoredSessionRow>,
    ) -> Result<Self, Problem> {
        let stored = app
            .stores
            .clickhouse
            .fetch_in(pool, &trees(tenant))
            .await
            .map_err(Problem::internal)?;
        let marked: Vec<(SessionId, HarnessKind)> = stored
            .iter()
            .map(|row| (row.id, row.harness.clone()))
            .collect();
        let replays = app
            .stores
            .postgres
            .read_session_replays(tenant, &marked)
            .await
            .map_err(Problem::internal)?;
        Ok(Self {
            shape: SessionTrees::from_stored(&stored),
            stored: stored.into_iter().map(|row| (row.id, row)).collect(),
            replays: replays
                .into_iter()
                .map(|(id, replay)| (id, SessionReplay::new(replay, tenant)))
                .collect(),
        })
    }

    /// `session`'s summary; none when it has no stored row.
    fn summary(&self, session: SessionId, as_of: DateTime<Utc>) -> Option<SessionSummary> {
        Some(summary(
            self.stored.get(&session)?,
            self.replays.get(&session),
            as_of,
        ))
    }

    /// What `session`'s subtree adds up to.
    fn rollup(&self, session: SessionId) -> TreeRollup {
        self.shape.rollup(session, &self.stored).into()
    }
}

/// A session's summary from its stored row and replay mark.
#[expect(
    clippy::too_many_lines,
    reason = "one line per field of each row and of the summary they fill"
)]
fn summary(
    stored: &StoredSessionRow,
    replay: Option<&SessionReplay>,
    as_of: DateTime<Utc>,
) -> SessionSummary {
    let StoredSessionRow {
        id,
        harness,
        harness_version,
        entrypoint,
        cwd,
        git_branch,
        codex_git_commit,
        git_repository_url,
        project,
        parent_session_id,
        root_session_id,
        relation,
        spawned_by_tool_call_id,
        is_background,
        start,
        end,
        end_status,
        end_reason,
        title,
        orchestrator,
        orchestrator_thread_title,
        orchestrator_worktree,
        orchestrator_branch,
        turn_count,
        harness_turn_count,
        tool_call_count,
        failed_tool_call_count,
        denied_tool_call_count,
        error_count,
        retryable_error_count,
        wait_count,
        wait_ms,
        compaction_count,
        hook_run_count,
        cost_reported_nano_usd,
        account_emails,
        last_activity_at,
        artifacts,
        settled_at,
        llm_call_count,
        input_uncached,
        cache_read,
        cache_write_5m,
        cache_write_1h,
        cache_write_unspecified,
        output,
        included_nano_usd,
        overflow_nano_usd,
        metered_nano_usd,
        unknown_nano_usd,
        unpriced_line_count,
        models,
        accounts,
        installs,
        install_host_names,
        person_ids,
        context_peak_tokens,
        context_window_tokens,
    } = stored;
    SessionSummary {
        id: id.to_string(),
        harness: harness.to_string(),
        harness_version: harness_version.clone(),
        entrypoint: entrypoint.clone(),
        title: title.clone(),
        first_prompt: None,
        cwd: cwd.clone(),
        git_branch: git_branch.clone(),
        codex_git_commit: codex_git_commit.clone(),
        git_repository_url: git_repository_url.clone(),
        project: project.clone(),
        start: *start,
        end: *end,
        status: end_status.map_or(StepStatus::Unknown, StepStatus::from),
        is_running: is_running(
            end_status.map_or(StepStatus::Unknown, StepStatus::from),
            *last_activity_at,
            as_of,
        ),
        end_reason: end_reason.clone(),
        last_activity_at: *last_activity_at,
        settled_at: *settled_at,
        parent_session_id: parent_session_id.map(|parent| parent.to_string()),
        root_session_id: root_session_id.to_string(),
        relation: relation.map(Relation::from),
        spawned_by_tool_call_id: spawned_by_tool_call_id.map(|id| id.to_string()),
        is_background: *is_background,
        orchestrator: orchestrator.as_ref().map(|id| Orchestrator {
            id: id.clone(),
            thread_title: orchestrator_thread_title.clone(),
            worktree: orchestrator_worktree.clone(),
            git_branch: orchestrator_branch.clone(),
        }),
        models: models
            .iter()
            .filter(|model| !model.is_empty())
            .cloned()
            .collect(),
        accounts: accounts.clone(),
        installs: installs.clone(),
        install_host_names: install_host_names.clone(),
        account_emails: account_emails.clone(),
        person_ids: person_ids.clone(),
        turn_count: *turn_count,
        harness_turn_count: *harness_turn_count,
        llm_call_count: *llm_call_count,
        tool_call_count: *tool_call_count,
        failed_tool_call_count: *failed_tool_call_count,
        denied_tool_call_count: *denied_tool_call_count,
        error_count: *error_count,
        retryable_error_count: *retryable_error_count,
        wait_count: *wait_count,
        wait_ms: *wait_ms,
        compaction_count: *compaction_count,
        hook_run_count: *hook_run_count,
        tokens: TokenCounts {
            input_uncached: *input_uncached,
            cache_read: *cache_read,
            cache_write_5m: *cache_write_5m,
            cache_write_1h: *cache_write_1h,
            cache_write_unspecified: *cache_write_unspecified,
            output: *output,
        },
        cost_estimated_nano_usd: CostByBillingKind {
            included: *included_nano_usd,
            overflow: *overflow_nano_usd,
            metered: *metered_nano_usd,
            unknown: *unknown_nano_usd,
        },
        unpriced_line_count: *unpriced_line_count,
        cost_reported_nano_usd: *cost_reported_nano_usd,
        context_peak_tokens: *context_peak_tokens,
        context_window_tokens: *context_window_tokens,
        artifacts: artifacts.iter().map(PublishedArtifact::from).collect(),
        replay: replay.cloned(),
    }
}

/// The root of the tree `session` of `tenant` belongs to by its stored row, and that tree; not
/// found when the session has no stored row.
async fn tree_of(
    app: &App,
    tenant: TenantId,
    session: SessionId,
) -> Result<(SessionId, Trees), Problem> {
    let trees = Trees::read(app, ReaderPool::Session, tenant, |tenant| {
        sessions::stored_tree(tenant, session)
    })
    .await?;
    let root = trees
        .stored
        .get(&session)
        .ok_or_else(|| Problem::new(ProblemKind::NotFound))?
        .root_session_id;
    Ok((root, trees))
}

/// Reads one session with its subtree's rollup, normalizer versions and billing facet, and the
/// tree it belongs to when asked.
#[utoipa::path(
    get,
    path = "/api/v0/sessions/{session_id}",
    tag = "sessions",
    params(("session_id" = String, Path, description = "The session: its `event_id`, 32 hex characters, its harness's own id, or the start of either"), SessionReadParams),
    responses(
        (status = 200, description = "The session", body = SessionDetail),
        (status = 400, description = "No session's id starts so, or more than one does", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No session has this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn get_session(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(SessionPath { session_id }): PathParams<SessionPath>,
    Params(SessionReadParams { include_tree }): Params<SessionReadParams>,
) -> Result<Json<SessionDetail>, Problem> {
    let session_id = session_id
        .find(&app, app.reader_tenant(caller).await?)
        .await?;
    let mut detail = session_detail(&app, caller, session_id, include_tree).await?;
    // Read the name at request time so a rename or purge needs no rewrite of the fork.
    let parent = detail.session.parent_session_id.as_deref();
    if include_tree
        && detail.session.relation == Some(Relation::Fork)
        && let Some(id) = parent
        && caller.require_content_permission().is_ok()
    {
        let tenant = app.content_reader_tenant(caller).await?;
        let id = id.parse().map_err(Problem::internal)?;
        if app.deletions.get(id).is_none() {
            detail.fork_parent = app
                .stores
                .clickhouse
                .fetch_in(ReaderPool::Session, &sessions::stored_title(tenant, id))
                .await
                .map_err(Problem::internal)?
                .into_iter()
                .next()
                .map(|row| ForkParent {
                    title: row.title,
                    first_prompt: None,
                });
        }
    }
    let nodes = detail.root_tree.iter().flat_map(|tree| &tree.nodes);
    let names = iter::once(&detail.session)
        .chain(nodes.map(|node| &node.session))
        // The read keeps no subagent's prompt, so a tree's many subagents don't widen it.
        .filter(|session| session.relation != Some(Relation::Subagent))
        .map(SessionSummary::named)
        .chain(parent.zip(detail.fork_parent.as_ref().map(|p| p.title.as_deref())));
    let prompts = first_prompt_lines(&app, caller, ReaderPool::Session, names).await?;
    if let Some((id, original)) = parent.zip(detail.fork_parent.as_mut()) {
        original.first_prompt = prompts.get(id).cloned();
    }
    let nodes = detail.root_tree.iter_mut().flat_map(|tree| &mut tree.nodes);
    for session in iter::once(&mut detail.session).chain(nodes.map(|node| &mut node.session)) {
        session.first_prompt = prompts.get(&session.id).cloned();
    }
    Ok(Json(detail))
}

/// Reads one session, and its tree when `include_tree`, with no message text, so no first
/// prompts.
pub(crate) async fn session_detail(
    app: &App,
    caller: Caller,
    session_id: SessionId,
    include_tree: bool,
) -> Result<SessionDetail, Problem> {
    let tenant = app.reader_tenant(caller).await?;
    let clickhouse = &app.stores.clickhouse;
    let ((root, trees), versions, billing) = tokio::try_join!(
        tree_of(app, tenant, session_id),
        async {
            clickhouse
                .fetch_in(
                    ReaderPool::Session,
                    &sessions::normalizer_versions(tenant, session_id),
                )
                .await
                .map_err(Problem::internal)
        },
        async {
            clickhouse
                .fetch_in(
                    ReaderPool::Session,
                    &sessions::session_billing(tenant, session_id),
                )
                .await
                .map_err(Problem::internal)
        },
    )?;
    let as_of = clock();
    let session = trees
        .summary(session_id, as_of)
        .ok_or_else(|| Problem::new(ProblemKind::NotFound))?;
    Ok(SessionDetail {
        session,
        tree: trees.rollup(session_id),
        root_tree: include_tree.then(|| root_tree(root, &trees, as_of)),
        fork_parent: None,
        normalizer_versions: versions
            .into_iter()
            .map(|row| NormalizerVersion {
                stream: row.stream,
                version: row.normalizer_version,
            })
            .collect(),
        billing: billing.into_iter().next().map(|row| Billing {
            provider: row.provider,
            auth_mode: row.auth_mode,
            claude_code_fast_mode_state: row.claude_code_fast_mode_state,
            claude_code_fast_mode_disabled_reason: row.claude_code_fast_mode_disabled_reason,
        }),
    })
}

/// The tree `root` roots among `trees`, each node with its rollups, as of `as_of`.
fn root_tree(root: SessionId, trees: &Trees, as_of: DateTime<Utc>) -> SessionTree {
    let nodes = trees
        .shape
        .subtree(root)
        .into_iter()
        .filter_map(|id| {
            Some(TreeNode {
                session: trees.summary(id, as_of)?,
                tree: trees.rollup(id),
                tree_parent_session_id: trees.shape.parent(id).map(|parent| parent.to_string()),
            })
        })
        .collect();
    SessionTree {
        root_session_id: root.to_string(),
        nodes,
    }
}

/// Finds messages written in a range that hold every word searched for, on the content text
/// index, newest first.
#[utoipa::path(
    get,
    path = "/api/v0/search",
    tag = "sessions",
    params(SearchParams, RangeParams, PageParams),
    responses(
        (status = 200, description = "A page of hits", body = SearchPage),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn search(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(SearchParams { q }): Params<SearchParams>,
    ListRange(range): ListRange,
    Params(page): Params<PageParams>,
) -> Result<Json<SearchPage>, Problem> {
    if q.trim().is_empty() {
        return Err(invalid("`q` must hold a word to find".to_owned()));
    }
    let PageParams {
        page_token: after_token,
        limit,
    } = page;
    let after = after_token.as_deref().map(parse_page_token).transpose()?;
    let size = PageSize::new(limit);
    let hits = find_messages(&app, caller, range, &q, None, after, size.fetch()).await?;
    let PageRows {
        rows: items,
        next_page_token,
    } = size.rows(hits, |hit| {
        let id = hit.message_id.parse().ok()?;
        page_token(Cursor { at: hit.ts, id })
    });
    Ok(Json(SearchPage {
        items,
        next_page_token,
    }))
}

/// At most `limit` of the messages written in `range` that hold every word of `words`, the newest
/// first, after `after`; only `session`'s when given.
pub(crate) async fn find_messages(
    app: &App,
    caller: Caller,
    range: TimeRange,
    words: &str,
    session: Option<SessionId>,
    after: Option<Cursor>,
    limit: u32,
) -> Result<Vec<SearchHit>, Problem> {
    app.content_reader_tenant(caller).await?;
    let query = sessions::search_messages(range, words, session, after, limit);
    let hits = app
        .stores
        .clickhouse
        .fetch(&query)
        .await
        .map_err(Problem::internal)?;
    Ok(hits
        .into_iter()
        .map(|hit| {
            let HitRow {
                session_id,
                message_id,
                ts,
                role,
                is_injected,
                snippet,
            } = hit;
            SearchHit {
                session_id: session_id.to_string(),
                message_id: message_id.to_string(),
                ts,
                role: role.map(MessageRole::from),
                is_injected,
                snippet,
            }
        })
        .collect())
}

/// Lists a session's steps as the server last stored them.
///
/// The server stores a session's steps within a minute of its first model call or its end, within
/// two of its last row, and at least every 5 minutes while rows keep arriving (by default), so a
/// running session's newest steps can be missing, and a session shows none until its first store.
/// Model/tool slow tags use their canonical UTC day's preceding seven days and at least 20
/// timed calls: per model across the tenant's harnesses, or per harness and native tool name.
/// Stored steps, model-call facts and each day's slow thresholds, which the server stores again 5
/// minutes after the calls that change them and at least every 30 minutes while calls keep
/// arriving (the defaults of `slow_thresholds_idle_seconds` and
/// `slow_thresholds_wait_max_seconds`), advance independently, so a tag can remain unavailable or
/// compare against a threshold not yet stored again.
#[utoipa::path(
    get,
    path = "/api/v0/sessions/{session_id}/timeline",
    tag = "sessions",
    params(("session_id" = String, Path, description = "The session: its `event_id`, 32 hex characters, its harness's own id, or the start of either"), PageParams),
    responses(
        (status = 200, description = "A page of steps", body = TimelinePage),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No session has this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn timeline(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(SessionPath { session_id }): PathParams<SessionPath>,
    Params(page): Params<PageParams>,
) -> Result<Json<TimelinePage>, Problem> {
    let PageParams {
        page_token: after_token,
        limit,
    } = page;
    let after = after_token.as_deref().map(parse_page_token).transpose()?;
    let size = PageSize::new(limit);
    let tenant = app.reader_tenant(caller).await?;
    let session_id = session_id.find(&app, tenant).await?;
    let clickhouse = &app.stores.clickhouse;
    // The steps and the calls' prices are two queries: pricing reads a dozen tables of its own.
    let found_query = sessions::session_exists(tenant, session_id);
    let steps_query = sessions::step_page(tenant, session_id, after, size.fetch());
    let costs_query = sessions::call_costs(tenant, session_id);
    // The stored thresholds make the session's every tag cheap, so it needs no page to start.
    let tags_query = sessions::slow_tags(tenant, session_id);
    let (sessions_found, steps, costs, tags) = tokio::try_join!(
        clickhouse.fetch_in(ReaderPool::Session, &found_query),
        clickhouse.fetch_in(ReaderPool::Session, &steps_query),
        clickhouse.fetch_in(ReaderPool::Session, &costs_query),
        clickhouse.fetch_in(ReaderPool::Session, &tags_query),
    )
    .map_err(Problem::internal)?;
    if sessions_found.is_empty() {
        return Err(Problem::new(ProblemKind::NotFound));
    }
    let PageRows {
        rows: steps,
        next_page_token,
    } = size.rows(steps, |step| {
        page_token(Cursor {
            at: step.start,
            id: step.id,
        })
    });
    let mut costs: BTreeMap<EventId, CallCostRow> =
        costs.into_iter().map(|row| (row.id, row)).collect();
    let mut tags: BTreeMap<_, _> = tags.into_iter().map(|tag| (tag.id, tag)).collect();
    let mut items = Vec::with_capacity(steps.len());
    for step in steps {
        let cost = costs.remove(&step.id);
        let tag = tags.remove(&step.id);
        items.push(timeline_step(step, cost, tag));
    }
    Ok(Json(TimelinePage {
        items,
        next_page_token,
    }))
}

/// A timeline step from its row and, for a model call, its priced lines summed.
#[expect(
    clippy::too_many_lines,
    reason = "one arm per step kind, one line per field of each"
)]
fn timeline_step(
    step: StepRow,
    cost: Option<CallCostRow>,
    slow: Option<sessions::SlowTagRow>,
) -> TimelineStep {
    let StepRow {
        id,
        ts: _,
        turn_id,
        parent_id,
        start,
        end,
        status,
        facts,
    } = step;
    let detail = match facts {
        StepFacts::Turn {
            started_by,
            codex_ttft_ms,
            requested_model,
            reported_input_tokens,
            reported_output_tokens,
        } => StepDetail::Turn {
            started_by: started_by.map(TurnStarter::from),
            codex_ttft_ms,
            requested_model,
            reported_input_tokens,
            reported_output_tokens,
        },
        StepFacts::LlmCall {
            requested_model,
            served_model,
            cost_reported_nano_usd,
            ttft_ms,
            stop_reason,
            failed_attempt_count,
        } => {
            let CallCostRow {
                id: _,
                input_uncached,
                cache_read,
                cache_write_5m,
                cache_write_1h,
                cache_write_unspecified,
                output,
                included_nano_usd,
                overflow_nano_usd,
                metered_nano_usd,
                unknown_nano_usd,
                unpriced_line_count,
                duration_ms,
                speed,
                service_tier,
            } = cost.unwrap_or_else(|| CallCostRow::unpriced(id));
            StepDetail::LlmCall {
                requested_model,
                served_model,
                tokens: TokenCounts {
                    input_uncached,
                    cache_read,
                    cache_write_5m,
                    cache_write_1h,
                    cache_write_unspecified,
                    output,
                },
                cost_estimated_nano_usd: CostByBillingKind {
                    included: included_nano_usd,
                    overflow: overflow_nano_usd,
                    metered: metered_nano_usd,
                    unknown: unknown_nano_usd,
                },
                unpriced_line_count,
                duration_ms,
                cost_reported_nano_usd,
                ttft_ms,
                stop_reason,
                service_tier: service_tier.map(|tier| tier.to_string()),
                speed: speed.map(PriceSpeed::from),
                failed_attempt_count,
            }
        }
        StepFacts::ToolCall {
            name,
            tool_kind,
            category,
            server,
            permission_decision,
            decision_source,
            exit_code,
            result_size_bytes,
            spawned_session_id,
            codex_has_run,
            shell_stages,
        } => StepDetail::ToolCall {
            name,
            tool_kind: tool_kind.into(),
            category: category.map(ToolCategory::from),
            server,
            permission_decision: permission_decision.map(|decision| decision.to_string()),
            decision_source: decision_source.map(|source| source.to_string()),
            exit_code,
            result_size_bytes,
            spawned_session_id: spawned_session_id.map(|session| session.to_string()),
            codex_has_run,
            shell_stages: shell_stages
                .into_iter()
                .map(|stage| ShellStage {
                    program: stage.program,
                    subcommand: stage.subcommand,
                })
                .collect(),
        },
        StepFacts::Wait {
            wait_kind,
            permission_decision,
            decision_source,
        } => StepDetail::Wait {
            wait_kind: wait_kind.into(),
            permission_decision: permission_decision.map(|decision| decision.to_string()),
            decision_source: decision_source.map(|source| source.to_string()),
        },
        StepFacts::HookRun {
            event,
            command,
            exit_code,
        } => StepDetail::HookRun {
            event: event.to_string(),
            command,
            exit_code,
        },
        StepFacts::Compaction {
            trigger,
            tokens_before,
            tokens_after,
            is_tokens_after_estimated,
        } => StepDetail::Compaction {
            trigger: trigger.map(CompactionTrigger::from),
            tokens_before,
            tokens_after,
            is_tokens_after_estimated,
        },
    };
    TimelineStep {
        id: id.to_string(),
        turn_id: turn_id.map(|turn| turn.to_string()),
        parent_id: parent_id.map(|parent| parent.to_string()),
        start,
        end,
        status: status.into(),
        slow: slow.map(SlowTag::from),
        detail,
    }
}

/// Lists a session's messages with their content.
#[utoipa::path(
    get,
    path = "/api/v0/sessions/{session_id}/messages",
    tag = "sessions",
    params(("session_id" = String, Path, description = "The session: its `event_id`, 32 hex characters, its harness's own id, or the start of either"), PageParams),
    responses(
        (status = 200, description = "A page of messages", body = MessagePage),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No session has this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn messages(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(SessionPath { session_id }): PathParams<SessionPath>,
    Params(page): Params<PageParams>,
) -> Result<Json<MessagePage>, Problem> {
    let tenant = app.content_reader_tenant(caller).await?;
    let PageParams { page_token, limit } = page;
    let after = page_token
        .as_deref()
        .map(|token| {
            token
                .parse::<ThreadCursor>()
                .map_err(|_| refused_page_token())
        })
        .transpose()?;
    let size = PageSize::new(limit);
    let session_id = session_id.find(&app, tenant).await?;
    let page = sessions::TranscriptPage {
        tenant,
        session: session_id,
        after,
        skip: 0,
        limit: size.fetch(),
    };
    let PageRows {
        rows: items,
        next_page_token,
    } = size.rows(read_messages(&app, &page).await?, |last| {
        Some(last.position.clone())
    });
    Ok(Json(MessagePage {
        items,
        next_page_token,
    }))
}

/// The messages of `page`, whose tenant's content the caller may read; not found when no session
/// has its id.
pub(crate) async fn read_messages(
    app: &App,
    page: &sessions::TranscriptPage,
) -> Result<Vec<Message>, Problem> {
    let &sessions::TranscriptPage {
        tenant, session, ..
    } = page;
    let clickhouse = &app.stores.clickhouse;
    let found_query = sessions::session_exists(tenant, session);
    let messages_query = page.messages();
    let results_query = page.results();
    let tool_calls_query = sessions::tool_call_ids(tenant, session);
    // A block names the result row that holds its content; the messages' raw records pick the
    // same rows, so the results read with the page, not after its blocks name them.
    let (sessions_found, rows, results, tool_calls) = tokio::try_join!(
        clickhouse.fetch_in(ReaderPool::Session, &found_query),
        clickhouse.fetch_in(ReaderPool::Session, &messages_query),
        clickhouse.fetch_in(ReaderPool::Session, &results_query),
        clickhouse.fetch_in(ReaderPool::Session, &tool_calls_query),
    )
    .map_err(Problem::internal)?;
    if sessions_found.is_empty() {
        return Err(Problem::new(ProblemKind::NotFound));
    }
    let tools = sessions::PageTools::new(tool_calls, results);
    Ok(rows.into_iter().map(|row| message(row, &tools)).collect())
}

/// The one session `text` names: by its id or the start of it, as scry or its harness writes the
/// id. Refused, listing the candidates, when several match.
pub(crate) async fn find_session(
    app: &App,
    caller: Caller,
    text: &str,
) -> Result<SessionId, Problem> {
    /// How many sessions a refusal lists.
    const LISTED_MAX: u32 = 5;
    let text = text.trim();
    // A whole id needs no search, and names a session whose facts aren't stored yet too.
    if let Ok(session) = text.parse() {
        return Ok(session);
    }
    let tenant = app.reader_tenant(caller).await?;
    let found = app
        .stores
        .clickhouse
        .fetch_in(
            ReaderPool::Session,
            &sessions::named_sessions(tenant, text, LISTED_MAX),
        )
        .await
        .map_err(Problem::internal)?;
    match found.as_slice() {
        [] => Err(Problem::detailed(
            ProblemKind::NotFound,
            format!("no session's id starts with `{text}`"),
        )),
        [session] => Ok(session.id),
        several => {
            let ids: Vec<String> = several.iter().map(|row| row.id.to_string()).collect();
            Err(invalid(format!(
                "`{text}` is the start of more than one session's id, such as {}; give more of it",
                ids.join(", ")
            )))
        }
    }
}

/// The secrets masked out of a content row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct RevealedSecrets {
    /// Each secret, at the index its `[secret:<rule>:<index>]` placeholder in the row's content
    /// names, as the transcript's blocks read it; empty when the content masks none or no such
    /// row is stored.
    pub(crate) secrets: Vec<String>,
}

/// The content row a reveal reads the secrets of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SecretSource {
    /// A message's content: its text, thinking and tool inputs, and the results it holds itself.
    Message,
    /// A tool call's stored arguments, under its own event id.
    ToolInput,
    /// A tool call's stored result, which a stored result block names by its `row_id`.
    ToolResult,
    /// A Claude Code request record's stored message, system prompt or tools, by its `part_id`.
    RequestPart,
    /// A Claude Code request's other body fields, by its `attempt_id`.
    RequestSettings,
}

/// The path of a reveal.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct SecretsPath {
    /// The row's session.
    pub(crate) session_id: SessionRef,
    /// What kind of row it is.
    pub(crate) source: SecretSource,
    /// The message's, the tool call's, the request part's or the request attempt's `event_id`.
    pub(crate) id: EventId,
}

/// The revision of a shown content row, which a reveal of its secrets sends and must still find,
/// so it never serves the secrets of a row a replay rewrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ContentRevision {
    /// The row's normalizer version: in a reveal's query, the one a message content's
    /// `revision`, a stored tool result's `revision`, a stored tool content's `source.revision`,
    /// or a request item's, shape's or settings' `revision` names.
    normalizer_version: u32,
    /// The row's content hash as a decimal `UInt64`, which JavaScript keeps whole: in a reveal's
    /// query, the one that same revision names.
    content_hash: String,
}

impl From<scry_query::PickedRevision> for ContentRevision {
    fn from(revision: scry_query::PickedRevision) -> Self {
        Self {
            normalizer_version: revision.normalizer_version,
            content_hash: revision.content_hash.to_string(),
        }
    }
}

impl TryFrom<ContentRevision> for scry_query::PickedRevision {
    type Error = std::num::ParseIntError;

    fn try_from(revision: ContentRevision) -> Result<Self, Self::Error> {
        Ok(Self {
            normalizer_version: revision.normalizer_version,
            content_hash: revision.content_hash.parse()?,
        })
    }
}

/// Reveals the secrets masked out of a message, stored tool arguments, a stored tool result or a
/// Claude Code request record: the one read that returns them, which no cache may keep.
#[utoipa::path(
    get,
    path = "/api/v0/sessions/{session_id}/secrets/{source}/{id}",
    tag = "sessions",
    params(
        ContentRevision,
        ("session_id" = String, Path, description = "The session: its `event_id`, 32 hex characters, its harness's own id, or the start of either"),
        ("source" = SecretSource, Path, description = "Whether `id` names a message, stored tool arguments, a stored tool result, a request record's stored part or a request's other body fields"),
        ("id" = String, Path, description = "The message's, the tool call's, the request part's or the request attempt's `event_id`, 32 hex characters"),
    ),
    responses(
        (status = 200, description = "The row's masked secrets", body = RevealedSecrets,
            headers(("Cache-Control" = String, description = "`no-store`"))),
        (status = 409, description = "The row of this revision is no longer the one shown, or no row is stored; refresh the masked content", body = Problem, content_type = "application/problem+json"),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No session has this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn reveal_secrets(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(revision): Params<ContentRevision>,
    PathParams(SecretsPath {
        session_id,
        source,
        id,
    }): PathParams<SecretsPath>,
) -> Result<([(HeaderName, &'static str); 1], Json<RevealedSecrets>), Problem> {
    let tenant = app.content_reader_tenant(caller).await?;
    let expected = scry_query::PickedRevision::try_from(revision)
        .map_err(|_| Problem::new(ProblemKind::InvalidRequest))?;
    let session_id = session_id.find(&app, tenant).await?;
    let clickhouse = &app.stores.clickhouse;
    let found_query = sessions::session_exists(tenant, session_id);
    let row = match source {
        SecretSource::Message => SecretsRow::Message(id),
        SecretSource::ToolInput => SecretsRow::ToolInput(id),
        SecretSource::ToolResult => SecretsRow::ToolResult(id),
        SecretSource::RequestPart => SecretsRow::RequestPart(id),
        SecretSource::RequestSettings => SecretsRow::RequestSettings(id),
    };
    let (sessions_found, secrets) = tokio::try_join!(
        async {
            clickhouse
                .fetch(&found_query)
                .await
                .map_err(Problem::internal)
        },
        async {
            clickhouse
                .read_content_secrets(tenant, session_id, row, expected)
                .await
                .map_err(Problem::internal)
        },
    )?;
    if sessions_found.is_empty() {
        return Err(Problem::new(ProblemKind::NotFound));
    }
    let secrets = secrets.ok_or_else(|| Problem::new(ProblemKind::Conflict))?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(RevealedSecrets { secrets }),
    ))
}

/// A transcript message from its row, its tool blocks joined to their calls and results in
/// `tools`.
fn message(row: MessageRow, tools: &sessions::PageTools) -> Message {
    let &MessageRow {
        id,
        turn_id,
        parent_id,
        ts,
        role,
        is_sidechain,
        is_injected,
        is_api_error,
        llm_call_id,
        // Read into `position`.
        thread_offset: _,
        // Read into `content`.
        harness: _,
        blocks: _,
        normalizer_version: _,
        content_hash: _,
        withheld_by: _,
        withheld_length: _,
    } = &row;
    let position = row.cursor().to_string();
    let content = sessions::MessageContent::new(row, tools).into();
    Message {
        id: id.to_string(),
        turn_id: turn_id.map(|turn| turn.to_string()),
        parent_id: parent_id.map(|parent| parent.to_string()),
        ts,
        role: role.into(),
        is_sidechain,
        is_injected,
        is_api_error,
        llm_call_id: llm_call_id.map(|call| call.to_string()),
        content,
        position,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_reveal_requires_both_revision_fields_and_keeps_every_hash_bit() {
        let params = serde_json::to_value(ContentRevision::into_params(|| None))
            .expect("serialize reveal parameters");
        for param in params.as_array().expect("parameter list") {
            assert_eq!(param["in"], "query");
            assert_eq!(param["required"], true);
        }
        let parse = |query: &str| {
            let uri = format!("/?{query}").parse().expect("a URI");
            Query::<ContentRevision>::try_from_uri(&uri)
                .map_err(|_| ())
                .and_then(|Query(revision)| {
                    scry_query::PickedRevision::try_from(revision).map_err(|_| ())
                })
        };
        for query in [
            "",
            "normalizer_version=2",
            "content_hash=1",
            "normalizer_version=2&content_hash=invalid",
        ] {
            assert!(parse(query).is_err(), "{query}");
        }
        assert_eq!(
            parse(&format!("normalizer_version=2&content_hash={}", u64::MAX)),
            Ok(scry_query::PickedRevision {
                normalizer_version: 2,
                content_hash: u64::MAX
            })
        );
    }

    #[test]
    fn message_content_serializes_to_the_wire_form_the_web_parses() {
        let tool_result = |content| sessions::ContentBlock::ToolResult {
            tool_call_id: None,
            content,
            is_error: false,
        };
        // The message's revision and its stored result's differ, as do the two results' rows, so
        // the fixture shows which revision travels with which row.
        let contents = [
            sessions::MessageContent::Blocks {
                blocks: vec![
                    tool_result(sessions::ToolResultContent::Inline("a".to_owned())),
                    tool_result(sessions::ToolResultContent::Stored {
                        row_id: EventId::from_bytes([7; 16]),
                        text: "b".to_owned(),
                        revision: scry_query::PickedRevision {
                            normalizer_version: 3,
                            content_hash: 9_007_199_254_740_993,
                        },
                    }),
                    tool_result(sessions::ToolResultContent::Unstored {
                        row_id: EventId::from_bytes([8; 16]),
                    }),
                ],
                revision: scry_query::PickedRevision {
                    normalizer_version: 2,
                    content_hash: u64::MAX,
                },
            },
            sessions::MessageContent::Unstored,
            sessions::MessageContent::Withheld {
                harness: HarnessKind::Codex,
                setting: "log_user_prompt".to_owned(),
                length: None,
            },
        ];
        let wire: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/message-content.json"))
                .expect("the fixture is JSON");
        assert_eq!(
            serde_json::to_value(contents.map(MessageContent::from)).expect("serialize content"),
            wire
        );
    }

    fn pairs(query: &[(&str, &str)]) -> Vec<(String, String)> {
        query
            .iter()
            .map(|&(key, value)| (key.to_owned(), value.to_owned()))
            .collect()
    }

    #[test]
    fn the_list_reads_exactly_its_documented_keys() {
        let route = <__path_list_sessions as utoipa::Path>::operation();
        let parameters = serde_json::to_value(route.parameters).expect("serializes");
        let documented: Vec<&str> = parameters
            .as_array()
            .expect("the route documents its parameters")
            .iter()
            .filter_map(|param| param["name"].as_str())
            .collect();
        assert_eq!(documented, ListParam::ALL.map(ListParam::as_str));
    }

    #[test]
    fn the_list_documents_the_choice_sets_it_accepts() {
        let params = serde_json::to_value(
            [
                SessionFilterParams::into_params(|| None),
                SessionOrderParams::into_params(|| None),
            ]
            .concat(),
        )
        .expect("serialize parameter schemas");
        for (name, expected) in [
            ("origin", vec!["person", "background", "all"]),
            (
                "sort",
                vec![
                    "status", "title", "harness", "model", "project", "started", "duration",
                    "turns", "tools", "tokens", "cost", "errors",
                ],
            ),
            ("direction", vec!["asc", "desc"]),
        ] {
            let param = params
                .as_array()
                .expect("parameter list")
                .iter()
                .find(|param| param["name"] == name)
                .expect("documented parameter");
            assert_eq!(param["schema"]["enum"], serde_json::json!(expected));
            for value in expected {
                assert!(
                    SessionListQuery::parse(pairs(&[
                        ("from", "2026-11-01T00:00:00Z"),
                        ("to", "2026-11-02T00:00:00Z"),
                        (name, value),
                    ]))
                    .is_ok()
                );
            }
            assert!(
                SessionListQuery::parse(pairs(&[
                    ("from", "2026-11-01T00:00:00Z"),
                    ("to", "2026-11-02T00:00:00Z"),
                    (name, "unsupported"),
                ]))
                .is_err()
            );
        }
    }

    #[test]
    fn the_list_query_repeats_only_its_filters_and_refuses_any_other_key() {
        use HarnessFilter::{ClaudeCode, Codex, GrokBuild};

        let range = [
            ("from", "2026-11-01T00:00:00Z"),
            ("to", "2026-11-02T00:00:00+01:00"),
        ];
        let cursor = RootCursor {
            position: Cursor {
                at: DateTime::from_timestamp_nanos(1),
                id: format!("{:032x}", 7).parse().expect("32 hex digits"),
            },
            range: TimeRange::new(
                DateTime::from_timestamp_nanos(0),
                DateTime::from_timestamp_nanos(3),
            )
            .expect("a range"),
            as_of: DateTime::from_timestamp_nanos(2),
            is_running: false,
            key: sessions::RootSortKey::Started,
            request_digest: 7,
        };
        let token = root_page_token(&cursor).expect("serializes");
        let query = SessionListQuery::parse(pairs(
            &[
                range.as_slice(),
                &[
                    ("harness", "codex"),
                    ("harness", "claude-code"),
                    ("harness", "grok-build"),
                    ("status", "unknown"),
                    ("model", "gpt-5"),
                    ("cwd", "/work/a"),
                    ("cwd", "/work/b"),
                    ("origin", "background"),
                    ("first_prompts", "false"),
                    ("limit", "2"),
                    ("page_token", &token),
                ],
            ]
            .concat(),
        ))
        .expect("parses");
        assert_eq!(
            query,
            SessionListQuery {
                // A continuation reads its token's range, not the request's valid one.
                range: cursor.range,
                filters: SessionFilterParams {
                    harness: vec![Codex, ClaudeCode, GrokBuild],
                    status: vec![StepStatus::Unknown],
                    model: vec!["gpt-5".to_owned()],
                    cwd: vec!["/work/a".to_owned(), "/work/b".to_owned()],
                    tool: None,
                    origin: Origin::Background,
                    ..SessionFilterParams::default()
                },
                order: SessionOrderParams::default(),
                first_prompts: false,
                after: Some(cursor),
                size: PageSize(2),
            }
        );
        assert_eq!(query.filters.origin, Origin::Background);
        assert_eq!(
            query.filters.root_filter().harnesses,
            [
                HarnessKind::Codex,
                HarnessKind::ClaudeCode,
                HarnessKind::GrokBuild
            ]
        );

        // The default origin keeps person-started sessions, with chronological unpinned order.
        let plain = SessionListQuery::parse(pairs(&range)).expect("parses");
        assert_eq!(
            (plain.filters.origin, plain.after, plain.size),
            (Origin::Person, None, PageSize(DEFAULT_PAGE_LIMIT))
        );

        // Each refusal names the key at fault.
        let refusal = |query: &[(&str, &str)]| {
            let problem = SessionListQuery::parse(pairs(query)).expect_err("refused");
            serde_json::to_value(problem).expect("serializes")["detail"]
                .as_str()
                .map_or_default(str::to_owned)
        };
        let refused = [
            (vec![("statuses", "error")], "statuses"),
            (vec![("tool", "other:Bash")], "tool"),
            (vec![("tool", "builtin:")], "tool"),
            (
                vec![("tool", "builtin:Bash"), ("tool", "builtin:Read")],
                "tool",
            ),
            (vec![("origin", "person"), ("origin", "all")], "origin"),
            (vec![("limit", "2"), ("limit", "3")], "limit"),
            (vec![("limit", "0")], "limit"),
            (vec![("page_token", "7")], "page_token"),
            (vec![("status", "running")], "status"),
            (vec![("from", "2026-11-01T00:00:00Z")], "from"),
        ];
        for (extra, key) in refused {
            let detail = refusal(&[range.as_slice(), &extra].concat());
            assert!(detail.contains(&format!("`{key}`")), "{extra:?}: {detail}");
        }
        assert!(refusal(&range[..1]).contains("`to`"));
    }

    #[test]
    fn a_page_token_round_trips_and_a_foreign_one_is_refused() {
        let cursor = Cursor {
            at: "2026-11-01T01:02:03.000000004Z".parse().expect("a time"),
            id: format!("{:032x}", 7).parse().expect("32 hex digits"),
        };
        let token = page_token(cursor).expect("in range");
        assert_eq!(parse_page_token(&token).expect("parses"), cursor);
        for foreign in ["", "7", "x.y", "1.abc"] {
            assert!(parse_page_token(foreign).is_err(), "{foreign}");
        }
    }

    #[test]
    fn metadata_list_controls_are_parsed_once_and_keep_literal_search() {
        let base = [
            ("from", "2026-11-01T00:00:00Z"),
            ("to", "2026-11-02T00:00:00Z"),
        ];
        let query = SessionListQuery::parse(pairs(
            &[
                base.as_slice(),
                &[
                    ("origin", "all"),
                    ("sort", "cost"),
                    ("direction", "asc"),
                    ("running_first", "true"),
                    ("basis", "plan_value"),
                    ("search", "  %_ [x].  "),
                    ("project", "example.com/Org/Repo"),
                    ("project", ""),
                ],
            ]
            .concat(),
        ))
        .expect("valid list controls");
        assert_eq!(query.filters.origin, Origin::All);
        assert_eq!(
            RootOrder::from(query.order),
            RootOrder {
                sort: RootSort::Cost,
                direction: SortDirection::Asc,
                running_first: true,
                cost_basis: scry_query::SpendBasis::PlanValue,
            }
        );
        assert_eq!(query.filters.search.as_deref(), Some("%_ [x]."));
        assert_eq!(query.filters.project, ["example.com/org/repo", ""]);
        let empty =
            SessionListQuery::parse(pairs(&[base.as_slice(), &[("search", " \t ")]].concat()))
                .expect("empty search is absent");
        assert_eq!(empty.filters.search, None);
        assert!(
            empty.first_prompts,
            "read unless the request says otherwise"
        );
        for extra in [
            vec![("origin", "bad")],
            vec![("first_prompts", "no")],
            vec![("first_prompts", "true"), ("first_prompts", "false")],
            vec![("sort", "reported_cost")],
            vec![("direction", "up")],
            vec![("running_first", "yes")],
            vec![("basis", "money")],
            vec![("basis", "spent"), ("basis", "total")],
            vec![("sort", "cost"), ("sort", "title")],
            vec![("search", "a"), ("search", "b")],
            vec![("direction", "asc"), ("direction", "desc")],
            vec![("running_first", "true"), ("running_first", "false")],
            vec![("background", "true")],
        ] {
            assert!(
                SessionListQuery::parse(pairs(&[base.as_slice(), &extra].concat())).is_err(),
                "{extra:?}"
            );
        }
    }

    #[test]
    fn root_list_tokens_preserve_typed_nulls_and_refuse_malformed_positions() {
        use sessions::RootSortKey;
        let keys = [
            RootSortKey::Status(scry_schema::StepStatus::Unknown),
            RootSortKey::Title(None),
            RootSortKey::Title(Some("%_ [x]. & title".to_owned())),
            RootSortKey::Harness(HarnessKind::Codex),
            RootSortKey::Model(None),
            RootSortKey::Project(Some("example.com/Org%2FRepo".to_owned())),
            RootSortKey::Started,
            RootSortKey::Duration(12),
            RootSortKey::Turns(2),
            RootSortKey::Tools(3),
            RootSortKey::Tokens(4),
            RootSortKey::Cost(None),
            RootSortKey::Cost(Some(0)),
            RootSortKey::Counted {
                sort: RootSort::Cost,
                table: 9,
                amount: Some(1_000_000_000_000_001),
            },
            RootSortKey::Errors(5),
        ];
        for key in keys {
            let sort = key.sort();
            let cursor = RootCursor {
                position: Cursor {
                    at: "2026-11-01T01:02:03.000000004Z".parse().expect("a time"),
                    id: format!("{:032x}", 7).parse().expect("32 hex digits"),
                },
                range: TimeRange::new(
                    "2026-11-01T00:00:00Z".parse().expect("a time"),
                    "2026-11-02T00:00:00Z".parse().expect("a time"),
                )
                .expect("a range"),
                as_of: "2026-11-01T01:10:00Z".parse().expect("a time"),
                is_running: true,
                key,
                request_digest: u64::MAX,
            };
            let token = root_page_token(&cursor).expect("serializes");
            assert_eq!(parse_root_page_token(&token).expect("parses"), cursor);
            let base = [
                ("from", "2026-11-01T00:00:00Z"),
                ("to", "2026-11-02T00:00:00Z"),
                ("sort", sort.as_str()),
                ("running_first", "true"),
                ("page_token", &token),
            ];
            assert!(SessionListQuery::parse(pairs(&base)).is_ok());
            let mut malformed = serde_json::to_value(&cursor).expect("JSON cursor");
            malformed["position"]["id"] = serde_json::json!("abc");
            assert!(parse_root_page_token(&malformed.to_string()).is_err());
            malformed = serde_json::to_value(&cursor).expect("JSON cursor");
            malformed["key"] = serde_json::json!({ "duration": null });
            assert!(parse_root_page_token(&malformed.to_string()).is_err());
            malformed = serde_json::to_value(&cursor).expect("JSON cursor");
            malformed["range"]["end"] = malformed["range"]["start"].clone();
            assert!(
                parse_root_page_token(&malformed.to_string()).is_err(),
                "an empty range"
            );
        }
        for foreign in [
            "",
            "1.00000000000000000000000000000007",
            "{}",
            "{\"key\":{\"cost\":false}}",
        ] {
            assert!(parse_root_page_token(foreign).is_err());
        }
    }

    #[test]
    fn running_requires_unknown_status_and_recent_recorded_activity() {
        let now: DateTime<Utc> = "2026-11-01T01:10:00Z".parse().expect("a time");
        let boundary = now - chrono::Duration::minutes(6);
        assert!(!is_running(StepStatus::Unknown, None, now));
        assert!(!is_running(StepStatus::Unknown, Some(boundary), now));
        assert!(is_running(
            StepStatus::Unknown,
            Some(boundary + chrono::Duration::nanoseconds(1)),
            now
        ));
        assert!(is_running(
            StepStatus::Unknown,
            Some(now + chrono::Duration::minutes(1)),
            now
        ));
        for status in [
            StepStatus::Ok,
            StepStatus::Error,
            StepStatus::Cancelled,
            StepStatus::Denied,
        ] {
            assert!(!is_running(status, Some(now), now));
        }
    }

    #[test]
    fn a_list_page_token_isnt_a_transcript_page_token() {
        let last = ThreadCursor {
            offset: 1,
            at: "2026-11-01T01:02:03.000000004Z".parse().expect("a time"),
            id: EventId::from_bytes([7; 16]),
        };
        let list_token = page_token(Cursor {
            at: last.at,
            id: last.id,
        })
        .expect("in range");
        assert!(list_token.parse::<ThreadCursor>().is_err(), "{list_token}");
    }

    #[test]
    fn only_a_page_with_a_row_past_it_hands_on_a_token() {
        let page = |rows: Vec<u32>| {
            let PageRows {
                rows,
                next_page_token,
            } = PageSize(2).rows(rows, |last| Some(last.to_string()));
            (rows, next_page_token)
        };
        // Each case: the rows fetched for a page of two, then the page and its token.
        let cases = [
            (vec![1, 2, 3], (vec![1, 2], Some("2".to_owned()))),
            (vec![1, 2], (vec![1, 2], None)),
            (vec![1], (vec![1], None)),
            (vec![], (vec![], None)),
        ];
        for (fetched, expected) in cases {
            assert_eq!(page(fetched.clone()), expected, "{fetched:?}");
        }
        assert_eq!(PageSize(2).fetch(), 3);
    }

    #[test]
    fn a_timeline_keeps_unknown_slow_tags_distinct_from_a_known_zero_threshold() {
        let step = StepRow {
            id: format!("{:032x}", 7).parse().expect("32 hex digits"),
            ts: DateTime::UNIX_EPOCH,
            turn_id: None,
            parent_id: None,
            start: DateTime::UNIX_EPOCH,
            end: None,
            status: scry_schema::StepStatus::Unknown,
            facts: StepFacts::LlmCall {
                requested_model: None,
                served_model: None,
                cost_reported_nano_usd: None,
                ttft_ms: None,
                stop_reason: None,
                failed_attempt_count: 0,
            },
        };
        let unknown = serde_json::to_value(timeline_step(step.clone(), None, None))
            .expect("the timeline serializes");
        assert_eq!(unknown.get("slow"), Some(&serde_json::Value::Null));
        assert_eq!(
            unknown["detail"].get("duration_ms"),
            Some(&serde_json::Value::Null)
        );
        let tag = sessions::SlowTagRow {
            id: step.id,
            day: DateTime::UNIX_EPOCH.date_naive(),
            threshold_ms: 0.0,
            samples: 20,
            is_slow: 0,
        };
        let mut call = CallCostRow::unpriced(step.id);
        call.duration_ms = Some(0);
        let known = serde_json::to_value(timeline_step(step, Some(call), Some(tag)))
            .expect("the timeline serializes");
        assert_eq!(known["detail"]["duration_ms"], 0);
        assert_eq!(
            known.get("slow"),
            Some(&serde_json::json!({
                "day": "1970-01-01", "threshold_ms": 0.0, "samples": 20, "is_slow": false
            }))
        );
    }

    #[test]
    fn a_call_the_pricing_read_missed_counts_unpriced_not_free() {
        let step = StepRow {
            id: format!("{:032x}", 7).parse().expect("32 hex digits"),
            ts: DateTime::UNIX_EPOCH,
            turn_id: None,
            parent_id: None,
            start: DateTime::UNIX_EPOCH,
            end: None,
            status: scry_schema::StepStatus::Unknown,
            facts: StepFacts::LlmCall {
                requested_model: None,
                served_model: None,
                cost_reported_nano_usd: None,
                ttft_ms: None,
                stop_reason: None,
                failed_attempt_count: 0,
            },
        };
        let StepDetail::LlmCall {
            unpriced_line_count,
            ..
        } = timeline_step(step, None, None).detail
        else {
            panic!("a model call's detail");
        };
        assert_eq!(unpriced_line_count, 1);
    }

    #[test]
    fn a_tool_its_harness_does_not_declare_has_a_null_category_and_a_declared_other_reads_other() {
        let category_sent = |category| {
            let step = StepRow {
                id: format!("{:032x}", 8).parse().expect("32 hex digits"),
                ts: DateTime::UNIX_EPOCH,
                turn_id: None,
                parent_id: None,
                start: DateTime::UNIX_EPOCH,
                end: None,
                status: scry_schema::StepStatus::Ok,
                facts: StepFacts::ToolCall {
                    name: "Bash".to_owned(),
                    tool_kind: scry_schema::ToolKind::Builtin,
                    category,
                    server: None,
                    permission_decision: None,
                    decision_source: None,
                    exit_code: None,
                    result_size_bytes: None,
                    spawned_session_id: None,
                    codex_has_run: None,
                    shell_stages: Vec::new(),
                },
            };
            let detail = serde_json::to_value(timeline_step(step, None, None).detail)
                .expect("a step's detail serializes");
            detail.get("category").cloned()
        };
        assert_eq!(category_sent(None), Some(serde_json::Value::Null));
        assert_eq!(
            category_sent(Some(scry_schema::ToolCategory::Other)),
            Some(serde_json::json!("other"))
        );
    }

    #[test]
    fn an_artifact_carries_only_the_facts_of_its_kind() {
        let published = |artifact: scry_schema::Artifact| {
            serde_json::to_value(PublishedArtifact {
                artifact: Artifact::new(artifact, scry_schema::ArtifactRole::Opened),
                url: "https://example.com/a".to_owned(),
                title: None,
                first_seen_at: DateTime::UNIX_EPOCH,
                last_seen_at: DateTime::UNIX_EPOCH,
            })
            .expect("serializes")
        };
        let seen = "1970-01-01T00:00:00Z";
        assert_eq!(
            published(scry_schema::Artifact::PullRequest {
                repository: "acme/notes".into(),
                number: 7,
            }),
            serde_json::json!({
                "kind": "pull_request", "repository": "acme/notes", "number": 7,
                "role": "opened", "url": "https://example.com/a", "title": null,
                "first_seen_at": seen, "last_seen_at": seen,
            })
        );
        assert_eq!(
            published(scry_schema::Artifact::Frame),
            serde_json::json!({
                "kind": "frame", "url": "https://example.com/a", "title": null,
                "first_seen_at": seen, "last_seen_at": seen,
            })
        );
    }

    /// The session routes through the router, on the test stores (`just test-int scry-server`).
    pub(crate) mod stored {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use std::fmt::Write as _;
        use std::time::Duration;

        use chrono::TimeDelta;
        use scry_query::Statement;
        use scry_schema::STORED_RESULT;
        use scry_store::test_util::{
            DedicatedDatabase, content_revision, random, site_tenant, store_call_lines_on,
            store_session_batch_on, store_slow_thresholds_on,
        };
        use serde_json::{Value, json};
        use tower::ServiceExt as _;
        use uuid::Uuid;

        use super::*;
        use crate::api::usage_cost::seed_prices;
        use crate::fixtures::session_changes;
        use crate::link::LinkConsumer;
        use crate::live::{LiveEvent, SessionPart};
        use crate::repeat::Progress;
        use crate::scan::Scan;
        use crate::stored_tests::{
            app, app_reading, blocks, client_on, fresh, raw_client, send,
            settle_sessions_queued_by, store_session_facts_on,
        };
        use scry_connector_scry::Scry;
        use scry_store::CursorPass;
        use tokio::sync::broadcast;

        /// Sends `GET uri` to the router, and returns the status and the body as JSON.
        async fn get(app: &Arc<App>, uri: &str) -> (StatusCode, Value) {
            let (status, _, body) = get_with_headers(app, uri).await;
            (status, body)
        }

        /// [`get`], with the response's headers.
        async fn get_with_headers(
            app: &Arc<App>,
            uri: &str,
        ) -> (StatusCode, axum::http::HeaderMap, Value) {
            let response = crate::router(Arc::clone(app))
                .oneshot(
                    Request::get(uri)
                        .body(Body::empty())
                        .expect("a valid request"),
                )
                .await
                .expect("the router is infallible");
            let status = response.status();
            let headers = response.headers().clone();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("reads the body");
            (
                status,
                headers,
                serde_json::from_slice(&body).unwrap_or(Value::Null),
            )
        }

        /// Reveals each message of the messages page `page` of session `session`, and each stored
        /// result it shows, by the revision the page names, which must be its row's; returns the
        /// page's items without those revisions, and the secrets each reveal served, in page
        /// order, each message's before its stored results'.
        async fn reveals_by_its_revisions(
            app: &Arc<App>,
            session: &str,
            page: &Value,
        ) -> (Value, Vec<Value>) {
            let mut revealed = Vec::new();
            let mut items = page["items"].clone();
            for item in items.as_array_mut().expect("items") {
                let id = item["id"].as_str().expect("an id").to_owned();
                let content = item["content"].as_object_mut().expect("content");
                let revision = content.remove("revision").expect("a revision");
                let mut reveals = vec![("message", id, revision)];
                for block in content["blocks"].as_array_mut().expect("blocks") {
                    if block["type"] != "tool_result" {
                        continue;
                    }
                    let result = block["content"]
                        .as_object_mut()
                        .expect("a result's content");
                    if result["kind"] != "stored" {
                        continue;
                    }
                    let revision = result.remove("revision").expect("a result revision");
                    let row = result["row_id"].as_str().expect("a result row");
                    reveals.push(("tool_result", row.to_owned(), revision));
                }
                for (source, id, revision) in reveals {
                    let uri = format!(
                        "/api/v0/sessions/{session}/secrets/{source}/{id}?{}",
                        reveal_query(&revision)
                    );
                    let (status, body) = get(app, &uri).await;
                    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
                    revealed.push(body["secrets"].clone());
                }
            }
            (items, revealed)
        }

        /// The query a reveal sends for `revision`, a served `ContentRevision`.
        fn reveal_query(revision: &Value) -> String {
            format!(
                "normalizer_version={}&content_hash={}",
                revision["normalizer_version"],
                revision["content_hash"].as_str().expect("a decimal hash")
            )
        }

        /// The [`reveal_query`] of the stored revision of the site tenant's content row `row` of
        /// session `session`, read from ClickHouse.
        async fn fetch_reveal_query(app: &App, session: &str, row: SecretsRow) -> String {
            let session = session.parse().expect("a session id");
            let revision = content_revision(&app.stores.clickhouse, session, row).await;
            reveal_query(&json!(ContentRevision::from(revision)))
        }

        async fn run(sql: &str) {
            run_on(&raw_client(), sql).await;
        }

        async fn run_on(client: &clickhouse::Client, sql: &str) {
            client
                .query(sql)
                .execute()
                .await
                .unwrap_or_else(|err| panic!("{sql}: {err}"));
        }

        /// Reloads the price dictionaries of `app`'s database, so a read sees what was just
        /// written.
        async fn reload_prices(app: &App) {
            app.stores
                .clickhouse
                .reload_price_dictionaries()
                .await
                .expect("reloads the price dictionaries");
        }

        /// Runs `sql`, a write to `tenant`'s settings, on `app`'s Postgres.
        async fn write_setting(app: &App, tenant: TenantId, sql: String) {
            app.stores
                .postgres
                .execute(tenant, &Statement::new(sql, vec![]))
                .await
                .expect("writes a setting");
        }

        /// Prices `model` for `tenant` per million tokens: $3 input and $15 output at the base
        /// tier, $6 and $22.50 at the long one.
        async fn insert_tiered_prices(app: &App, tenant: TenantId, model: &str) {
            write_setting(
                app,
                tenant,
                format!(
                    "INSERT INTO prices (model, bucket, prompt_tier, nano_usd_per_mtok, origin) \
                     VALUES ('{model}', 'input_uncached', 'base', 3000000000, 'user'), \
                     ('{model}', 'output', 'base', 15000000000, 'user'), \
                     ('{model}', 'input_uncached', 'long', 6000000000, 'user'), \
                     ('{model}', 'output', 'long', 22500000000, 'user')"
                ),
            )
            .await;
        }

        /// A new session of `tenant`'s whose one call, of `model`, took `input_uncached` uncached
        /// input tokens and 100 output tokens; returns the session's id.
        async fn insert_one_call_session(
            client: &clickhouse::Client,
            tenant: TenantId,
            model: &str,
            input_uncached: u64,
        ) -> String {
            let session = new_id();
            run_on(
                client,
                &format!(
                    "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
                     ('{tenant}', unhex('{session}'), '2100-01-01 00:00:00', \
                        'claude-code.transcript', 'claude-code')"
                ),
            )
            .await;
            run_on(
                client,
                &format!(
                    "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                        served_model, input_uncached, output) VALUES \
                     ('{tenant}', unhex('{}'), '2100-01-01 00:00:01', 'claude-code.transcript', \
                        unhex('{session}'), '{model}', {input_uncached}, 100)",
                    new_id()
                ),
            )
            .await;
            session
        }

        /// The `position` of the message `id` at `offset` and `at`: its place in thread order.
        fn position_of(offset: u64, at: DateTime<Utc>, id: &str) -> String {
            let id = id.parse().expect("32 hex digits");
            ThreadCursor { offset, at, id }.to_string()
        }

        /// A session id no other test uses, as 32 hex digits.
        pub(crate) fn new_id() -> String {
            format!("{:032x}", random())
        }

        /// One tree, another root and a background run, in the site tenant on a day of their own
        /// after 2100, so every session starts more than a day past the server's clock.
        pub(crate) struct Fixture {
            pub(crate) day: DateTime<Utc>,
            pub(crate) root: String,
            pub(crate) child: String,
            pub(crate) grandchild: String,
            pub(crate) orphan: String,
            pub(crate) other_root: String,
            pub(crate) background: String,
        }

        impl Fixture {
            /// The list's range: the fixture's day.
            pub(crate) fn range(&self) -> String {
                let end = self.day + TimeDelta::days(1);
                format!(
                    "from={}&to={}",
                    self.day.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                )
            }
        }

        /// Seeds the catalog's prices and the fixture: root `root` holds two calls, a metered
        /// one of `claude-sonnet-4-5` (50,000 input and 1,000 output tokens, 165,000,000
        /// nano-dollars) and a larger one of a model with no price or window; `child` sits below
        /// it, failed, with a metered call (10,000 input tokens, 30,000,000 nano-dollars) whose
        /// harness reported 12,345 nano-dollars; `grandchild` sits below `child`; `orphan` names
        /// a parent with no row; `background` is a Codex conversation known only from its OTel
        /// billing facet, with one call of a model with no price.
        #[expect(
            clippy::too_many_lines,
            reason = "one fixture row per table the list, the tree and the detail read"
        )]
        pub(crate) async fn seed(app: &Arc<App>) -> Fixture {
            seed_prices(&app.stores, site_tenant())
                .await
                .expect("seeds");
            reload_prices(app).await;
            let days = i64::try_from(random() % 36_000).expect("fits");
            let day = DateTime::from_timestamp(4_102_444_800, 0).expect("2100-01-01")
                + TimeDelta::days(days);
            let fixture = Fixture {
                day,
                root: new_id(),
                child: new_id(),
                grandchild: new_id(),
                orphan: new_id(),
                other_root: new_id(),
                background: new_id(),
            };
            let tenant = site_tenant();
            let at = |minutes: i64| {
                (day + TimeDelta::minutes(minutes))
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            };
            let id = |hex: &str| format!("unhex('{hex}')");
            let Fixture {
                root,
                child,
                grandchild,
                orphan,
                other_root,
                background,
                ..
            } = &fixture;
            let sessions = [
                (root, 60, "claude-code.transcript", None),
                (child, 65, "claude-code.transcript", Some(root)),
                (grandchild, 70, "claude-code.transcript", Some(child)),
                (orphan, 80, "claude-code.transcript", Some(&new_id())),
                (other_root, 120, "codex.rollout", None),
            ];
            for (session, minutes, stream, parent) in sessions {
                let harness = stream.split('.').next().expect("a harness prefix");
                let (parent, named_root) = parent
                    .map_or(("NULL".to_owned(), "NULL".to_owned()), |parent| {
                        (id(parent), id(root))
                    });
                run(&format!(
                    "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, \
                     parent_session_id, root_session_id) VALUES \
                     ('{tenant}', {}, '{}', '{stream}', '{harness}', {parent}, {named_root})",
                    id(session),
                    at(minutes)
                ))
                .await;
            }
            // A Codex conversation no rollout holds is known only from its OTel billing facet; its
            // call, an OTel facet too, keeps it listed, as a conversation quit before its first
            // prompt isn't.
            run(&format!(
                "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream) VALUES \
                 ('{tenant}', {}, '{}', 'codex.otel')",
                id(background),
                at(180)
            ))
            .await;
            run(&format!(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                 requested_model) VALUES \
                 ('{tenant}', {}, '{at}', 'codex.otel', {}, 'unpriced-z')",
                id(&new_id()),
                id(background),
                at = at(181)
            ))
            .await;
            // The child fails after its call at 67: an end with activity after it isn't one.
            run(&format!(
                "INSERT INTO core_session_end (tenant_id, event_id, ts, stream, raw_ref, \
                 session_id, end_time, status) VALUES ('{tenant}', {}, '{end}', \
                 'claude-code.transcript', ('raw_otel_logs', 1, 0), {}, '{end}', 'error')",
                id(&new_id()),
                id(child),
                end = at(68)
            ))
            .await;
            let child_call = new_id();
            run(&format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                 start_time, status, requested_model, served_model, input_uncached, output) VALUES \
                 ('{tenant}', {}, '{first}', 'claude-code.transcript', {}, '{first}', 'ok', \
                  'anthropic.claude-sonnet-4-5', 'claude-sonnet-4-5', 50000, 1000), \
                 ('{tenant}', {}, '{second}', 'claude-code.transcript', {}, '{second}', 'ok', \
                  'unpriced-z', 'unpriced-z', 100000, 0), \
                 ('{tenant}', {}, '{child_at}', 'claude-code.transcript', {}, '{child_at}', 'ok', \
                  'anthropic.claude-sonnet-4-5', 'claude-sonnet-4-5', 10000, 0)",
                id(&new_id()),
                id(root),
                id(&new_id()),
                id(root),
                id(&child_call),
                id(child),
                first = at(61),
                second = at(62),
                child_at = at(67)
            ))
            .await;
            run(&format!(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                 cost_reported_nano_usd) VALUES \
                 ('{tenant}', {}, '{}', 'claude-code.otel', {}, 12345)",
                id(&child_call),
                at(67),
                id(child)
            ))
            .await;
            let seeded = [root, child, grandchild, orphan, other_root, background]
                .map(|session| session.parse().expect("a session id"));
            store_call_lines_on(&raw_client(), tenant, &seeded).await;
            store_session_facts_on(
                &app.stores,
                tenant,
                &[root, child, grandchild, orphan, other_root, background].map(String::as_str),
            )
            .await;
            for session in seeded {
                store_session_batch_on(
                    &raw_client(),
                    tenant,
                    session,
                    (
                        scry_query::SESSION_STEPS_CONSUMER,
                        scry_query::SESSION_STEPS_VERSION,
                    ),
                    &scry_query::session_steps_insert_sql(scry_query::SESSIONS_PARAM_SQL),
                )
                .await;
            }
            fixture
        }

        // The route reads a call's one current parent first, then the content of the call and
        // of that parent, which comes back as the call's context; the parent has none of its own.
        #[tokio::test]
        #[ignore = "needs the services"]
        async fn tool_content_returns_a_calls_linked_parent_as_its_context() {
            let app = app(site_tenant()).await;
            let tenant = site_tenant();
            let (session, child, parent) = (new_id(), new_id(), new_id());
            run(&format!(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream) VALUES \
                 ('{tenant}', unhex('{session}'), '2100-01-01 01:00:00', 'codex.rollout')"
            ))
            .await;
            run(&format!(
                "INSERT INTO core_tool_call (tenant_id, event_id, session_id, ts, start_time, \
                   stream, name, kind, category) VALUES \
                 ('{tenant}', unhex('{child}'), unhex('{session}'), '2100-01-01 01:00:00', \
                   '2100-01-01 01:00:00', 'codex.rollout', 'exec_command', 'builtin', 'shell'), \
                 ('{tenant}', unhex('{parent}'), unhex('{session}'), '2100-01-01 01:00:00', \
                   '2100-01-01 01:00:00', 'codex.rollout', 'exec', 'builtin', 'other')"
            ))
            .await;
            run(&format!(
                "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
                   unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
                 ('{tenant}', 'test.tool_context', 1, unhex('{session}'), 1, 1, \
                   unhex('{session}'), 'batch', unhex('{session}'), NULL), \
                 ('{tenant}', 'test.tool_context', 1, unhex('{session}'), 1, 1, \
                   unhex('{session}'), 'parent_tool_call', unhex('{child}'), unhex('{parent}'))"
            ))
            .await;
            let content = async |call: &str| {
                get(
                    &app,
                    &format!("/api/v0/sessions/{session}/tools/{call}/content"),
                )
                .await
            };

            let (status, body) = content(&child).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["call"]["call_id"], json!(child));
            assert_eq!(body["parent_context"]["call_id"], json!(parent));
            let (status, body) = content(&parent).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["call"]["call_id"], json!(parent));
            assert_eq!(body["parent_context"], Value::Null);
        }

        /// `token` with every byte percent-encoded, as a query value.
        fn percent_encoded(token: &str) -> String {
            let mut encoded = String::with_capacity(token.len() * 3);
            for byte in token.bytes() {
                write!(encoded, "%{byte:02X}").expect("writing to a String cannot fail");
            }
            encoded
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_list_token_continues_its_first_pages_range_and_only_its_own_request() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let range = fixture.range();
            let (_, first) = get(&app, &format!("/api/v0/sessions?{range}&limit=1")).await;
            let encoded_token = percent_encoded(
                first["next_page_token"]
                    .as_str()
                    .expect("a full page has a token"),
            );
            let (status, second) = get(
                &app,
                &format!("/api/v0/sessions?{range}&limit=1&page_token={encoded_token}"),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{second}");
            assert_eq!(first["as_of"], second["as_of"]);

            // A continuation reads its first page's range and clock, whatever range it sends.
            let slid = |shift: TimeDelta| {
                let at = |instant: DateTime<Utc>| {
                    (instant + shift).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                };
                format!(
                    "from={}&to={}",
                    at(fixture.day),
                    at(fixture.day + TimeDelta::days(1))
                )
            };
            for shift in [TimeDelta::seconds(5), TimeDelta::days(1)] {
                let (status, continued) = get(
                    &app,
                    &format!(
                        "/api/v0/sessions?{}&limit=1&page_token={encoded_token}",
                        slid(shift)
                    ),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{continued}");
                assert_eq!(continued, second, "slid by {shift}");
            }

            // The token continues only its own tenant's request, filters, origin and order.
            for other in [
                format!("{range}&limit=1&origin=all"),
                format!("{range}&limit=1&model=other-model"),
                format!("{range}&limit=1&direction=asc"),
            ] {
                let (status, refusal) = get(
                    &app,
                    &format!("/api/v0/sessions?{other}&page_token={encoded_token}"),
                )
                .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{other}: {refusal}");
            }
            // The other tenant reads its own database, so the shared one's reader keeps its tenant.
            let database = DedicatedDatabase::new("foreign-list-token");
            let foreign = app_reading(
                (*database).clone(),
                TenantId::from_uuid(Uuid::from_u128(random())),
            )
            .await;
            let (status, refusal) = get(
                &foreign,
                &format!("/api/v0/sessions?{range}&limit=1&page_token={encoded_token}"),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "another tenant: {refusal}");
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn the_list_pages_roots_with_their_trees_rolled_up_each_billing_kind_apart() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let range = fixture.range();
            let (status, first) = get(&app, &format!("/api/v0/sessions?{range}&limit=1")).await;
            assert_eq!(status, StatusCode::OK, "{first}");
            assert_eq!(
                first["items"][0]["session"]["id"],
                json!(fixture.other_root)
            );
            assert_eq!(first["session_count"], json!(2));
            let token = first["next_page_token"]
                .as_str()
                .expect("a full page has a token");
            let encoded_token = percent_encoded(token);
            let (_, second) = get(
                &app,
                &format!("/api/v0/sessions?{range}&limit=1&page_token={encoded_token}"),
            )
            .await;
            let item = &second["items"][0];
            assert_eq!(first["as_of"], second["as_of"]);
            assert_eq!(item["session"]["id"], json!(fixture.root));
            // The last page is full, and no root follows it.
            assert_eq!(second["next_page_token"], Value::Null);

            // The root's own calls: one metered and priced, one with no price or window, the
            // larger, so the peak's window is unknown.
            let session = &item["session"];
            assert_eq!(
                session["cost_estimated_nano_usd"],
                json!({ "included": 0, "overflow": 0, "metered": 165_000_000, "unknown": 0 })
            );
            assert_eq!(session["llm_call_count"], json!(2));
            assert_eq!(session["unpriced_line_count"], json!(1));
            assert_eq!(session["context_peak_tokens"], json!(100_000));
            assert_eq!(session["context_window_tokens"], Value::Null);

            // Its tree: the child, the grandchild and the orphan, each kind summed apart.
            let tree = &item["tree"];
            assert_eq!(
                (
                    &tree["child_session_count"],
                    &tree["failed_child_session_count"],
                    &tree["cancelled_child_session_count"],
                    &tree["llm_call_count"],
                ),
                (&json!(3), &json!(1), &json!(0), &json!(3))
            );
            assert_eq!(
                tree["cost_estimated_nano_usd"],
                json!({ "included": 0, "overflow": 0, "metered": 195_000_000, "unknown": 0 })
            );
            // Only the child reports a cost, so the tree's is the child's and the root's is null.
            assert_eq!(
                (&session["cost_reported_nano_usd"], &tree["cost_reported"]),
                (
                    &Value::Null,
                    &json!({ "nano_usd": 12_345, "session_count": 1 })
                )
            );

            // Repeated filters keep any of their values; the background run lists apart.
            let (_, filtered) = get(
                &app,
                &format!(
                    "/api/v0/sessions?{range}&harness=codex&harness=claude-code&status=unknown"
                ),
            )
            .await;
            assert_eq!(filtered["session_count"], json!(2));
            let (_, background) =
                get(&app, &format!("/api/v0/sessions?{range}&origin=background")).await;
            assert_eq!(
                background["items"][0]["session"]["id"],
                json!(fixture.background)
            );
            assert_eq!(background["session_count"], json!(1));
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn captured_projects_agree_in_detail_list_search_and_facets_through_the_rust_reader()
        {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let tenant = site_tenant();
            for (session, remote) in [
                (
                    &fixture.root,
                    "https://user:password@EXAMPLE.com:443/Org%2FRepo.git/",
                ),
                (&fixture.other_root, "git@EXAMPLE.com:Org%2FRepo.git"),
            ] {
                raw_client().query(&format!(
                    "INSERT INTO core_session_fact SELECT * REPLACE (generation + 1 AS generation, \
                     toNullable({{remote:String}}) AS git_repository_url) \
                     FROM core_session_fact FINAL WHERE tenant_id = '{tenant}' \
                     AND session_id = unhex('{session}')"
                )).param("remote", remote).execute().await.expect("records a captured remote");
            }
            let (status, detail) = get(&app, &format!("/api/v0/sessions/{}", fixture.root)).await;
            assert_eq!(status, StatusCode::OK, "{detail}");
            assert_eq!(
                detail["session"]["project"],
                json!("example.com/org%2frepo")
            );
            let (status, list) = get(
                &app,
                &format!(
                    "/api/v0/sessions?{}&origin=all&project=example.com/Org%252FRepo\
                 &search=Org%252FRepo&sort=project&direction=asc&running_first=false",
                    fixture.range()
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{list}");
            assert_eq!(list["session_count"], json!(2));
            let items = list["items"].as_array().expect("list items");
            assert_eq!(items.len(), 2);
            for item in items {
                assert_eq!(item["session"]["project"], json!("example.com/org%2frepo"));
            }
            assert_eq!(
                list["facets"]["project"],
                json!([{
                    "value": "example.com/org%2frepo", "session_count": 2
                }])
            );
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_session_reads_its_header_facts_and_subtree_and_an_unknown_one_is_not_found() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let (status, child) = get(&app, &format!("/api/v0/sessions/{}", fixture.child)).await;
            assert_eq!(status, StatusCode::OK, "{child}");
            let session = &child["session"];
            assert_eq!(session["root_session_id"], json!(fixture.root));
            assert_eq!(session["status"], json!("error"));
            assert_eq!(session["cost_reported_nano_usd"], json!(12_345));
            assert_eq!(session["context_window_tokens"], json!(200_000));
            assert_eq!(child["tree"]["child_session_count"], json!(1));
            // The tree comes only when asked for.
            assert_eq!(child["root_tree"], Value::Null);
            let (status, _) = get(&app, &format!("/api/v0/sessions/{}", new_id())).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn every_session_path_takes_the_harness_own_id_and_the_start_of_one() {
            let app = app(site_tenant()).await;
            let tenant = site_tenant();
            let (first, second) = (new_id(), new_id());
            // Unlike any other test's, which share the site's tenant.
            let stem = &new_id()[..12];
            for (session, own_id) in [(&first, "-a1"), (&second, "-b2")] {
                run(&format!(
                    "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, native_id) \
                     VALUES ('{tenant}', unhex('{session}'), '2100-01-01 00:00:00', \
                     'codex.rollout', 'codex', 'own-{stem}{own_id}')"
                ))
                .await;
            }
            store_session_facts_on(&app.stores, tenant, &[&first, &second]).await;
            for (named, found) in [
                (format!("own-{stem}-a1"), &first),
                (format!("own-{stem}-a"), &first),
                (first[..20].to_owned(), &first),
                (format!("own-{stem}-b"), &second),
            ] {
                let (status, detail) = get(&app, &format!("/api/v0/sessions/{named}")).await;
                assert_eq!(status, StatusCode::OK, "{named}: {detail}");
                assert_eq!(detail["session"]["id"], json!(found), "{named}");
                for view in ["timeline", "messages", "turn-costs"] {
                    let uri = format!("/api/v0/sessions/{named}/{view}");
                    let (status, body) = get(&app, &uri).await;
                    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
                }
            }
            let (status, several) = get(&app, &format!("/api/v0/sessions/own-{stem}")).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            let detail = several["detail"].as_str().expect("a reason");
            assert!(
                detail.contains(&format!("own-{stem}-a1 ({first})"))
                    && detail.contains(&format!("own-{stem}-b2 ({second})")),
                "{detail}"
            );
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_sessions_first_screen_answers_while_every_shared_reader_turn_is_held() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            // Four reads hold the store's four shared turns for 3 s each.
            let held: Vec<_> = (0..4)
                .map(|_| {
                    let app = Arc::clone(&app);
                    tokio::spawn(async move {
                        let sleep =
                            CompiledQuery::<Value>::new("SELECT sleep(3) AS slept", Vec::new());
                        app.stores.clickhouse.fetch(&sleep).await
                    })
                })
                .collect();
            tokio::time::timeout(Duration::from_secs(3), async {
                while !app.stores.clickhouse.shared_readers_full() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("four shared reads started");
            for read in ["?include_tree=true", "/timeline", "/messages"] {
                let (status, body) =
                    get(&app, &format!("/api/v0/sessions/{}{read}", fixture.child)).await;
                assert_eq!(status, StatusCode::OK, "{read}: {body}");
            }
            assert!(
                held.iter().all(|read| !read.is_finished()),
                "the shared turns were held throughout"
            );
            for read in held {
                read.await.expect("joins").expect("sleeps");
            }
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn an_unknown_or_another_tenants_session_is_not_found_on_each_first_screen_read() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            // Another tenant's session, stored as the fixture's are: its row and its facts.
            let other_tenant = TenantId::from_uuid(Uuid::from_u128(random()));
            let foreign_session = new_id();
            run(&format!(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
                 ('{other_tenant}', unhex('{foreign_session}'), '{}', 'claude-code.transcript', \
                  'claude-code')",
                fixture.day.format("%Y-%m-%d %H:%M:%S"),
            ))
            .await;
            store_session_facts_on(&app.stores, other_tenant, &[foreign_session.as_str()]).await;
            let reads = ["?include_tree=true", "/timeline", "/messages"];
            for read in reads {
                let (status, body) =
                    get(&app, &format!("/api/v0/sessions/{}{read}", fixture.child)).await;
                assert_eq!(status, StatusCode::OK, "{read}: {body}");
            }
            for session in [new_id(), foreign_session] {
                for read in reads {
                    let (status, body) =
                        get(&app, &format!("/api/v0/sessions/{session}{read}")).await;
                    assert_eq!(status, StatusCode::NOT_FOUND, "{read}: {body}");
                }
            }
        }

        // Calls of two models that tie for a session's largest input give it the larger model's
        // window. The two sessions insert their calls in opposite orders, but the query's grouping,
        // not insert order, decides which tied group the window's `argMax` meets first, so the
        // test checks the result, not each order.
        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_tie_for_the_largest_input_reads_the_larger_window() {
            let app = app(site_tenant()).await;
            seed_prices(&app.stores, site_tenant())
                .await
                .expect("seeds");
            reload_prices(&app).await;
            let tenant = site_tenant();
            let days = i64::try_from(random() % 36_000).expect("fits");
            let day = DateTime::from_timestamp(4_102_444_800, 0).expect("2100-01-01")
                + TimeDelta::days(days);
            let at = |minutes: i64| {
                (day + TimeDelta::minutes(minutes))
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            };
            let id = |hex: &str| format!("unhex('{hex}')");
            let sessions = [new_id(), new_id()];
            let orders = [
                ["claude-sonnet-4-5", "claude-opus-5-5"],
                ["claude-opus-5-5", "claude-sonnet-4-5"],
            ];
            for (session, models) in sessions.iter().zip(orders) {
                run(&format!(
                    "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
                     ('{tenant}', {}, '{}', 'claude-code.transcript', 'claude-code')",
                    id(session),
                    at(0)
                ))
                .await;
                for (minutes, model) in (1..).zip(models) {
                    run(&format!(
                        "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                         start_time, status, requested_model, served_model, input_uncached, \
                         output) VALUES ('{tenant}', {}, '{at}', 'claude-code.transcript', {}, \
                         '{at}', 'ok', '{model}', '{model}', 60000, 0)",
                        id(&new_id()),
                        id(session),
                        at = at(minutes)
                    ))
                    .await;
                }
            }
            let seeded = sessions
                .each_ref()
                .map(|session| session.parse().expect("a session id"));
            store_call_lines_on(&raw_client(), tenant, &seeded).await;
            store_session_facts_on(
                &app.stores,
                tenant,
                &sessions.each_ref().map(String::as_str),
            )
            .await;
            for session in &sessions {
                let (status, detail) = get(&app, &format!("/api/v0/sessions/{session}")).await;
                assert_eq!(status, StatusCode::OK, "{detail}");
                assert_eq!(detail["session"]["context_peak_tokens"], json!(60_000));
                assert_eq!(detail["session"]["context_window_tokens"], json!(1_000_000));
            }
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_settle_tells_the_live_feed_each_session_it_stored_and_facts_name_its_tree() {
            let app = app(site_tenant()).await;
            let tenant = site_tenant();
            let (root, fork) = (new_id(), new_id());
            run(&format!(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, \
                    parent_session_id) VALUES \
                 ('{tenant}', unhex('{root}'), '2100-01-01 00:00:00', 'claude-code.transcript', \
                    'claude-code', NULL), \
                 ('{tenant}', unhex('{fork}'), '2100-01-01 00:01:00', 'claude-code.transcript', \
                    'claude-code', unhex('{root}'))"
            ))
            .await;
            run(&format!(
                "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
                    unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
                 ('{tenant}', 'test.root_session', 1, unhex('{fork}'), 1, 1, unhex('{fork}'), \
                    'batch', unhex('{fork}'), NULL), \
                 ('{tenant}', 'test.root_session', 1, unhex('{fork}'), 1, 1, unhex('{fork}'), \
                    'root_session', unhex('{fork}'), unhex('{root}'))"
            ))
            .await;
            let sessions: Vec<SessionId> = [&root, &fork]
                .map(|session| session.parse().expect("32 hex digits"))
                .into();
            let (live, mut events) = broadcast::channel(16);
            let mut told_by = async |consumer: LinkConsumer, passes: [CursorPass; 2]| {
                let consumer = Arc::new(consumer);
                let queued = [(sessions[0], passes[0]), (sessions[1], passes[1])];
                settle_sessions_queued_by(&app.stores, &consumer, tenant, &queued)
                    .await
                    .expect("settles");
                // The pass settles every due entry of the database, other tests' included.
                let mut changes: Vec<(String, SessionPart)> = session_changes(&mut events)
                    .into_iter()
                    .filter(|change| {
                        change.tenant_id == tenant && sessions.contains(&change.session_id)
                    })
                    .map(|change| (change.session_id.to_string(), change.part))
                    .collect();
                changes.sort_by(|a, b| a.0.cmp(&b.0));
                changes
            };
            let mut told =
                async |consumer: LinkConsumer| told_by(consumer, [CursorPass::Live; 2]).await;
            let expected = |part: SessionPart| {
                let mut expected = vec![(root.clone(), part.clone()), (fork.clone(), part)];
                expected.sort_by(|a, b| a.0.cmp(&b.0));
                expected
            };
            // The fork's root link names the root of its tree, which each page of the tree follows.
            assert_eq!(
                told(LinkConsumer::session_facts().with_live(&live)).await,
                expected(SessionPart::Facts {
                    tree_id: Some(root.parse().expect("32 hex digits"))
                })
            );
            assert_eq!(
                told(LinkConsumer::session_steps().with_live(&live)).await,
                expected(SessionPart::Steps)
            );
            assert_eq!(
                told(LinkConsumer::call_lines().with_live(&live)).await,
                expected(SessionPart::Costs)
            );
            // A consumer without the feed tells nothing.
            assert_eq!(told(LinkConsumer::session_facts()).await, []);
            // A session the backfill cursor queued names no tree, beside a live one that does.
            let root_id: SessionId = root.parse().expect("32 hex digits");
            let mut mixed = told_by(
                LinkConsumer::session_facts().with_live(&live),
                [CursorPass::Live, CursorPass::Backfill],
            )
            .await;
            mixed.sort_by(|a, b| a.0.cmp(&b.0));
            let mut expected_mixed = vec![
                (
                    root.clone(),
                    SessionPart::Facts {
                        tree_id: Some(root_id),
                    },
                ),
                (fork.clone(), SessionPart::Facts { tree_id: None }),
            ];
            expected_mixed.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(mixed, expected_mixed);
        }

        // A session's page and tree read its tree by the root its stored row names, so a root link
        // that lands after its facts were stored moves it once they are stored again, and it
        // never reads as missing meanwhile.
        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_session_reads_in_its_stored_tree_until_a_later_root_link_is_stored() {
            let app = app(site_tenant()).await;
            let tenant = site_tenant();
            let (root, fork) = (new_id(), new_id());
            run(&format!(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, \
                    parent_session_id) VALUES \
                 ('{tenant}', unhex('{root}'), '2100-01-01 00:00:00', 'claude-code.transcript', \
                    'claude-code', NULL), \
                 ('{tenant}', unhex('{fork}'), '2100-01-01 00:01:00', 'claude-code.transcript', \
                    'claude-code', unhex('{root}'))"
            ))
            .await;
            store_session_facts_on(&app.stores, tenant, &[&root, &fork]).await;
            run(&format!(
                "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, \
                    unit_version, unit_digest, kind, child_event_id, parent_event_id) VALUES \
                 ('{tenant}', 'test.root_session', 1, unhex('{fork}'), 1, 1, unhex('{fork}'), \
                    'batch', unhex('{fork}'), NULL), \
                 ('{tenant}', 'test.root_session', 1, unhex('{fork}'), 1, 1, unhex('{fork}'), \
                    'root_session', unhex('{fork}'), unhex('{root}'))"
            ))
            .await;
            let tree_of = |session: String| {
                let app = Arc::clone(&app);
                async move {
                    let (status, detail) = get(
                        &app,
                        &format!("/api/v0/sessions/{session}?include_tree=true"),
                    )
                    .await;
                    assert_eq!(status, StatusCode::OK, "{detail}");
                    let tree = &detail["root_tree"];
                    let nodes: Vec<Value> = tree["nodes"]
                        .as_array()
                        .expect("nodes")
                        .iter()
                        .map(|node| node["session"]["id"].clone())
                        .collect();
                    (
                        detail["session"]["root_session_id"].clone(),
                        tree["root_session_id"].clone(),
                        nodes,
                    )
                }
            };
            assert_eq!(
                tree_of(fork.clone()).await,
                (json!(fork), json!(fork), vec![json!(fork)]),
                "its stored tree until it is stored again"
            );

            store_session_facts_on(&app.stores, tenant, &[&fork]).await;
            assert_eq!(
                tree_of(fork.clone()).await,
                (json!(root), json!(root), vec![json!(root), json!(fork)]),
                "its root's tree once stored again"
            );
        }

        /// Stores, in `app`'s database, a session of two calls of `model`, one price key apart
        /// but for the buckets holding tokens: 1,000 uncached input and 100 output tokens, then
        /// 1,000 uncached input tokens and 10 one-hour cache writes, which no price below covers.
        async fn store_two_call_session(
            app: &App,
            client: &clickhouse::Client,
            model: &str,
        ) -> String {
            let (tenant, session) = (site_tenant(), new_id());
            run_on(
                client,
                &format!(
                    "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
                     ('{tenant}', unhex('{session}'), '2100-01-01 00:00:00', \
                        'claude-code.transcript', 'claude-code')"
                ),
            )
            .await;
            run_on(
                client,
                &format!(
                    "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                        served_model, input_uncached, cache_write_1h, output) VALUES \
                     ('{tenant}', unhex('{}'), '2100-01-01 00:00:01', 'claude-code.transcript', \
                        unhex('{session}'), '{model}', 1000, 0, 100), \
                     ('{tenant}', unhex('{}'), '2100-01-01 00:00:02', 'claude-code.transcript', \
                        unhex('{session}'), '{model}', 1000, 10, 0)",
                    new_id(),
                    new_id()
                ),
            )
            .await;
            store_call_lines_on(client, tenant, &[session.parse().expect("a session id")]).await;
            store_session_facts_on(&app.stores, tenant, &[&session]).await;
            session
        }

        /// The priced fields of a session's header, as the API gives them.
        #[derive(Debug, PartialEq)]
        struct PricedHeader {
            /// Its unpriced lines.
            unpriced_line_count: Value,
            /// Its `unknown` calls' cost.
            unknown_nano_usd: Value,
            /// When it was stored.
            settled_at: Value,
        }

        /// The priced fields of `session`'s header.
        async fn priced_header(app: &Arc<App>, session: &str) -> PricedHeader {
            let (status, body) = get(app, &format!("/api/v0/sessions/{session}")).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let session = &body["session"];
            PricedHeader {
                unpriced_line_count: session["unpriced_line_count"].clone(),
                unknown_nano_usd: session["cost_estimated_nano_usd"]["unknown"].clone(),
                settled_at: session["settled_at"].clone(),
            }
        }

        /// Adds a user price of `nano_usd_per_mtok` for `model`'s `bucket` through the API.
        async fn post_price(app: &Arc<App>, model: &str, bucket: &str, nano_usd_per_mtok: u64) {
            let body = format!(
                r#"{{"model":"{model}","bucket":"{bucket}","speed":"standard","service_tier":"","region":"","prompt_tier":"base","effective_from":null,"nano_usd_per_mtok":{nano_usd_per_mtok}}}"#
            );
            let (status, _, row) = send(app, "POST", "/api/v0/prices", Some(&body)).await;
            assert_eq!(status, StatusCode::CREATED, "{row}");
        }

        /// Runs the pending re-price pass, which an edit must have marked, and checks it tells
        /// open pages to read everything again.
        async fn reprice(app: &App) {
            let (live, mut events) = broadcast::channel(1);
            tokio::time::timeout(
                Duration::from_secs(30),
                app.pending_reprice.run(&app.stores, &live),
            )
            .await
            .expect("an edit marked a re-price")
            .expect("stores the sessions priced at an older catalog");
            assert_eq!(events.try_recv().ok(), Some(LiveEvent::Resync));
        }

        // A session's facts store its cost at the prices in force, so a price edit through the
        // API shows in its header once the re-price the edit marks has stored it again, and its
        // `settled_at` moves, which tells an open page to read it again. Its own database, so the
        // re-price stores no other test's sessions.
        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_price_edit_shows_in_a_sessions_header_once_its_session_is_repriced() {
            let database = DedicatedDatabase::new("price-edit");
            let app = app_reading((*database).clone(), site_tenant()).await;
            let model = "price-edit";
            let session = store_two_call_session(&app, &client_on(&database), model).await;
            let stored = priced_header(&app, &session).await;
            assert_eq!(
                (&stored.unpriced_line_count, &stored.unknown_nano_usd),
                (&json!(2), &json!(0)),
                "no price yet"
            );

            // $3 per million uncached input tokens and $15 per million output tokens.
            post_price(&app, model, "input_uncached", 3_000_000_000).await;
            post_price(&app, model, "output", 15_000_000_000).await;
            assert_eq!(
                priced_header(&app, &session).await,
                stored,
                "the stored cost until the re-price"
            );

            reprice(&app).await;
            let repriced = priced_header(&app, &session).await;
            assert_eq!(
                (repriced.unpriced_line_count, repriced.unknown_nano_usd),
                (json!(1), json!(1000 * 3000 + 100 * 15_000)),
                "the first line priced"
            );
            assert_ne!(repriced.settled_at, stored.settled_at, "stored again");
        }

        // A model alias added through the API prices a session's calls of the alias at its
        // model's prices once the re-price stores the session again.
        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_model_alias_edit_shows_in_a_sessions_header_once_its_session_is_repriced() {
            let database = DedicatedDatabase::new("alias-edit");
            let app = app_reading((*database).clone(), site_tenant()).await;
            let (alias, model) = ("alias-edit-alias", "alias-edit-model");
            post_price(&app, model, "input_uncached", 3_000_000_000).await;
            post_price(&app, model, "output", 15_000_000_000).await;
            // With no session stored yet, the pass only reloads the prices, and tells no page.
            let (live, mut events) = broadcast::channel(1);
            tokio::time::timeout(
                Duration::from_secs(30),
                app.pending_reprice.run(&app.stores, &live),
            )
            .await
            .expect("an edit marked a re-price")
            .expect("reloads the prices");
            assert!(events.try_recv().is_err(), "no resync");
            let session = store_two_call_session(&app, &client_on(&database), alias).await;
            assert_eq!(
                priced_header(&app, &session).await.unpriced_line_count,
                json!(2),
                "the alias has no price of its own"
            );

            let mapping =
                format!(r#"{{"alias":"{alias}","model":"{model}","effective_from":null}}"#);
            let (status, _, row) =
                send(&app, "POST", "/api/v0/model-aliases", Some(&mapping)).await;
            assert_eq!(status, StatusCode::CREATED, "{row}");
            reprice(&app).await;
            let repriced = priced_header(&app, &session).await;
            assert_eq!(
                (repriced.unpriced_line_count, repriced.unknown_nano_usd),
                (json!(1), json!(1000 * 3000 + 100 * 15_000)),
                "priced as its model"
            );
        }

        // A second edit while a re-price runs marks one more pass, which stores again every session
        // the running pass priced at the first edit's catalog, whether it stored them before the
        // second edit or after it, from the dictionaries it had loaded; a third edit during the
        // same pass marks no pass beyond that one. The running pass is played here step by step:
        // the first edit is written beside the API, so it marks nothing.
        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_second_price_edit_during_a_reprice_leaves_every_session_at_its_price() {
            let database = DedicatedDatabase::new("second-edit");
            let tenant = site_tenant();
            let app = app_reading((*database).clone(), tenant).await;
            let client = client_on(&database);
            let model = "second-edit";
            let first = store_two_call_session(&app, &client, model).await;
            let second = store_two_call_session(&app, &client, model).await;

            // The first edit, $3 per million uncached input tokens and $15 per million output
            // tokens, and the running pass's reload and its first statement.
            app.stores
                .postgres
                .execute(
                    tenant,
                    &Statement::new(
                        format!(
                            "INSERT INTO prices (model, bucket, nano_usd_per_mtok, origin) VALUES \
                             ('{model}', 'input_uncached', 3000000000, 'user'), \
                             ('{model}', 'output', 15000000000, 'user')"
                        ),
                        vec![],
                    ),
                )
                .await
                .expect("prices the model");
            reload_prices(&app).await;
            store_session_facts_on(&app.stores, tenant, &[&first]).await;
            let first_edit = json!(1000 * 3000 + 100 * 15_000);
            assert_eq!(
                priced_header(&app, &first).await.unknown_nano_usd,
                first_edit
            );

            // The second edit, $6 per million uncached input tokens, lands; the running pass
            // stores the other session at the dictionaries it loaded.
            post_price(&app, model, "input_uncached", 6_000_000_000).await;
            store_session_facts_on(&app.stores, tenant, &[&second]).await;
            assert_eq!(
                priced_header(&app, &second).await.unknown_nano_usd,
                first_edit
            );
            // The third edit, of another model, lands before the running pass ends.
            post_price(&app, "second-edit-other", "output", 1_000_000_000).await;

            reprice(&app).await;
            for session in [&first, &second] {
                assert_eq!(
                    priced_header(&app, session).await.unknown_nano_usd,
                    json!(1000 * 6000 + 100 * 15_000),
                    "the second edit's price"
                );
            }
            // Well past a pass that stores nothing on a loaded server, which reloads four
            // dictionaries and reads two lists per consumer, so a pass left marked finishes.
            let no_mark = tokio::time::timeout(
                Duration::from_secs(10),
                app.pending_reprice
                    .run(&app.stores, &broadcast::channel(1).0),
            )
            .await;
            assert!(
                no_mark.is_err(),
                "one pass for the edits during the running one"
            );
        }

        /// Writes, in the site tenant, a session `session` of two calls of `model` and a tool call
        /// `tool_call` between them whose result the second call reads first: the first call
        /// sends 1,000 uncached input tokens and 500 output tokens, and the second 1,600 uncached
        /// input tokens, a prompt 100 tokens larger than the first call's input and output, all
        /// the result's.
        async fn write_measured_tool_call(
            client: &clickhouse::Client,
            session: &str,
            tool_call: &str,
            model: &str,
        ) {
            let tenant = site_tenant();
            for sql in [
                format!(
                    "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
                 ('{tenant}', unhex('{session}'), '2100-01-01 00:00:00', \
                    'claude-code.transcript', 'claude-code')"
                ),
                format!(
                    "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, \
                    session_id, served_model, input_uncached, output) VALUES \
                 ('{tenant}', unhex('{}'), '2100-01-01 00:00:01', '2100-01-01 00:00:01', \
                    'claude-code.transcript', unhex('{session}'), '{model}', 1000, 500), \
                 ('{tenant}', unhex('{}'), '2100-01-01 00:00:10', '2100-01-01 00:00:10', \
                    'claude-code.transcript', unhex('{session}'), '{model}', 1600, 0)",
                    new_id(),
                    new_id()
                ),
                format!(
                    "INSERT INTO core_tool_call (tenant_id, event_id, ts, start_time, stream, \
                    session_id, name, kind, status) VALUES \
                 ('{tenant}', unhex('{tool_call}'), '2100-01-01 00:00:02', \
                    '2100-01-01 00:00:02', 'claude-code.transcript', unhex('{session}'), \
                    'Read', 'builtin', 'unknown')"
                ),
                format!(
                    "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, \
                    end_time, status, result_size_bytes) VALUES \
                 ('{tenant}', unhex('{tool_call}'), '2100-01-01 00:00:03', \
                    'claude-code.transcript', unhex('{session}'), '2100-01-01 00:00:03', \
                    'ok', 100)"
                ),
            ] {
                run_on(client, &sql).await;
            }
        }

        // A tool call's stored context cost is priced when its session's steps are stored, so a
        // price a seed adds, which no API edit marks, prices it once the startup's bulk stores the
        // steps again, and a price edit through the API once the re-price stores them again; each
        // lists only the sessions priced at another catalog. Its own database, so neither its
        // prices nor its bulk stores reach another test's sessions.
        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_tool_calls_context_cost_is_repriced_at_startup_and_after_a_price_edit() {
            let database = DedicatedDatabase::new("steps-reprice");
            let tenant = site_tenant();
            let app = app_reading((*database).clone(), tenant).await;
            let client = client_on(&database);
            let (session, model) = (new_id(), "steps-reprice");
            let tool_call = new_id();
            write_measured_tool_call(&client, &session, &tool_call, model).await;
            store_call_lines_on(&client, tenant, &[session.parse().expect("a session id")]).await;
            let steps = LinkConsumer::session_steps();
            steps
                .store_in_bulk(&app.stores)
                .await
                .ended
                .expect("stores");
            let context_cost = || async {
                client
                    .query(
                        "SELECT length(context_costs), tupleElement(context_costs[1], 1), \
                            tupleElement(context_costs[1], 2) \
                         FROM core_session_step \
                         WHERE tenant_id = ? AND event_id = unhex(?) AND kind = 'tool_call' \
                         ORDER BY generation DESC LIMIT 1",
                    )
                    .bind(tenant.to_string())
                    .bind(&tool_call)
                    .fetch_one::<(u64, String, Option<f64>)>()
                    .await
                    .expect("reads the tool call's step")
            };
            let is_stale = || async {
                app.stores
                    .clickhouse
                    .read_listed_sessions(&scry_query::stale_session_steps_sql())
                    .await
                    .expect("reads the stale sessions")
                    .contains_key(&tenant)
            };
            assert_eq!(
                context_cost().await,
                (1, "unknown".to_owned(), None),
                "no price yet"
            );
            assert!(!is_stale().await, "priced at the catalog in force");

            // A seed prices the model at $3 per million uncached input tokens; the next start
            // stores the steps again.
            app.stores
                .postgres
                .execute(
                    tenant,
                    &Statement::new(
                        format!(
                            "INSERT INTO prices (model, bucket, nano_usd_per_mtok, origin) \
                             VALUES ('{model}', 'input_uncached', 3000000000, 'user')"
                        ),
                        vec![],
                    ),
                )
                .await
                .expect("prices the model");
            reload_prices(&app).await;
            assert!(is_stale().await, "priced at an older catalog");
            steps
                .store_in_bulk(&app.stores)
                .await
                .ended
                .expect("stores");
            assert_eq!(
                context_cost().await,
                (1, "unknown".to_owned(), Some(100.0 * 3000.0)),
                "the seeded price"
            );
            assert!(!is_stale().await, "stored again at the seeded catalog");

            // An edit through the API, $6 per million, marks a re-price.
            post_price(&app, model, "input_uncached", 6_000_000_000).await;
            reprice(&app).await;
            assert_eq!(
                context_cost().await,
                (1, "unknown".to_owned(), Some(100.0 * 6000.0)),
                "the edited price"
            );
            assert!(!is_stale().await, "stored again at the edited catalog");
        }

        // A session stores its calls' identities, an API-key call's install apart from its
        // accounts, and resolves their people when read, by the call lines' person rule: a call
        // billed to an account no person claims is its host's person's, and an install a person
        // claims is theirs, even when that person is added after the session was stored. Its own
        // database, so no other test's person claims the host.
        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_session_names_its_calls_accounts_apart_from_its_installs_and_its_hosts_person() {
            let database = DedicatedDatabase::new("session-people");
            let tenant = site_tenant();
            let app = app_reading((*database).clone(), tenant).await;
            let client = client_on(&database);
            let (session, call, api_key_call, host) =
                (new_id(), new_id(), new_id(), Uuid::from_u128(random()));
            for sql in [
                format!(
                    "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
                     ('{tenant}', unhex('{session}'), '2100-01-01 00:00:00', \
                        'claude-code.transcript', 'claude-code')"
                ),
                format!(
                    "INSERT INTO core_llm_call (tenant_id, event_id, ts, host, stream, \
                        session_id, served_model, input_uncached) VALUES \
                     ('{tenant}', unhex('{call}'), '2100-01-01 00:00:01', '{host}', \
                        'claude-code.transcript', unhex('{session}'), 'unpriced-z', 10), \
                     ('{tenant}', unhex('{api_key_call}'), '2100-01-01 00:00:03', '{host}', \
                        'claude-code.transcript', unhex('{session}'), 'unpriced-z', 10)"
                ),
                // The second call's record names no claude.ai login, so it ran on an API key.
                format!(
                    "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                        account, claude_code_organization_id, claude_code_user_id) VALUES \
                     ('{tenant}', unhex('{call}'), '2100-01-01 00:00:02', 'claude-code.otel', \
                        unhex('{session}'), 'acct-1', 'organization-1', 'install-1'), \
                     ('{tenant}', unhex('{api_key_call}'), '2100-01-01 00:00:04', \
                        'claude-code.otel', unhex('{session}'), NULL, NULL, 'install-1')"
                ),
            ] {
                run_on(&client, &sql).await;
            }
            store_call_lines_on(&client, tenant, &[session.parse().expect("a session id")]).await;
            store_session_facts_on(&app.stores, tenant, &[&session]).await;
            let person = format!(r#"{{"identity_kind":"host","identity":"{host}"}}"#);
            let (status, _, ada) = send(
                &app,
                "POST",
                "/api/v0/people",
                Some(&format!(r#"{{"name":"Ada","identities":[{person}]}}"#)),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{ada}");
            // An install is an account identity, so a person can claim its calls.
            let install = r#"{"identity_kind":"account","identity":"install-1"}"#;
            let (status, _, bea) = send(
                &app,
                "POST",
                "/api/v0/people",
                Some(&format!(r#"{{"name":"Bea","identities":[{install}]}}"#)),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{bea}");
            let (status, detail) = get(&app, &format!("/api/v0/sessions/{session}")).await;
            assert_eq!(status, StatusCode::OK, "{detail}");
            let mut people = [ada["id"].clone(), bea["id"].clone()];
            people.sort_by_key(ToString::to_string);
            assert_eq!(
                (
                    &detail["session"]["accounts"],
                    &detail["session"]["installs"],
                    &detail["session"]["person_ids"]
                ),
                (&json!(["acct-1"]), &json!(["install-1"]), &json!(people))
            );
        }

        // An API-key session names the host that ran its install's calls by the newest name the
        // host's agent reported on its own metrics, read when the session is: a session stored
        // before its host reported a name reads it with no store again, a renamed host reads its
        // new name, and a host that ran only its login calls goes unnamed.
        #[tokio::test]
        #[ignore = "needs the services"]
        async fn an_api_key_session_names_its_host_as_the_hosts_agent_reports_it() {
            let database = DedicatedDatabase::new("session-host-name");
            let tenant = site_tenant();
            let app = app_reading((*database).clone(), tenant).await;
            let client = client_on(&database);
            let (session, call, login_call) = (new_id(), new_id(), new_id());
            let (host, login_host) = (Uuid::from_u128(random()), Uuid::from_u128(random()));
            for sql in [
                format!(
                    "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
                     ('{tenant}', unhex('{session}'), '2100-01-01 00:00:00', \
                        'claude-code.transcript', 'claude-code')"
                ),
                format!(
                    "INSERT INTO core_llm_call (tenant_id, event_id, ts, host, stream, \
                        session_id, served_model, input_uncached) VALUES \
                     ('{tenant}', unhex('{call}'), '2100-01-01 00:00:01', '{host}', \
                        'claude-code.transcript', unhex('{session}'), 'unpriced-z', 10), \
                     ('{tenant}', unhex('{login_call}'), '2100-01-01 00:00:03', '{login_host}', \
                        'claude-code.transcript', unhex('{session}'), 'unpriced-z', 10)"
                ),
                // The first call's record names no claude.ai login, so it ran on an API key; the
                // second's names one.
                format!(
                    "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
                        account, claude_code_organization_id, claude_code_user_id) VALUES \
                     ('{tenant}', unhex('{call}'), '2100-01-01 00:00:02', 'claude-code.otel', \
                        unhex('{session}'), NULL, NULL, 'install-1'), \
                     ('{tenant}', unhex('{login_call}'), '2100-01-01 00:00:04', \
                        'claude-code.otel', unhex('{session}'), 'acct-1', 'organization-1', \
                        'install-2')"
                ),
            ] {
                run_on(&client, &sql).await;
            }
            store_call_lines_on(&client, tenant, &[session.parse().expect("a session id")]).await;
            store_session_facts_on(&app.stores, tenant, &[&session]).await;
            let host_names = async || {
                let (status, detail) = get(&app, &format!("/api/v0/sessions/{session}")).await;
                assert_eq!(status, StatusCode::OK, "{detail}");
                assert_eq!(detail["session"]["installs"], json!(["install-1"]));
                detail["session"]["install_host_names"].clone()
            };

            // The agent's own gauge, as its envelope stamps it, through scry's own connector.
            let report = async |host: Uuid, second: u32, name: &str| {
                run_on(
                    &client,
                    &format!(
                        "INSERT INTO raw_otel_metrics_gauge (ResourceAttributes, MetricName, \
                            TimeUnix, Value) VALUES \
                         (map('scry.tenant_id', '{tenant}', 'scry.stream', 'scry.agent', \
                            'scry.host', '{host}', 'host.name', '{name}'), \
                            'scry.agent.state_disk_free_bytes', \
                            toDateTime64('2100-01-01 00:01:{second:02}', 9), 1e9)"
                    ),
                )
                .await;
                let live = broadcast::channel(64).0;
                let heads = fresh();
                for scan in Scan::for_connector(&Scry, &live, blocks(8)) {
                    while scan.pass(&app.stores, &heads).await.expect("passes")
                        == Progress::Advanced
                    {}
                }
            };
            report(login_host, 0, "host-c").await;
            assert_eq!(
                host_names().await,
                json!([]),
                "before the install's host's agent reports"
            );
            report(host, 1, "host-a").await;
            assert_eq!(host_names().await, json!(["host-a"]), "its reported name");
            report(host, 2, "host-b").await;
            assert_eq!(host_names().await, json!(["host-b"]), "its newest name");
            report(host, 3, "host-a").await;
            assert_eq!(
                host_names().await,
                json!(["host-a"]),
                "a name it returned to"
            );

            // A merge keeps the host's newest row of each name, and the newest still names it.
            run_on(&client, "OPTIMIZE TABLE core_host FINAL").await;
            let rows: u64 = client
                .query("SELECT count() FROM core_host WHERE tenant_id = ? AND host = ?")
                .bind(tenant.to_string())
                .bind(host.to_string())
                .fetch_one()
                .await
                .expect("counts the host's rows");
            assert_eq!(rows, 2, "one row of each name");
            assert_eq!(host_names().await, json!(["host-a"]), "after a merge");
        }

        // A stored session's cost is priced at the catalog it was stored with, so a model's
        // threshold that a new catalog's seed adds, which no API edit marks, shows once the
        // startup's bulk stores the finished session again. Its own database, so neither its
        // threshold nor its bulk store reaches another test's sessions.
        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_threshold_a_seed_adds_shows_in_a_stored_session_once_startup_stores_it_again() {
            let database = DedicatedDatabase::new("threshold-edit");
            let tenant = site_tenant();
            let app = app_reading((*database).clone(), tenant).await;
            let client = client_on(&database);
            let model = "threshold-edit";
            let session = insert_one_call_session(&client, tenant, model, 1_000_000_000).await;
            insert_tiered_prices(&app, tenant, model).await;
            reload_prices(&app).await;
            store_call_lines_on(&client, tenant, &[session.parse().expect("a session id")]).await;
            store_session_facts_on(&app.stores, tenant, &[&session]).await;
            let cost = || async {
                let (status, body) = get(&app, &format!("/api/v0/sessions/{session}")).await;
                assert_eq!(status, StatusCode::OK, "{body}");
                let session = &body["session"];
                (
                    session["unpriced_line_count"].clone(),
                    session["cost_estimated_nano_usd"]["unknown"].clone(),
                )
            };
            assert_eq!(
                cost().await,
                (json!(0), json!(3_000_000_000_000_u64 + 1_500_000)),
                "the base tier"
            );

            // The model gains a threshold its billion-token prompt passes.
            write_setting(
                &app,
                tenant,
                format!(
                    "INSERT INTO models (model, long_prompt_above_tokens, origin) \
                     VALUES ('{model}', 200000, 'user')"
                ),
            )
            .await;
            reload_prices(&app).await;
            assert_eq!(
                cost().await,
                (json!(0), json!(3_000_000_000_000_u64 + 1_500_000)),
                "the base tier until stored again"
            );

            // The next start stores it again, with no new record.
            LinkConsumer::session_facts()
                .store_in_bulk(&app.stores)
                .await
                .ended
                .expect("stores stale sessions");
            assert_eq!(
                cost().await,
                (json!(0), json!(6_000_000_000_000_u64 + 2_250_000)),
                "the long tier"
            );
        }

        // A stored call line counts every model's long-prompt threshold its prompt passes, and a
        // session takes the long rate only past its own model's: a prompt between two models'
        // thresholds is long for the smaller one's model and base for the larger one's. Its own
        // database, so the two models' thresholds reach no other test's sessions.
        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_prompt_between_two_models_thresholds_is_long_only_for_the_smaller_ones_model() {
            let database = DedicatedDatabase::new("two-thresholds");
            let tenant = site_tenant();
            let app = app_reading((*database).clone(), tenant).await;
            let client = client_on(&database);
            let (smaller, larger) = ("threshold-150k", "threshold-250k");
            write_setting(
                &app,
                tenant,
                format!(
                    "INSERT INTO models (model, long_prompt_above_tokens, origin) VALUES \
                     ('{smaller}', 150000, 'user'), ('{larger}', 250000, 'user')"
                ),
            )
            .await;
            for model in [smaller, larger] {
                insert_tiered_prices(&app, tenant, model).await;
            }
            reload_prices(&app).await;

            // One session of one call each: the model and its prompt's input tokens.
            let calls = [(smaller, 200_000_u64), (larger, 200_000), (larger, 300_000)];
            let mut sessions = Vec::new();
            for (model, input) in calls {
                sessions.push(insert_one_call_session(&client, tenant, model, input).await);
            }
            let ids: Vec<SessionId> = sessions
                .iter()
                .map(|session| session.parse().expect("a session id"))
                .collect();
            store_call_lines_on(&client, tenant, &ids).await;
            let session_refs: Vec<&str> = sessions.iter().map(String::as_str).collect();
            store_session_facts_on(&app.stores, tenant, &session_refs).await;

            let mut costs = Vec::new();
            for session in &sessions {
                let (status, body) = get(&app, &format!("/api/v0/sessions/{session}")).await;
                assert_eq!(status, StatusCode::OK, "{body}");
                costs.push(body["session"]["cost_estimated_nano_usd"]["unknown"].clone());
            }
            assert_eq!(
                costs,
                [
                    json!(200_000 * 6_000 + 2_250_000),
                    json!(200_000 * 3_000 + 1_500_000),
                    json!(300_000 * 6_000 + 2_250_000),
                ],
                "long past the smaller threshold, base below the larger, long past it"
            );
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_tree_lists_each_node_under_the_parent_its_rollups_count_it_in() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let (status, detail) = get(
                &app,
                &format!("/api/v0/sessions/{}?include_tree=true", fixture.grandchild),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{detail}");
            let tree = &detail["root_tree"];
            assert_eq!(tree["root_session_id"], json!(fixture.root));
            let nodes = tree["nodes"].as_array().expect("nodes");
            let shape: Vec<(&Value, &Value)> = nodes
                .iter()
                .map(|node| (&node["session"]["id"], &node["tree_parent_session_id"]))
                .collect();
            let (root, child) = (json!(fixture.root), json!(fixture.child));
            assert_eq!(
                shape,
                [
                    (&root, &Value::Null),
                    (&child, &root),
                    (&json!(fixture.grandchild), &child),
                    // Its named parent has no row, so it hangs from the root.
                    (&json!(fixture.orphan), &root),
                ]
            );
            // The root's rollup is the sum of every node's own calls.
            let own_calls: u64 = nodes
                .iter()
                .filter_map(|node| node["session"]["llm_call_count"].as_u64())
                .sum();
            assert_eq!(nodes[0]["tree"]["llm_call_count"], json!(own_calls));
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_timeline_prices_each_call_of_its_own_session_page_by_page() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let uri = format!("/api/v0/sessions/{}/timeline", fixture.root);
            let (status, page) = get(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            assert_eq!(page["next_page_token"], Value::Null);

            // The root's two calls, its child's apart: the metered one priced, the other's line
            // unpriced.
            let items = page["items"].as_array().expect("items");
            let mut calls: Vec<(&Value, &Value, &Value, &Value)> = items
                .iter()
                .map(|step| {
                    let call = &step["detail"];
                    (
                        &call["kind"],
                        &call["tokens"]["input_uncached"],
                        &call["cost_estimated_nano_usd"]["metered"],
                        &call["unpriced_line_count"],
                    )
                })
                .collect();
            calls.sort_by_key(|call| call.1.as_u64());
            let call = json!("llm_call");
            assert_eq!(
                calls,
                [
                    (&call, &json!(50_000), &json!(165_000_000), &json!(0)),
                    (&call, &json!(100_000), &json!(0), &json!(1)),
                ]
            );

            // A page of one hands on a token to the next step, and the last page, full too,
            // none.
            let (_, first) = get(&app, &format!("{uri}?limit=1")).await;
            let token = first["next_page_token"]
                .as_str()
                .expect("another step follows");
            let (_, second) = get(&app, &format!("{uri}?limit=1&page_token={token}")).await;
            let mut paged = [&first, &second]
                .map(|page| page["items"][0]["id"].clone())
                .to_vec();
            paged.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            let mut ids: Vec<Value> = items.iter().map(|step| step["id"].clone()).collect();
            ids.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            assert_eq!(paged, ids);
            assert_eq!(second["next_page_token"], Value::Null);

            let (status, _) = get(&app, &format!("/api/v0/sessions/{}/timeline", new_id())).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_timeline_tags_each_pages_calls_against_the_days_before_theirs() {
            let app = app(site_tenant()).await;
            let tenant = site_tenant();
            // A day before 2106, which the threshold views' `UInt32` calendar holds.
            let days = i64::try_from(random() % 2_000).expect("fits");
            let day = DateTime::from_timestamp(4_102_444_800, 0).expect("2100-01-01")
                + TimeDelta::days(days);
            let at = |minutes: i64| {
                (day + TimeDelta::minutes(minutes))
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            };
            // A model no other test calls, so its baseline holds this test's calls alone.
            let model = format!("slow-{}", new_id());
            let (baseline, viewed) = (new_id(), new_id());

            // 20 calls of a second the day before set the p95; the viewed session's first call
            // takes longer and its second as long.
            let calls = (0..20)
                .map(|minute| (baseline.as_str(), minute - 24 * 60, 1_000))
                .chain([(viewed.as_str(), 1, 5_000), (viewed.as_str(), 2, 1_000)]);
            for session in [&baseline, &viewed] {
                run(&format!(
                    "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
                     ('{tenant}', unhex('{session}'), '{}', 'claude-code.transcript', \
                      'claude-code')",
                    at(-24 * 60)
                ))
                .await;
            }
            for (session, minutes, duration_ms) in calls {
                let call = new_id();
                run(&format!(
                    "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                     start_time, status, served_model) VALUES ('{tenant}', unhex('{call}'), \
                     '{ts}', 'claude-code.transcript', unhex('{session}'), '{ts}', 'ok', \
                     '{model}')",
                    ts = at(minutes)
                ))
                .await;
                run(&format!(
                    "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, \
                     session_id, duration_ms) VALUES ('{tenant}', unhex('{call}'), '{}', \
                     'claude-code.otel', unhex('{session}'), {duration_ms})",
                    at(minutes)
                ))
                .await;
            }
            let sessions = [&baseline, &viewed].map(|session| session.parse().expect("an id"));
            store_call_lines_on(&raw_client(), tenant, &sessions).await;
            store_session_batch_on(
                &raw_client(),
                tenant,
                sessions[1],
                (
                    scry_query::SESSION_STEPS_CONSUMER,
                    scry_query::SESSION_STEPS_VERSION,
                ),
                &scry_query::session_steps_insert_sql(scry_query::SESSIONS_PARAM_SQL),
            )
            .await;
            store_slow_thresholds_on(&raw_client(), tenant, &[day.date_naive()]).await;

            // Each page tags its own call, the second page as the first would have.
            let uri = format!("/api/v0/sessions/{viewed}/timeline?limit=1");
            let (status, first) = get(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{first}");
            let token = first["next_page_token"].as_str().expect("a second call");
            let (_, second) = get(&app, &format!("{uri}&page_token={token}")).await;
            let tag = |page: &Value| {
                let slow = &page["items"][0]["slow"];
                (slow["samples"].clone(), slow["is_slow"].clone())
            };
            assert_eq!(tag(&first), (json!(20), json!(true)));
            assert_eq!(tag(&second), (json!(20), json!(false)));
            assert_eq!(first["items"][0]["detail"]["duration_ms"], 5_000);
            assert_eq!(second["items"][0]["detail"]["duration_ms"], 1_000);
            assert_eq!(first["items"][0]["slow"]["threshold_ms"], json!(1_000.0));
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_transcript_reads_its_blocks_with_their_tool_calls_in_thread_order() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let tenant = site_tenant();
            let (session, call) = (format!("unhex('{}')", fixture.root), new_id());
            let (first, second, third) = (new_id(), new_id(), new_id());
            let written = fixture.day + TimeDelta::minutes(61);
            let at = written.format("%Y-%m-%d %H:%M:%S");
            let ts = written.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true);
            // Each message from its own transcript line; the third's result is stored once, in
            // the result row its line wrote, and the second's inline, as before.
            run(&format!(
                "INSERT INTO core_message (tenant_id, event_id, ts, stream, raw_ref, session_id, \
                 native_id, parent_event_id, role, source_offset) VALUES \
                 ('{tenant}', unhex('{first}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 0), {session}, 'a', NULL, 'assistant', 10), \
                 ('{tenant}', unhex('{second}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 1), {session}, 'b', unhex('{first}'), 'user', 20), \
                 ('{tenant}', unhex('{third}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 2), {session}, 'c', unhex('{second}'), 'user', 30)"
            ))
            .await;
            run(&format!(
                "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, session_id, \
                 blocks, text) VALUES \
                 ('{tenant}', unhex('{first}'), '{at}', 'claude-code.transcript', {session}, \
                  '[{{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Bash\",\"input\":{{}}}}]', ''), \
                 ('{tenant}', unhex('{second}'), '{at}', 'claude-code.transcript', {session}, \
                  '[{{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_0\",\"content\":\"inline\"}}]', ''), \
                 ('{tenant}', unhex('{third}'), '{at}', 'claude-code.transcript', {session}, \
                  '[{{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_1\",\"{STORED_RESULT}\":{{\"text\":\"{call}\"}}}}]', '')"
            ))
            .await;
            run(&format!(
                "INSERT INTO core_content_tool_results (tenant_id, event_id, ts, stream, raw_ref, \
                 session_id, result) VALUES \
                 ('{tenant}', unhex('{call}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 2), {session}, 'ok')"
            ))
            .await;
            run(&format!(
                "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, \
                 native_id, name, kind, status) VALUES \
                 ('{tenant}', unhex('{call}'), '{at}', 'claude-code.transcript', {session}, \
                  'toolu_1', 'Bash', 'builtin', 'ok')"
            ))
            .await;

            let uri = format!("/api/v0/sessions/{}/messages", fixture.root);
            let (status, page) = get(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            // Each revision the page names is its row's, which a reveal takes.
            let (items, revealed) = reveals_by_its_revisions(&app, &fixture.root, &page).await;
            assert_eq!(revealed, [json!([]), json!([]), json!([]), json!([])]);
            let result = |id: Value, content: Value| {
                json!({ "kind": "blocks", "blocks": [{
                    "type": "tool_result", "tool_call_id": id, "content": content, "is_error": false,
                }] })
            };
            let inline = json!({ "kind": "inline", "text": "inline" });
            let stored = json!({ "kind": "stored", "row_id": call, "text": "ok" });
            let position = |offset, id: &str| position_of(offset, written, id);
            assert_eq!(
                items,
                json!([
                    {
                        "id": first, "turn_id": null, "parent_id": null, "ts": ts,
                        "role": "assistant", "is_sidechain": false, "is_injected": null,
                        "is_api_error": false, "llm_call_id": null, "position": position(10, &first),
                        "content": { "kind": "blocks", "blocks": [{
                            "type": "tool_use", "tool_call_id": call, "name": "Bash", "input": "{}",
                        }] },
                    },
                    {
                        "id": second, "turn_id": null, "parent_id": first, "ts": ts,
                        "role": "user", "is_sidechain": false, "is_injected": null,
                        "is_api_error": false, "llm_call_id": null, "position": position(20, &second),
                        "content": result(Value::Null, inline),
                    },
                    {
                        "id": third, "turn_id": null, "parent_id": second, "ts": ts,
                        "role": "user", "is_sidechain": false, "is_injected": null,
                        "is_api_error": false, "llm_call_id": null, "position": position(30, &third),
                        "content": result(json!(call), stored),
                    },
                ])
            );

            // A page of one hands on a token to the message after it, and the last page, full
            // too, none. A later page reads the result its own message's line wrote.
            let page_after = |page: &Value| {
                let token = page["next_page_token"]
                    .as_str()
                    .expect("another message follows");
                format!("{uri}?limit=1&page_token={token}")
            };
            let (_, one) = get(&app, &format!("{uri}?limit=1")).await;
            let (_, two) = get(&app, &page_after(&one)).await;
            assert_eq!(two["items"][0]["id"], json!(second));
            let (_, three) = get(&app, &page_after(&two)).await;
            assert_eq!(three["items"][0]["id"], json!(third));
            assert_eq!(three["items"][0]["content"], page["items"][2]["content"]);
            assert_eq!(three["next_page_token"], Value::Null);
            // A message's position, as a page token, reads the messages after it.
            let after_first = format!("{uri}?page_token={}", position(10, &first));
            let rest = json!(page["items"].as_array().expect("items")[1..]);
            assert_eq!(get(&app, &after_first).await.1["items"], rest);

            let unknown = format!("/api/v0/sessions/{}/messages", new_id());
            assert_eq!(get(&app, &unknown).await.0, StatusCode::NOT_FOUND);
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_transcript_shows_its_newest_content_rows_and_reveals_them_at_their_revision() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let tenant = site_tenant();
            let (session, message, call) =
                (format!("unhex('{}')", fixture.root), new_id(), new_id());
            let at = (fixture.day + TimeDelta::minutes(61)).format("%Y-%m-%d %H:%M:%S");
            run(&format!(
                "INSERT INTO core_message (tenant_id, event_id, ts, stream, raw_ref, session_id, \
                 native_id, role, source_offset) VALUES \
                 ('{tenant}', unhex('{message}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 0), {session}, 'a', 'user', 10)"
            ))
            .await;
            // A later normalizer rewrote the message and its stored result beside the rows before
            // it, each with secrets of its own: the page shows the newer rows, and a reveal at the
            // revision it names serves their secrets, never the older rows'.
            let blocks = |words: &str| {
                format!(
                    r#"[{{"type":"text","text":"{words} [secret:test-rule:0]"}},
                        {{"type":"tool_result","tool_use_id":"toolu_1","{STORED_RESULT}":{{"text":"{call}"}}}}]"#
                )
            };
            run(&format!(
                "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, session_id, \
                 normalizer_version, blocks, text, secrets) VALUES \
                 ('{tenant}', unhex('{message}'), '{at}', 'claude-code.transcript', {session}, 0, \
                  '{}', '', ['tok-old-message']), \
                 ('{tenant}', unhex('{message}'), '{at}', 'claude-code.transcript', {session}, 1, \
                  '{}', '', ['tok-new-message'])",
                blocks("old"),
                blocks("new"),
            ))
            .await;
            run(&format!(
                "INSERT INTO core_content_tool_results (tenant_id, event_id, ts, stream, raw_ref, \
                 session_id, normalizer_version, result, secrets) VALUES \
                 ('{tenant}', unhex('{call}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 0), {session}, 0, 'old [secret:test-rule:0]', ['tok-old-result']), \
                 ('{tenant}', unhex('{call}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 0), {session}, 1, 'new [secret:test-rule:0]', ['tok-new-result'])"
            ))
            .await;

            let uri = format!("/api/v0/sessions/{}/messages", fixture.root);
            let (status, page) = get(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            let (items, revealed) = reveals_by_its_revisions(&app, &fixture.root, &page).await;
            assert_eq!(
                revealed,
                [json!(["tok-new-message"]), json!(["tok-new-result"])]
            );
            assert_eq!(
                items[0]["content"],
                json!({ "kind": "blocks", "blocks": [
                    { "type": "text", "text": "new [secret:test-rule:0]" },
                    {
                        "type": "tool_result", "tool_call_id": null, "is_error": false,
                        "content": {
                            "kind": "stored", "row_id": call, "text": "new [secret:test-rule:0]",
                        },
                    },
                ] })
            );
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_message_or_result_no_stored_row_holds_reads_as_unstored() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let tenant = site_tenant();
            let (session, empty, answer, call) = (
                format!("unhex('{}')", fixture.root),
                new_id(),
                new_id(),
                new_id(),
            );
            let at = (fixture.day + TimeDelta::minutes(61)).format("%Y-%m-%d %H:%M:%S");
            // No content row holds the first message, and the second's stored result names a
            // result row not stored yet.
            run(&format!(
                "INSERT INTO core_message (tenant_id, event_id, ts, stream, raw_ref, session_id, \
                 native_id, role, source_offset) VALUES \
                 ('{tenant}', unhex('{empty}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 0), {session}, 'a', 'user', 10), \
                 ('{tenant}', unhex('{answer}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 1), {session}, 'b', 'user', 20)"
            ))
            .await;
            run(&format!(
                "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, session_id, \
                 blocks, text) VALUES \
                 ('{tenant}', unhex('{answer}'), '{at}', 'claude-code.transcript', {session}, \
                  '[{{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_1\",\"{STORED_RESULT}\":{{\"text\":\"{call}\"}}}}]', '')"
            ))
            .await;

            let uri = format!("/api/v0/sessions/{}/messages", fixture.root);
            let (status, page) = get(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            assert_eq!(page["items"][0]["id"], json!(empty));
            assert_eq!(page["items"][0]["content"], json!({ "kind": "unstored" }));
            assert_eq!(page["items"][1]["id"], json!(answer));
            assert_eq!(
                page["items"][1]["content"]["blocks"],
                json!([{
                    "type": "tool_result", "tool_call_id": null, "is_error": false,
                    "content": { "kind": "unstored", "row_id": call },
                }])
            );
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_message_names_the_model_call_step_that_wrote_it() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let tenant = site_tenant();
            let (_, timeline) =
                get(&app, &format!("/api/v0/sessions/{}/timeline", fixture.root)).await;
            let step = timeline["items"]
                .as_array()
                .expect("items")
                .iter()
                .find(|step| step["detail"]["kind"] == "llm_call")
                .expect("a model-call step");
            let call = step["id"].as_str().expect("a step id");
            let (session, prompt, answer) =
                (format!("unhex('{}')", fixture.root), new_id(), new_id());
            let at = (fixture.day + TimeDelta::minutes(61)).format("%Y-%m-%d %H:%M:%S");
            run(&format!(
                "INSERT INTO core_message (tenant_id, event_id, ts, stream, raw_ref, session_id, \
                 native_id, role, source_offset, llm_call_id) VALUES \
                 ('{tenant}', unhex('{prompt}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 0), {session}, 'a', 'user', 10, NULL), \
                 ('{tenant}', unhex('{answer}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 1), {session}, 'b', 'assistant', 20, unhex('{call}'))"
            ))
            .await;

            let uri = format!("/api/v0/sessions/{}/messages", fixture.root);
            let (status, page) = get(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            let links: Vec<(&Value, &Value)> = page["items"]
                .as_array()
                .expect("items")
                .iter()
                .map(|message| (&message["id"], &message["llm_call_id"]))
                .collect();
            assert_eq!(
                links,
                [
                    (&json!(prompt), &Value::Null),
                    (&json!(answer), &json!(call))
                ]
            );
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn a_reveal_reads_the_secrets_of_the_shown_revision_and_no_cache_keeps_them() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let (tenant, root) = (site_tenant(), &fixture.root);
            let other_tenant = Uuid::from_u128(random());
            let (masked, plain, foreign, call) = (new_id(), new_id(), new_id(), new_id());
            let at = (fixture.day + TimeDelta::minutes(61)).format("%Y-%m-%d %H:%M:%S");
            // The second secret holds a backslash, as a Windows path does: masking stored it as its
            // column reads, so the reveal serves it as stored, never decoded again. Another
            // tenant's row of the same content sits in the same session.
            run(&format!(
                "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, session_id, \
                 blocks, text, secrets) VALUES \
                 ('{tenant}', unhex('{masked}'), '{at}', 'claude-code.transcript', \
                  unhex('{root}'), '[]', 'a [secret:test-rule:0] b [secret:test-rule:1]', \
                  ['tok-synthetic-one', 'tok\\\\nsynthetic-two']), \
                 ('{tenant}', unhex('{plain}'), '{at}', 'claude-code.transcript', \
                  unhex('{root}'), '[]', 'nothing masked', []), \
                 ('{other_tenant}', unhex('{foreign}'), '{at}', 'claude-code.transcript', \
                  unhex('{root}'), '[]', '[secret:test-rule:0]', ['tok-synthetic-foreign'])"
            ))
            .await;
            run(&format!(
                "INSERT INTO core_content_tool_io (tenant_id, event_id, ts, stream, session_id, \
                 arguments, secrets) VALUES \
                 ('{tenant}', unhex('{call}'), '{at}', 'claude-code.transcript', unhex('{root}'), \
                  '{{\"token\":\"[secret:test-rule:0]\"}}', ['tok-synthetic-input'])"
            ))
            .await;
            run(&format!(
                "INSERT INTO core_content_tool_results (tenant_id, event_id, ts, stream, raw_ref, \
                 session_id, result, secrets) VALUES \
                 ('{tenant}', unhex('{call}'), '{at}', 'claude-code.transcript', \
                  ('raw_otel_logs', 1, 0), unhex('{root}'), '[secret:test-rule:0]', \
                  ['tok-synthetic-result'])"
            ))
            .await;
            let reveal = |source: &str, id: &str, revision: &str| {
                format!("/api/v0/sessions/{root}/secrets/{source}/{id}?{revision}")
            };
            let event = |id: &str| -> EventId { id.parse().expect("an event id") };
            let shown = fetch_reveal_query(&app, root, SecretsRow::Message(event(&masked))).await;

            let (status, headers, body) =
                get_with_headers(&app, &reveal("message", &masked, &shown)).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(
                body,
                json!({ "secrets": ["tok-synthetic-one", "tok\\nsynthetic-two"] })
            );
            assert_eq!(headers[header::CACHE_CONTROL], "no-store");
            let plain_revision =
                fetch_reveal_query(&app, root, SecretsRow::Message(event(&plain))).await;
            assert_eq!(
                get(&app, &reveal("message", &plain, &plain_revision))
                    .await
                    .1,
                json!({ "secrets": [] })
            );
            let input = fetch_reveal_query(&app, root, SecretsRow::ToolInput(event(&call))).await;
            assert_eq!(
                get(&app, &reveal("tool_input", &call, &input)).await.1,
                json!({ "secrets": ["tok-synthetic-input"] })
            );
            let result = fetch_reveal_query(&app, root, SecretsRow::ToolResult(event(&call))).await;
            assert_eq!(
                get(&app, &reveal("tool_result", &call, &result)).await.1,
                json!({ "secrets": ["tok-synthetic-result"] })
            );

            // A missing, half or unreadable revision is refused before any read.
            let unguarded = format!("/api/v0/sessions/{root}/secrets/message/{masked}");
            for uri in [
                unguarded.clone(),
                format!("{unguarded}?normalizer_version=0"),
                format!("{unguarded}?content_hash=1"),
                format!("{unguarded}?normalizer_version=0&content_hash=x"),
            ] {
                assert_eq!(get(&app, &uri).await.0, StatusCode::BAD_REQUEST, "{uri}");
            }
            // A row a replay rewrote, one of another source or tenant, or none at all: the shown
            // revision is gone, so the page must read the content again.
            let stale = shown.replacen("normalizer_version=0", "normalizer_version=1", 1);
            for uri in [
                reveal("message", &masked, &stale),
                reveal("tool_input", &call, &result),
                reveal("message", &foreign, &shown),
                reveal("message", &new_id(), &shown),
            ] {
                let (status, headers, body) = get_with_headers(&app, &uri).await;
                assert_eq!(status, StatusCode::CONFLICT, "{uri}: {body}");
                assert_eq!(headers.get(header::CACHE_CONTROL), None, "{uri}");
            }
            let other_session = format!(
                "/api/v0/sessions/{}/secrets/message/{masked}?{shown}",
                new_id()
            );
            assert_eq!(get(&app, &other_session).await.0, StatusCode::NOT_FOUND);
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn tool_content_names_the_revision_its_reveal_sends_and_no_other_tenants_call() {
            let app = app(site_tenant()).await;
            let fixture = seed(&app).await;
            let (tenant, root) = (site_tenant(), &fixture.root);
            let other_tenant = Uuid::from_u128(random());
            let (call, foreign) = (new_id(), new_id());
            let at = (fixture.day + TimeDelta::minutes(61)).format("%Y-%m-%d %H:%M:%S");
            run(&format!(
                "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, \
                 native_id, name, kind, status) VALUES \
                 ('{tenant}', unhex('{call}'), '{at}', 'claude-code.transcript', unhex('{root}'), \
                  'toolu_1', 'Bash', 'builtin', 'ok'), \
                 ('{other_tenant}', unhex('{foreign}'), '{at}', 'claude-code.transcript', \
                  unhex('{root}'), 'toolu_2', 'Bash', 'builtin', 'ok')"
            ))
            .await;
            run(&format!(
                "INSERT INTO core_content_tool_io (tenant_id, event_id, ts, stream, session_id, \
                 arguments, secrets) VALUES \
                 ('{tenant}', unhex('{call}'), '{at}', 'claude-code.transcript', unhex('{root}'), \
                  '{{\"token\":\"[secret:test-rule:0]\"}}', ['tok-synthetic-input'])"
            ))
            .await;

            let (status, content) = get(
                &app,
                &format!("/api/v0/sessions/{root}/tools/{call}/content"),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{content}");
            let input = &content["call"]["input"];
            assert_eq!(input["kind"], "stored", "{content}");
            assert_eq!(input["text"], r#"{"token":"[secret:test-rule:0]"}"#);
            assert_eq!(content["call"]["result"], json!({ "kind": "unavailable" }));
            let source = &input["source"];
            assert_eq!(
                (&source["session_id"], &source["source"], &source["id"]),
                (&json!(root), &json!("tool_input"), &json!(call))
            );
            let shown = reveal_query(&source["revision"]);
            assert_eq!(
                get(
                    &app,
                    &format!("/api/v0/sessions/{root}/secrets/tool_input/{call}?{shown}")
                )
                .await
                .1,
                json!({ "secrets": ["tok-synthetic-input"] })
            );

            for missing in [foreign, new_id()] {
                let uri = format!("/api/v0/sessions/{root}/tools/{missing}/content");
                assert_eq!(get(&app, &uri).await.0, StatusCode::NOT_FOUND, "{uri}");
            }
        }

        #[tokio::test]
        #[ignore = "needs the services"]
        async fn search_refuses_a_query_with_no_word() {
            let app = app(site_tenant()).await;
            let range = "from=2026-11-01T00:00:00Z&to=2026-11-02T00:00:00Z";
            let (status, problem) = get(&app, &format!("/api/v0/search?q=%20&{range}")).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(
                problem["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("`q`")),
                "{problem}"
            );
        }
    }
}
