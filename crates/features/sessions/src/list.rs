//! The session list: the root sessions that started in a range, in the requested order, and the facets
//! that filter them, read from the stored session facts.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use scry_query::{
    CompiledQuery, Param, ParamValue, RANGE_END_SQL, RANGE_START_SQL, SpendBasis, TENANT_SQL,
    TenantCondition, TimeRange, kinds_sum_sql, project_params, project_sql,
    stored_session_steps_sql,
};
use scry_schema::{HarnessKind, SESSION_FACT_TABLE, SessionId, StepStatus, TenantId};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use thiserror::Error;

use crate::ToolFilter;
use crate::cursor::{Cursor, RootCursor};

/// What the list keeps: each set empty keeps every value, else one of its values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootFilter {
    /// Harnesses.
    pub harnesses: Vec<HarnessKind>,
    /// End statuses, with `unknown` for a session no end fact has reached or one active after its
    /// latest end.
    pub statuses: Vec<StepStatus>,
    /// Models, the served else the requested, of the root's own calls.
    pub models: Vec<String>,
    /// Working folders.
    pub cwds: Vec<String>,
    /// Canonical repository identities.
    pub projects: Vec<String>,
    /// Literal case-insensitive metadata text, trimmed at the request boundary.
    pub search: Option<String>,
    /// A tool-page identity run by the root or any session in its stored tree.
    pub tool: Option<ToolFilter>,
}

/// Which roots a list shows: person-started sessions, program-started sessions, or both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Sessions a person started.
    #[default]
    Person,
    /// Sessions a program started.
    Background,
    /// Every root, irrespective of how it was started.
    All,
}

impl Origin {
    /// The request's origin value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Background => "background",
            Self::All => "all",
        }
    }
}

/// The authoritative fact by which a root list is ordered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RootSort {
    /// The root's stored end status.
    Status,
    /// The root's title.
    Title,
    /// The root's harness.
    Harness,
    /// The root's primary model.
    Model,
    /// The root's canonical repository identity.
    Project,
    /// The root's start.
    #[default]
    Started,
    /// The whole tree's elapsed milliseconds.
    Duration,
    /// The root's turn count.
    Turns,
    /// The whole tree's tool calls.
    Tools,
    /// The whole tree's five token buckets.
    Tokens,
    /// The whole tree's known estimated subtotal toward the order's cost basis, with a wholly
    /// unpriced dash last.
    Cost,
    /// The whole tree's recorded errors.
    Errors,
}

impl RootSort {
    /// The request's fixed sort value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Title => "title",
            Self::Harness => "harness",
            Self::Model => "model",
            Self::Project => "project",
            Self::Started => "started",
            Self::Duration => "duration",
            Self::Turns => "turns",
            Self::Tools => "tools",
            Self::Tokens => "tokens",
            Self::Cost => "cost",
            Self::Errors => "errors",
        }
    }
}

/// The direction of the selected fact; start and id ties always descend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    /// Least first, with null last.
    Asc,
    /// Greatest first, with null last.
    #[default]
    Desc,
}

impl SortDirection {
    /// The request's direction value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

/// How recently a session with no end must have been active, in minutes, to count as running.
/// The list's SQL and the summaries' Rust both evaluate it at the list's `as_of`, strictly.
pub const RUNNING_WINDOW_MINUTES: u32 = 6;

/// The list and activity reads bind the same clock for the whole request.
pub(crate) fn running_sql() -> String {
    format!(
        "toBool(status = 'unknown' AND ifNull(last_activity_at > \
            fromUnixTimestamp64Nano({{as_of:Int64}}, 'UTC') - INTERVAL {RUNNING_WINDOW_MINUTES} MINUTE, \
            false))"
    )
}

/// A root list's ordering. Defaults preserve chronological consumers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RootOrder {
    /// The selected fact.
    pub sort: RootSort,
    /// Its direction.
    pub direction: SortDirection,
    /// Whether currently running roots precede every other root.
    pub running_first: bool,
    /// The billing kinds a cost sort adds; every other sort ignores it.
    pub cost_basis: SpendBasis,
}

/// The evaluated fact at a list position; nullable displays retain their null state.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RootSortKey {
    /// A lifetime usage sort. The reader compares the exact amount on this table.
    Counted {
        /// Cost, tokens or tools.
        sort: RootSort,
        /// Published call table.
        table: u64,
        /// Exact cost in quadrillionths of a dollar or a whole count.
        amount: Option<u128>,
    },
    /// Stored end status.
    Status(StepStatus),
    /// Root title.
    Title(Option<String>),
    /// Root harness.
    Harness(HarnessKind),
    /// Root primary model.
    Model(Option<String>),
    /// Canonical repository identity.
    Project(Option<String>),
    /// Start is already retained by the position.
    Started,
    /// Tree duration in whole milliseconds.
    Duration(u64),
    /// Root turns.
    Turns(u64),
    /// Tree tools.
    Tools(u64),
    /// Tree tokens.
    Tokens(u64),
    /// Known tree subtotal toward the cost basis, null for an entirely unpriced dash.
    Cost(Option<u64>),
    /// Tree recorded errors.
    Errors(u64),
}

impl RootSortKey {
    /// Which sort produced this fact.
    pub const fn sort(&self) -> RootSort {
        match self {
            Self::Counted { sort, .. } => *sort,
            Self::Status(_) => RootSort::Status,
            Self::Title(_) => RootSort::Title,
            Self::Harness(_) => RootSort::Harness,
            Self::Model(_) => RootSort::Model,
            Self::Project(_) => RootSort::Project,
            Self::Started => RootSort::Started,
            Self::Duration(_) => RootSort::Duration,
            Self::Turns(_) => RootSort::Turns,
            Self::Tools(_) => RootSort::Tools,
            Self::Tokens(_) => RootSort::Tokens,
            Self::Cost(_) => RootSort::Cost,
            Self::Errors(_) => RootSort::Errors,
        }
    }
}

/// One list read, including its effective clock and optional typed continuation.
#[derive(Clone, Debug)]
pub struct RootPage {
    /// The root-start range.
    pub range: TimeRange,
    /// Which origins to include.
    pub origin: Origin,
    /// Metadata, facet and tree-tool filters.
    pub filter: RootFilter,
    /// The chosen ordering.
    pub order: RootOrder,
    /// The first page's server clock.
    pub as_of: DateTime<Utc>,
    /// The preceding page's evaluated position, which only [`RootPage::continued`] sets, after
    /// checking it against this page's request.
    after: Option<RootCursor>,
    /// The maximum roots to read.
    pub limit: u32,
}

/// A page token presented with a request other than the one whose page returned it.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("the page token was returned for another list request")]
pub struct ForeignPageTokenError;

impl RootPage {
    /// The first page of `range`'s roots of `origin` that `filter` keeps, in `order`, running as
    /// of `as_of`, at most `limit` of them.
    pub const fn first(
        range: TimeRange,
        origin: Origin,
        filter: RootFilter,
        order: RootOrder,
        as_of: DateTime<Utc>,
        limit: u32,
    ) -> Self {
        Self {
            range,
            origin,
            filter,
            order,
            as_of,
            after: None,
            limit,
        }
    }

    /// The page after `cursor` of this page's request, which reads the first page's range and
    /// clock from the cursor; refused when `tenant`'s request differs from the one that returned
    /// the cursor in its filter, origin or order, or the cursor was edited.
    pub fn continued(
        self,
        cursor: RootCursor,
        tenant: TenantId,
    ) -> Result<Self, ForeignPageTokenError> {
        let page = Self {
            range: cursor.range,
            as_of: cursor.as_of,
            ..self
        };
        if cursor.key.sort() != page.order.sort
            || cursor.request_digest != page.request_digest(tenant)
        {
            return Err(ForeignPageTokenError);
        }
        Ok(Self {
            after: Some(cursor),
            ..page
        })
    }

    /// A digest of what selects and orders `tenant`'s list besides the position and the limit:
    /// the tenant, range, origin, filter, order and clock. Repeated or reordered filter values
    /// give the same digest; it is stable across builds, and binds a page token to its request,
    /// not a secret.
    pub(crate) fn request_digest(&self, tenant: TenantId) -> u64 {
        fn set<'a>(values: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
            values.into_iter().collect()
        }
        // Destructured in full, so a new field must be bound or named as left out here.
        let Self {
            range,
            origin,
            filter,
            order,
            as_of,
            after: _,
            limit: _,
        } = self;
        let RootFilter {
            harnesses,
            statuses,
            models,
            cwds,
            projects,
            search,
            tool,
        } = filter;
        let RootOrder {
            sort,
            direction,
            running_first,
            cost_basis,
        } = order;
        let request = (
            tenant.to_string(),
            (
                range.start_ns(),
                range.end_ns(),
                as_of.timestamp_nanos_opt(),
            ),
            origin.as_str(),
            set(harnesses.iter().map(HarnessKind::as_str)),
            set(statuses.iter().map(|status| status.as_str())),
            (
                set(models.iter().map(String::as_str)),
                set(cwds.iter().map(String::as_str)),
                set(projects.iter().map(String::as_str)),
            ),
            (search, tool.as_ref().map(ToString::to_string)),
            (
                sort.as_str(),
                direction.as_str(),
                running_first,
                // Only a cost sort orders by the basis, so only its token is bound to one.
                (*sort == RootSort::Cost).then_some(cost_basis.as_str()),
            ),
        );
        let encoded = serde_json::to_vec(&request).expect("strings, numbers and sets serialize");
        let digest = Sha256::digest(encoded);
        u64::from_be_bytes(*digest.first_chunk().expect("a SHA-256 digest has 32 bytes"))
    }
}

/// One root session of a list page.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootRow {
    /// The session.
    pub id: SessionId,
    /// Its title; null when none.
    pub title: Option<String>,
    /// When it started.
    pub start: DateTime<Utc>,
    /// Whether the root was active at the page's effective clock.
    pub is_running: bool,
    /// The root's status, for a status cursor.
    pub status: StepStatus,
    /// The root's harness, for a harness cursor.
    pub harness: HarnessKind,
    /// The selected textual fact; null for an unknown value or a numeric sort.
    pub sort_text: Option<String>,
    /// The selected numeric fact; zero for a text or start sort.
    pub sort_number: u64,
    /// Whether the selected fact is a null display.
    pub sort_null: bool,
}

impl RootRow {
    /// This row's evaluated position for the next page, without reading its tree again.
    pub fn cursor(&self, page: &RootPage, tenant: TenantId) -> RootCursor {
        let key = match page.order.sort {
            RootSort::Status => RootSortKey::Status(self.status),
            RootSort::Title => RootSortKey::Title(self.sort_text.clone()),
            RootSort::Harness => RootSortKey::Harness(self.harness.clone()),
            RootSort::Model => RootSortKey::Model(self.sort_text.clone()),
            RootSort::Project => RootSortKey::Project(self.sort_text.clone()),
            RootSort::Started => RootSortKey::Started,
            RootSort::Duration => RootSortKey::Duration(self.sort_number),
            RootSort::Turns => RootSortKey::Turns(self.sort_number),
            RootSort::Tools => RootSortKey::Tools(self.sort_number),
            RootSort::Tokens => RootSortKey::Tokens(self.sort_number),
            RootSort::Cost => RootSortKey::Cost((!self.sort_null).then_some(self.sort_number)),
            RootSort::Errors => RootSortKey::Errors(self.sort_number),
        };
        RootCursor {
            position: Cursor {
                at: self.start,
                id: self.id.into(),
            },
            range: page.range,
            as_of: page.as_of,
            is_running: self.is_running,
            key,
            request_digest: page.request_digest(tenant),
        }
    }
}

/// How many roots hold one combination of facet values.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FacetRow {
    /// The harness.
    pub harness: HarnessKind,
    /// The end status, `unknown` without an end fact or when active after its latest end.
    pub status: StepStatus,
    /// The working folder; empty when unknown.
    pub cwd: String,
    /// The model the root's own calls ran most; empty without a call.
    pub model: String,
    /// The canonical repository identity; empty when unavailable.
    pub project: String,
    /// The roots.
    pub session_count: u64,
}

/// The reading tenant's stored sessions that started in the range and root their own tree, one
/// row each with the values the list filters on: `event_id`, `start`, `harness`, `status`, `cwd`
/// (`''` when unknown), `model` (`''` without a call) and `is_background`.
///
/// Each is the session's newest stored row ([`SESSION_FACT_TABLE`]), never a deleted one, so a
/// session appears once its row lands, and a root link that lands after its row
/// shows it as a root until the next settle. A row's status is its end's, `unknown` without one;
/// its model is the one its own calls ran most. A background run with no model call, a
/// conversation opened and quit before a first prompt, holds no work and isn't listed.
fn roots_sql() -> String {
    // `FINAL` picks each session's newest row, and drops one whose newest version is deleted,
    // before the `WHERE` runs, as `tree_sessions_sql` relies on: the root and start tests are on columns outside the sort key, so an older row in
    // which the session was still its own root must never list it.
    format!(
        "(SELECT session_id AS event_id, start, harness, ifNull(end_status, 'unknown') AS status, \
            title, turn_count, last_activity_at, {project} AS project, \
            ifNull(cwd, '') AS cwd, models[1] AS model, is_background \
         FROM {SESSION_FACT_TABLE} FINAL \
         WHERE {TENANT_SQL} AND session_id = root_session_id \
            AND NOT (is_background AND llm_call_count = 0) \
            AND start >= {RANGE_START_SQL} AND start < {RANGE_END_SQL})",
        project = project_sql("git_repository_url"),
    )
}

struct FilteredRoots {
    sql: String,
    params: Vec<Param>,
}

/// Roots with a matching step anywhere in their stored tree, across that tree's whole life.
fn filtered_roots_sql(filter: &RootFilter) -> FilteredRoots {
    let roots = format!(
        "(SELECT * FROM {} WHERE {{search:String}} = '' OR \
         positionCaseInsensitiveUTF8(ifNull(title, ''), {{search:String}}) > 0 OR \
         positionCaseInsensitiveUTF8(lower(hex(event_id)), {{search:String}}) > 0 OR \
         positionCaseInsensitiveUTF8(ifNull(project, ''), {{search:String}}) > 0)",
        roots_sql(),
    );
    let search = Param::new(
        "search",
        ParamValue::Text(filter.search.clone().unwrap_or_default()),
    );
    let tool = filter.tool.as_ref();
    let Some(tool) = tool else {
        return FilteredRoots {
            sql: roots,
            params: project_params().into_iter().chain([search]).collect(),
        };
    };
    let crate::tool_filter::ToolCondition {
        sql: condition,
        params: mut tool_params,
    } = tool.condition();
    let tree_sessions = format!(
        "(SELECT session_id FROM {SESSION_FACT_TABLE} FINAL WHERE {TENANT_SQL} \
         AND root_session_id IN (SELECT event_id FROM {roots}))"
    );
    let steps = stored_session_steps_sql(TenantCondition::Setting, &tree_sessions);
    tool_params.push(search);
    tool_params.extend(project_params());
    FilteredRoots {
        sql: format!(
            "(SELECT * FROM {roots} WHERE event_id IN \
             (SELECT root_session_id FROM {SESSION_FACT_TABLE} FINAL WHERE {TENANT_SQL} \
              AND session_id IN (SELECT session_id FROM {steps} WHERE {condition})))"
        ),
        params: tool_params,
    }
}

/// One page of the reading tenant's roots of `origin` that started in `range` and that `filter` keeps,
/// ordered by `order`, starting after `after`, at most `limit` of them.
#[expect(
    clippy::too_many_lines,
    reason = "one SQL builder keeps ordering and its strict continuation together"
)]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
pub fn root_page(page: RootPage) -> CompiledQuery<RootRow> {
    let RootPage {
        range,
        origin,
        filter,
        order,
        as_of,
        after,
        limit,
    } = page;
    let FilteredRoots {
        sql: roots,
        params: mut tool_params,
    } = filtered_roots_sql(&filter);
    let RootFilter {
        harnesses,
        statuses,
        models,
        cwds,
        projects,
        ..
    } = filter;
    let sets = [
        (
            "harness",
            "harnesses",
            harnesses.iter().map(|h| h.as_str().to_owned()).collect(),
        ),
        (
            "status",
            "statuses",
            statuses.iter().map(|s| s.as_str().to_owned()).collect(),
        ),
        ("model", "models", models),
        ("cwd", "cwds", cwds),
        ("ifNull(project, '')", "projects", projects),
    ];
    // An empty set keeps every value, so each set binds whatever its length.
    let kept = sets
        .iter()
        .map(|(column, name, _)| {
            format!("(empty({{{name}:Array(String)}}) OR {column} IN {{{name}:Array(String)}})")
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    let roots = format!(
        "(SELECT * FROM {roots} WHERE {} AND {kept})",
        origin_condition(origin)
    );
    let (fact, is_numeric) = match order.sort {
        RootSort::Status => ("toString(status)", false),
        RootSort::Title => ("title", false),
        RootSort::Harness => ("toString(harness)", false),
        RootSort::Model => ("nullIf(model, '')", false),
        RootSort::Project => ("project", false),
        RootSort::Started => ("start", false),
        RootSort::Duration => ("tree_duration", true),
        RootSort::Turns => ("turn_count", true),
        RootSort::Tools => ("tree_tools", true),
        RootSort::Tokens => ("tree_tokens", true),
        // A tree with no priced line at all reads as a dash whatever the basis, as its cell does.
        RootSort::Cost => (
            "if(tree_total_nano_usd = 0 AND tree_unpriced > 0, NULL, tree_cost)",
            true,
        ),
        RootSort::Errors => ("tree_errors", true),
    };
    let is_tree_sort = matches!(
        order.sort,
        RootSort::Duration | RootSort::Tools | RootSort::Tokens | RootSort::Cost | RootSort::Errors
    );
    let population = if is_tree_sort {
        format!(
            "(SELECT roots.*, totals.* EXCEPT(root_session_id) FROM {roots} AS roots \
             INNER JOIN (SELECT root_session_id, \
                toUInt64(greatest(0, ifNull(intDiv(toUnixTimestamp64Nano(max(coalesce(greatest(end, last_activity_at), end, last_activity_at))) \
                    - toUnixTimestamp64Nano(min(start)), 1000000), 0))) AS tree_duration, \
                sum(tool_call_count) AS tree_tools, sum(error_count) AS tree_errors, \
                sum(input_uncached + cache_read + cache_write_5m + cache_write_1h + cache_write_unspecified + output) AS tree_tokens, \
                sum({tree_cost}) AS tree_cost, sum({tree_total_nano_usd}) AS tree_total_nano_usd, \
                sum(unpriced_line_count) AS tree_unpriced \
             FROM {SESSION_FACT_TABLE} FINAL WHERE {TENANT_SQL} \
                AND root_session_id IN (SELECT event_id FROM {roots}) \
             GROUP BY root_session_id) AS totals ON totals.root_session_id = roots.event_id)",
            tree_cost = kinds_sum_sql(order.cost_basis.kinds(), "", "_nano_usd"),
            tree_total_nano_usd = kinds_sum_sql(SpendBasis::Total.kinds(), "", "_nano_usd"),
        )
    } else {
        roots
    };
    let running = running_sql();
    let evaluated =
        format!("(SELECT *, {running} AS is_running, {fact} AS sort_value FROM {population})");
    let is_descending = order.direction == SortDirection::Desc;
    let direction = if is_descending { "DESC" } else { "ASC" };
    let compare = if is_descending { "<" } else { ">" };
    let pin_order = if order.running_first {
        "is_running DESC, "
    } else {
        ""
    };
    let tie = "(start, event_id) < (fromUnixTimestamp64Nano({after_start:Int64}, 'UTC'), \
        toFixedString(unhex({after_id:String}), 16))";
    let CursorBinding {
        placeholder: after_value,
        is_null,
        text,
        number,
    } = cursor_value(after.as_ref(), order.sort);
    let continuation = format!(
        "((NOT {{after_null:Bool}} AND isNull(sort_value)) OR \
         (isNull(sort_value) = {{after_null:Bool}} AND \
          ((NOT {{after_null:Bool}} AND sort_value {compare} {after_value}) OR \
           (({{after_null:Bool}} OR sort_value = {after_value}) AND {tie}))))"
    );
    let continuation = if order.running_first {
        format!(
            "(is_running < {{after_running:Bool}} OR (is_running = {{after_running:Bool}} AND {continuation}))"
        )
    } else {
        continuation
    };
    let text_column = if is_numeric || order.sort == RootSort::Started {
        "CAST(NULL, 'Nullable(String)')"
    } else {
        "toNullable(toString(sort_value))"
    };
    let number_column = if is_numeric {
        "ifNull(sort_value, toUInt64(0))"
    } else {
        "toUInt64(0)"
    };
    let sql = format!(
        "SELECT lower(hex(event_id)) AS id, title, start, is_running, status, harness, \
            {text_column} AS sort_text, {number_column} AS sort_number, toBool(isNull(sort_value)) AS sort_null \
         FROM {evaluated} WHERE NOT {{has_after:Bool}} OR {continuation} \
         ORDER BY {pin_order}sort_value {direction} NULLS LAST, start DESC, event_id DESC \
         LIMIT {{limit:UInt32}}"
    );
    let mut params = Vec::new();
    params.append(&mut tool_params);
    params.extend(
        sets.into_iter()
            .map(|(_, name, values): (_, _, Vec<String>)| {
                Param::new(name, ParamValue::TextList(values.into_boxed_slice()))
            }),
    );
    params.extend([
        Param::new("has_after", ParamValue::Bool(after.is_some())),
        Param::new("as_of", ParamValue::Instant(as_of)),
        Param::new(
            "after_running",
            ParamValue::Bool(after.as_ref().is_some_and(|cursor| cursor.is_running)),
        ),
        Param::new("after_null", ParamValue::Bool(is_null)),
        Param::new("after_text", ParamValue::Text(text)),
        Param::new("after_number", ParamValue::UInt64(number)),
        Param::new(
            "after_start",
            ParamValue::Instant(
                after
                    .as_ref()
                    .map_or(range.end(), |cursor| cursor.position.at),
            ),
        ),
        Param::new(
            "after_id",
            ParamValue::Text(
                after
                    .as_ref()
                    .map_or_default(|cursor| cursor.position.id.to_string()),
            ),
        ),
        Param::new("limit", ParamValue::UInt32(limit)),
    ]);
    CompiledQuery::over(range, sql, params)
}

#[derive(Debug)]
struct CursorBinding {
    placeholder: &'static str,
    is_null: bool,
    text: String,
    number: u64,
}

/// The typed cursor fact as a bound SQL value; sorts never interpolate request text into SQL.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn cursor_value(after: Option<&RootCursor>, sort: RootSort) -> CursorBinding {
    let key = after.map(|cursor| &cursor.key);
    let (is_null, text, number) = match key {
        Some(RootSortKey::Status(status)) => (false, status.as_str().to_owned(), 0),
        Some(RootSortKey::Harness(harness)) => (false, harness.to_string(), 0),
        Some(RootSortKey::Title(text) | RootSortKey::Model(text) | RootSortKey::Project(text)) => {
            (text.is_none(), text.clone().unwrap_or_default(), 0)
        }
        Some(RootSortKey::Cost(number)) => {
            (number.is_none(), String::new(), number.unwrap_or_default())
        }
        Some(
            RootSortKey::Duration(number)
            | RootSortKey::Turns(number)
            | RootSortKey::Tools(number)
            | RootSortKey::Tokens(number)
            | RootSortKey::Errors(number),
        ) => (false, String::new(), *number),
        Some(RootSortKey::Counted { .. } | RootSortKey::Started) | None => {
            (false, String::new(), 0)
        }
    };
    let placeholder = match sort {
        RootSort::Started => "fromUnixTimestamp64Nano({after_start:Int64}, 'UTC')",
        RootSort::Status
        | RootSort::Title
        | RootSort::Harness
        | RootSort::Model
        | RootSort::Project => "{after_text:String}",
        RootSort::Duration
        | RootSort::Turns
        | RootSort::Tools
        | RootSort::Tokens
        | RootSort::Cost
        | RootSort::Errors => "{after_number:UInt64}",
    };
    CursorBinding {
        placeholder,
        is_null,
        text,
        number,
    }
}

/// How many of the reading tenant's roots of `origin` that started in `range` hold each combination of
/// facet values, so a caller counts each facet under the other facets' filters.
pub fn root_facets(
    range: TimeRange,
    origin: Origin,
    filter: &RootFilter,
) -> CompiledQuery<FacetRow> {
    let FilteredRoots { sql: roots, params } = filtered_roots_sql(filter);
    CompiledQuery::over(
        range,
        format!(
            "SELECT harness, status, cwd, model, ifNull(project, '') AS project, count() AS session_count FROM {roots} \
             WHERE {} GROUP BY harness, status, cwd, model, project ORDER BY harness, status, cwd, model, project",
            origin_condition(origin),
        ),
        params,
    )
}

/// How many roots hold one value of a facet, under the other facets' filters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FacetCount {
    /// The value, as the filter takes it; empty for an unknown folder or no model.
    pub value: String,
    /// The roots.
    pub session_count: u64,
}

/// The roots a filter keeps, and each facet's values with their counts under the other facets'
/// filters, the most roots first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootFacets {
    /// The roots the filter keeps.
    pub session_count: u64,
    /// By harness.
    pub harness: Vec<FacetCount>,
    /// By end status.
    pub status: Vec<FacetCount>,
    /// By the model the root's own calls ran most.
    pub model: Vec<FacetCount>,
    /// By working folder.
    pub cwd: Vec<FacetCount>,
    /// By canonical repository identity.
    pub project: Vec<FacetCount>,
}

/// A filter of the list that its facets count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Facet {
    Harness,
    Status,
    Model,
    Cwd,
    Project,
}

impl Facet {
    const ALL: [Self; 5] = [
        Self::Harness,
        Self::Status,
        Self::Model,
        Self::Cwd,
        Self::Project,
    ];

    /// `row`'s value of this facet, as its filter takes it.
    fn value(self, row: &FacetRow) -> &str {
        match self {
            Self::Harness => row.harness.as_str(),
            Self::Status => row.status.as_str(),
            Self::Model => &row.model,
            Self::Cwd => &row.cwd,
            Self::Project => &row.project,
        }
    }

    /// Whether `filter` keeps `row` on this facet: its set is empty or holds the row's value.
    fn keeps(self, filter: &RootFilter, row: &FacetRow) -> bool {
        fn holds<T: PartialEq>(values: &[T], value: &T) -> bool {
            values.is_empty() || values.contains(value)
        }
        match self {
            Self::Harness => holds(&filter.harnesses, &row.harness),
            Self::Status => holds(&filter.statuses, &row.status),
            Self::Model => holds(&filter.models, &row.model),
            Self::Cwd => holds(&filter.cwds, &row.cwd),
            Self::Project => holds(&filter.projects, &row.project),
        }
    }
}

/// The facets of the roots [`root_facets`] counted as `rows`, under `filter`.
pub fn count_facets(rows: &[FacetRow], filter: &RootFilter) -> RootFacets {
    let mut session_count = 0;
    let mut counts = Facet::ALL.map(|_| BTreeMap::<&str, u64>::new());
    for row in rows {
        // A facet ignores only its own filter. A row missing two filters counts nowhere.
        let mut missed = Facet::ALL
            .into_iter()
            .filter(|facet| !facet.keeps(filter, row));
        let except = missed.next();
        if missed.next().is_some() {
            continue;
        }
        if except.is_none() {
            session_count += row.session_count;
        }
        for (facet, by_value) in Facet::ALL.into_iter().zip(&mut counts) {
            if except.is_none_or(|absent| absent == facet) {
                *by_value.entry(facet.value(row)).or_default() += row.session_count;
            }
        }
    }
    let [harness, status, model, cwd, project] = counts.map(|by_value| {
        let mut counts: Vec<FacetCount> = by_value
            .into_iter()
            .map(|(value, session_count)| FacetCount {
                value: value.to_owned(),
                session_count,
            })
            .collect();
        counts.sort_by(|a, b| {
            b.session_count
                .cmp(&a.session_count)
                .then_with(|| a.value.cmp(&b.value))
        });
        counts
    });
    RootFacets {
        session_count,
        harness,
        status,
        model,
        cwd,
        project,
    }
}

/// A fixed SQL condition for the chosen origin.
fn origin_condition(origin: Origin) -> &'static str {
    match origin {
        Origin::Person => "NOT is_background",
        Origin::Background => "is_background",
        Origin::All => "true",
    }
}

#[cfg(test)]
mod tests {
    use scry_schema::TenantId;

    use super::*;

    fn facet_row(harness: HarnessKind, status: StepStatus, session_count: u64) -> FacetRow {
        FacetRow {
            harness,
            status,
            cwd: String::new(),
            model: String::new(),
            project: String::new(),
            session_count,
        }
    }

    #[test]
    fn a_root_missing_two_filters_contributes_to_no_facet() {
        let rows = [
            facet_row(HarnessKind::ClaudeCode, StepStatus::Error, 3),
            facet_row(HarnessKind::Codex, StepStatus::Ok, 2),
        ];
        let filter = RootFilter {
            harnesses: vec![HarnessKind::Codex],
            statuses: vec![StepStatus::Ok],
            ..RootFilter::default()
        };
        let bucket = |value: &str| {
            vec![FacetCount {
                value: value.to_owned(),
                session_count: 2,
            }]
        };
        assert_eq!(
            count_facets(&rows, &filter),
            RootFacets {
                session_count: 2,
                harness: bucket("codex"),
                status: bucket("ok"),
                model: bucket(""),
                cwd: bucket(""),
                project: bucket(""),
            }
        );
    }

    #[test]
    fn each_facet_counts_under_the_other_filters_only() {
        let rows = [
            facet_row(HarnessKind::ClaudeCode, StepStatus::Ok, 3),
            facet_row(HarnessKind::ClaudeCode, StepStatus::Error, 1),
            facet_row(HarnessKind::Codex, StepStatus::Ok, 2),
        ];
        let filter = RootFilter {
            harnesses: vec![HarnessKind::Codex],
            ..RootFilter::default()
        };
        let facets = count_facets(&rows, &filter);
        assert_eq!(facets.session_count, 2);
        let counts = |counts: &[FacetCount]| {
            counts
                .iter()
                .map(|count| (count.value.clone(), count.session_count))
                .collect::<Vec<_>>()
        };
        // The harness facet ignores its own filter, so every harness shows.
        assert_eq!(
            counts(&facets.harness),
            [("claude-code".to_owned(), 4), ("codex".to_owned(), 2)]
        );
        assert_eq!(counts(&facets.status), [("ok".to_owned(), 2)]);
    }

    fn tenant(n: u128) -> TenantId {
        format!("00000000-0000-0000-0000-{n:012x}")
            .parse()
            .expect("a tenant id")
    }

    fn instant(second: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + second, 0).expect("an instant")
    }

    fn page() -> RootPage {
        RootPage {
            range: TimeRange::new(instant(0), instant(100)).expect("a range"),
            origin: Origin::Person,
            filter: RootFilter {
                harnesses: vec![HarnessKind::Codex, HarnessKind::ClaudeCode],
                models: vec!["model-a".to_owned()],
                ..RootFilter::default()
            },
            order: RootOrder::default(),
            as_of: instant(200),
            after: None,
            limit: 50,
        }
    }

    fn row() -> RootRow {
        RootRow {
            id: format!("{:032x}", 7).parse().expect("a session id"),
            title: None,
            start: instant(10),
            is_running: false,
            status: StepStatus::Ok,
            harness: HarnessKind::Codex,
            sort_text: None,
            sort_number: 0,
            sort_null: false,
        }
    }

    #[test]
    fn a_continuation_reads_its_first_pages_range_and_clock() {
        let cursor = row().cursor(&page(), tenant(1));
        let slid = RootPage {
            range: TimeRange::new(instant(86_400), instant(86_500)).expect("a range"),
            as_of: instant(86_600),
            limit: 1,
            ..page()
        };
        let continued = slid
            .continued(cursor.clone(), tenant(1))
            .expect("continues");
        assert_eq!(
            (continued.range, continued.as_of, continued.limit),
            (page().range, page().as_of, 1)
        );
        assert_eq!(continued.after, Some(cursor));
    }

    #[test]
    fn a_continuation_of_another_request_or_an_edited_token_is_refused() {
        let cursor = row().cursor(&page(), tenant(1));
        let mut reordered = page();
        reordered.filter.harnesses = vec![
            HarnessKind::ClaudeCode,
            HarnessKind::Codex,
            HarnessKind::Codex,
        ];
        assert!(
            reordered.continued(cursor.clone(), tenant(1)).is_ok(),
            "repeated or reordered filter values select the same roots"
        );
        assert_eq!(
            page().continued(cursor.clone(), tenant(2)).map(|_| ()),
            Err(ForeignPageTokenError),
            "another tenant's request"
        );

        let mut others = vec![RootPage {
            origin: Origin::All,
            ..page()
        }];
        for order in [
            RootOrder {
                direction: SortDirection::Asc,
                ..RootOrder::default()
            },
            RootOrder {
                running_first: true,
                ..RootOrder::default()
            },
            RootOrder {
                sort: RootSort::Title,
                ..RootOrder::default()
            },
        ] {
            others.push(RootPage { order, ..page() });
        }
        let filters: [fn(&mut RootFilter); 7] = [
            |filter| filter.harnesses = vec![HarnessKind::Codex],
            |filter| filter.statuses = vec![StepStatus::Error],
            |filter| filter.models.push("model-b".to_owned()),
            |filter| filter.cwds = vec!["/work".to_owned()],
            |filter| filter.projects = vec![String::new()],
            |filter| filter.search = Some("notes".to_owned()),
            |filter| filter.tool = Some("builtin:Bash".parse().expect("a tool filter")),
        ];
        for change in filters {
            let mut other = page();
            change(&mut other.filter);
            others.push(other);
        }
        for other in others {
            let request = format!("{other:?}");
            assert!(
                other.continued(cursor.clone(), tenant(1)).is_err(),
                "{request}"
            );
        }

        // The basis binds a cost-sorted token alone, since no other sort orders by it.
        let spent = |page: RootPage| RootPage {
            order: RootOrder {
                cost_basis: SpendBasis::Spent,
                ..page.order
            },
            ..page
        };
        let by_cost = RootPage {
            order: RootOrder {
                sort: RootSort::Cost,
                ..RootOrder::default()
            },
            ..page()
        };
        let cost_cursor = row().cursor(&by_cost, tenant(1));
        assert!(
            spent(by_cost).continued(cost_cursor, tenant(1)).is_err(),
            "a cost sort under another basis"
        );
        assert!(
            spent(page()).continued(cursor.clone(), tenant(1)).is_ok(),
            "a start sort under another basis lists the same roots"
        );

        // A cursor edited away from the digest it carries reads nothing.
        let mut edited = vec![cursor.clone(), cursor.clone(), cursor.clone(), cursor];
        edited[0].range = TimeRange::new(instant(1), instant(100)).expect("a range");
        edited[1].range = TimeRange::new(instant(0), instant(99)).expect("a range");
        edited[2].as_of = instant(201);
        edited[3].key = RootSortKey::Title(None);
        for cursor in edited {
            assert!(page().continued(cursor, tenant(1)).is_err());
        }
    }
}
