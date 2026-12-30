//! What a range's model calls cost per repository, branch and pull request, for the Usage page's
//! "Cost by repository" table and its branch sheet.

use scry_query::{
    BillingKind, CompiledQuery, NEWEST_ROW_ORDER, Param, ParamValue, SpendBasis, TENANT_SQL,
    TimeRange, project_params, project_sql,
};
use scry_schema::{ArtifactKind, GIT_BRANCH_EVENT_KIND, SESSION_FACT_TABLE};
use serde::Deserialize;

use crate::costliest_sessions::{TreeLines, ranking_sql, tree_members_sql, with_tree_id_sql};

/// What one row of [`work_costs`] counts the calls of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkGrouping {
    /// A repository's calls, on every branch.
    Repository,
    /// One branch's calls, in its repository.
    Branch,
    /// One pull request's calls: those on its branch that led to it.
    PullRequest,
}

/// The estimated cost of one group's calls over the range, kept per billing kind. A group with
/// no repository, branch or pull request holds the calls that have none.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkCostRow {
    /// The repository, as its project identity (`host/owner/name`); null for calls whose session
    /// names no network remote, and for a pull request row's calls that have no pull request.
    pub repository: Option<String>,
    /// The branch; null when grouped by repository, or for calls on no known branch.
    pub branch: Option<String>,
    /// The pull request's URL, as its first link spelled it; null unless grouped by pull request,
    /// or for calls with none.
    pub pull_request_url: Option<String>,
    /// Its number in its repository; null as `pull_request_url` is.
    pub pull_request_number: Option<u64>,
    /// The newest title among the links it counts by; null when none named one.
    pub pull_request_title: Option<String>,
    /// The root sessions with a call in the group.
    pub session_count: u64,
    /// Estimated cost of the group's `included` calls, in nano-dollars.
    pub included_nano_usd: u64,
    /// Estimated cost of its `overflow` calls.
    pub overflow_nano_usd: u64,
    /// Estimated cost of its `metered` calls.
    pub metered_nano_usd: u64,
    /// Estimated cost of its `unknown` calls.
    pub unknown_nano_usd: u64,
    /// Lines excluded from the estimate because all counts or a required rate are missing.
    pub unpriced_line_count: u64,
}

/// The `limit` groups of the reading tenant's calls in `range` that cost the most of `basis`,
/// highest first, among the calls of `repository` (a project identity, in any case) when given.
///
/// Ranked as the costliest sessions rank, each row keeping every billing kind apart. A call
/// counts in exactly one group, so the groups' costs add up to the range's.
pub fn work_costs(
    range: TimeRange,
    grouping: WorkGrouping,
    repository: Option<&str>,
    basis: SpendBasis,
    limit: u32,
) -> CompiledQuery<WorkCostRow> {
    let mut params = Vec::from(project_params());
    params.push(Param::new("limit", ParamValue::UInt32(limit)));
    params.push(Param::new(
        "repositories",
        ParamValue::TextList(repository.map(str::to_owned).into_iter().collect()),
    ));
    CompiledQuery::over(range, work_costs_sql(grouping, basis), params)
}

/// A branch name, or null for none: an empty name, or `HEAD`, a detached checkout.
fn branch_sql(column: &str) -> String {
    format!("if({column} IN ('', 'HEAD'), NULL, {column})")
}

/// The branches each session in `sessions` (`IN` and a subquery) moved to, keyed `moved_id` and
/// `moved_at`, as `moved_branch`. A move to no branch, such as a detached `HEAD`, is left out, so
/// the branch before it stays in force.
fn branch_moves_sql(sessions: &str) -> String {
    format!(
        "(SELECT session_id AS moved_id, ts AS moved_at, title AS moved_branch \
         FROM core_session_event WHERE {TENANT_SQL} AND kind = '{GIT_BRANCH_EVENT_KIND}' \
            AND session_id {sessions} AND {branch} IS NOT NULL)",
        branch = branch_sql("title"),
    )
}

/// Each root session in `roots` (`IN` and a subquery), keyed `root_id`, with its repository and
/// the branches its facts name: its orchestrator thread's newest and the one it started on.
fn roots_sql(roots: &str) -> String {
    format!(
        "(SELECT session_id AS root_id, {project} AS root_repository, \
            {thread} AS thread_branch, {start} AS start_branch \
         FROM {SESSION_FACT_TABLE} FINAL WHERE {TENANT_SQL} AND session_id {roots})",
        project = project_sql("git_repository_url"),
        thread = branch_sql("orchestrator_branch"),
        start = branch_sql("git_branch"),
    )
}

/// The branch a root was on at a time: the newest branch it moved to by then, else its thread's,
/// else the one it started on. The query joins [`roots_sql`] as `root`, and [`branch_moves_sql`] as
/// `moved` with an ASOF condition on that time.
const BRANCH_AT_SQL: &str = "coalesce(moved.moved_branch, root.thread_branch, root.start_branch)";

/// The pull request columns of a row grouped by something wider than a pull request: all null.
const NO_PULL_REQUEST_SQL: &str = "CAST(NULL AS Nullable(String)) AS pull_request_url, \
    CAST(NULL AS Nullable(UInt64)) AS pull_request_number, \
    CAST(NULL AS Nullable(String)) AS pull_request_title";

/// Every pull request the tenant's sessions linked, counting only the links from a root in the
/// pull request's own repository: as the first of them spelled its URL, with its number, the
/// newest title they named, and the repository and branch it came from, those of the root of the
/// session that linked it first, and when that link happened (`linked_at`). A pull request with no
/// such link, or whose root names no branch then, has no row.
fn pull_requests_sql() -> String {
    // Every link names a session's (Claude Code's `pr-link`, T3 Code's thread links); a link
    // stated again keeps its first time. A pull request is its URL in lowercase: harnesses keep a
    // URL as it was written, and GitHub's owner and name are case-insensitive. A title is the
    // newest a link named, and an untitled link keeps it.
    let pull_request = ArtifactKind::PullRequest.as_str();
    let links = format!(
        "(SELECT session_id, lower(url) AS pr_key, argMin(url, (ts, url)) AS link_url, \
            any(repository) AS named_repository, any(number) AS link_number, \
            argMaxIf(title, ({NEWEST_ROW_ORDER}), title IS NOT NULL) AS link_title, \
            maxIf(({NEWEST_ROW_ORDER}), title IS NOT NULL) AS link_titled_at, \
            min(ts) AS linked_at \
         FROM core_artifact WHERE {TENANT_SQL} AND kind = '{pull_request}' \
         GROUP BY session_id, pr_key)"
    );
    let link_roots = tree_members_sql(&format!(
        "IN (SELECT session_id FROM core_artifact WHERE {TENANT_SQL} AND kind = '{pull_request}')"
    ));
    let in_link_roots = format!("IN (SELECT member_root FROM {link_roots})");
    // The first link is picked whole, its branch null when its root names none, so a later link
    // never stands in for it; the session breaks a tie of times, so every read picks the same.
    // A link names the pull request's repository as `owner/name`, which ends its project identity.
    // The host isn't compared, so a root on another host with the same `owner/name`, or a GitLab
    // subgroup path ending in it, also qualifies: a strict host comparison would drop an SSH host
    // alias, such as `github.com-work`, which names GitHub's repositories.
    format!(
        "(SELECT argMin((root_repository, branch_at, link_url), (link_at, session_id)) \
                AS first_link, \
            tupleElement(first_link, 1) AS repository, tupleElement(first_link, 2) AS branch, \
            tupleElement(first_link, 3) AS url, min(link_at) AS linked_at, \
            any(link_number) AS number, \
            argMax(link_title, (link_titled_at, session_id)) AS title \
         FROM (SELECT link.session_id AS session_id, link.pr_key AS pr_key, \
                link.link_url AS link_url, link.link_number AS link_number, \
                link.link_title AS link_title, link.link_titled_at AS link_titled_at, \
                link.linked_at AS link_at, root.root_repository AS root_repository, \
                {BRANCH_AT_SQL} AS branch_at \
            FROM {link_trees} AS link \
            ASOF LEFT JOIN {moves} AS moved \
                ON moved.moved_id = link.tree_id AND link.linked_at >= moved.moved_at \
            LEFT JOIN {roots} AS root ON root.root_id = link.tree_id \
            WHERE link.named_repository IS NOT NULL \
                AND endsWith(root_repository, \
                    concat('/', lower(assumeNotNull(link.named_repository))))) \
         GROUP BY pr_key \
         HAVING branch IS NOT NULL)",
        link_trees = with_tree_id_sql(&links, &link_roots),
        moves = branch_moves_sql(&in_link_roots),
        roots = roots_sql(&in_link_roots),
    )
}

fn work_costs_sql(grouping: WorkGrouping, basis: SpendBasis) -> String {
    let TreeLines { lines, in_roots } = TreeLines::new();
    let pull_requests = pull_requests_sql();

    // Each line under its root's repository and the branch the root was on at the line's call.
    let attributed = format!(
        "SELECT line.tree_id AS tree_id, line.ts AS ts, line.billing_kind AS billing_kind, \
            line.cost_estimated_nano_usd AS cost_estimated_nano_usd, \
            root.root_repository AS line_repository, {BRANCH_AT_SQL} AS line_branch \
         FROM {lines} AS line \
         ASOF LEFT JOIN {moves} AS moved \
            ON moved.moved_id = line.tree_id AND line.ts >= moved.moved_at \
         LEFT JOIN {roots} AS root ON root.root_id = line.tree_id",
        moves = branch_moves_sql(&in_roots),
        roots = roots_sql(&in_roots),
    );

    // A line counts toward the first pull request its branch led to at or after its call, else
    // the branch's newest: work after a pull request opened, such as review fixes, is its. Every
    // column comes from the one pull request picked, and a pull request is one row per URL. Of the
    // pull requests a branch led to at one instant, both picks take the greatest URL.
    let pull_request = |column: &str| {
        format!("if(next_pr.next_url IS NULL, newest_pr.newest_{column}, next_pr.next_{column})")
    };
    let lines_with_pull_requests = format!(
        "SELECT attributed.*, {url} AS pr_url, {number} AS pr_number, {title} AS pr_title, \
            if(pr_url IS NULL, NULL, line_repository) AS pr_repository, \
            if(pr_url IS NULL, NULL, line_branch) AS pr_branch \
         FROM ({attributed}) AS attributed \
         ASOF LEFT JOIN (SELECT repository, branch, linked_at, \
                argMax((toNullable(url), number, title), url) AS next, \
                tupleElement(next, 1) AS next_url, tupleElement(next, 2) AS next_number, \
                tupleElement(next, 3) AS next_title \
            FROM {pull_requests} GROUP BY repository, branch, linked_at) AS next_pr \
            ON next_pr.repository = attributed.line_repository \
                AND next_pr.branch = attributed.line_branch AND attributed.ts <= next_pr.linked_at \
         LEFT JOIN (SELECT repository, branch, \
                argMax((toNullable(url), number, title), (linked_at, url)) AS newest, \
                tupleElement(newest, 1) AS newest_url, tupleElement(newest, 2) AS newest_number, \
                tupleElement(newest, 3) AS newest_title \
            FROM {pull_requests} GROUP BY repository, branch) AS newest_pr \
            ON newest_pr.repository = attributed.line_repository \
                AND newest_pr.branch = attributed.line_branch",
        url = pull_request("url"),
        number = pull_request("number"),
        title = pull_request("title"),
    );

    let keys = match grouping {
        WorkGrouping::Repository => format!(
            "line_repository AS repository, CAST(NULL AS Nullable(String)) AS branch, \
             {NO_PULL_REQUEST_SQL}"
        ),
        WorkGrouping::Branch => {
            format!("line_repository AS repository, line_branch AS branch, {NO_PULL_REQUEST_SQL}")
        }
        WorkGrouping::PullRequest => {
            "pr_repository AS repository, pr_branch AS branch, pr_url AS pull_request_url, \
             any(pr_number) AS pull_request_number, any(pr_title) AS pull_request_title"
                .to_owned()
        }
    };
    let costs = BillingKind::ALL
        .map(|kind| {
            let kind = kind.as_str();
            format!(
                "sumIf(ifNull(cost_estimated_nano_usd, 0), billing_kind = '{kind}') \
                    AS {kind}_nano_usd"
            )
        })
        .join(", ");
    format!(
        "SELECT {keys}, uniqExact(tree_id) AS session_count, {costs}, \
            countIf(cost_estimated_nano_usd IS NULL) AS unpriced_line_count \
         FROM ({lines_with_pull_requests}) \
         WHERE empty({{repositories:Array(String)}}) \
            OR has(arrayMap(repository -> lower(repository), {{repositories:Array(String)}}), \
                line_repository) \
         GROUP BY repository, branch, pull_request_url \
         ORDER BY {ranking} DESC, repository, branch, pull_request_url \
         LIMIT {{limit:UInt32}}",
        ranking = ranking_sql(basis, "", "_nano_usd"),
    )
}
