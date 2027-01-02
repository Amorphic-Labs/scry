//! Rank exact amounts before cutting a page. A continuation binds the count
//! and every choice except the page size.

use std::collections::{BTreeMap, BTreeSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};

use scry_count::{CellView, Cost, Sum};
use scry_feature_usage_cost as usage_cost;
use scry_query::TimeRange;
use scry_schema::{ModelId, SessionId, TenantId};
use scry_store::server::counter::PullRequest;
use serde::Serialize;
use utoipa::ToSchema;

use super::{
    CostByBillingKind, CostliestLimit, CostliestSessions, CostliestSessionsParams, SessionCost,
    SessionTreeCost, SpendBasis, WorkCost, WorkCosts, WorkCostsParams, WorkGroup, WorkGroupBy,
    WorkPullRequest,
};
use crate::api::usage_total::UsageTotalParams;
use crate::caller::Caller;
use crate::counter::{Counted, UsageRead};
use crate::metrics::{PageToken, page_token_problem};
use crate::{App, Problem, metrics};

#[cfg(test)]
mod tests;

/// A quarter hour in nanoseconds, the span of a count's subtotals.
const QUARTER: i64 = 900_000_000_000;

/// Exact estimates in dollars. Sum these fields before rounding for display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ExactCost {
    #[schema(value_type = String)]
    pub(crate) included: Cost,
    #[schema(value_type = String)]
    pub(crate) overflow: Cost,
    #[schema(value_type = String)]
    pub(crate) metered: Cost,
    #[schema(value_type = String)]
    pub(crate) unknown: Cost,
}

impl ExactCost {
    pub(crate) fn add(&mut self, billing: &str, cost: Cost) {
        match billing {
            "included" => self.included += cost,
            "overflow" => self.overflow += cost,
            "metered" => self.metered += cost,
            _ => self.unknown += cost,
        }
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.included += other.included;
        self.overflow += other.overflow;
        self.metered += other.metered;
        self.unknown += other.unknown;
    }

    pub(crate) fn rank(self, basis: scry_query::SpendBasis) -> [u128; 3] {
        let spent = self.overflow.0 + self.metered.0;
        let plan = self.included.0;
        let unknown = self.unknown.0;
        match basis {
            scry_query::SpendBasis::Total => [spent + plan + unknown, spent, plan],
            scry_query::SpendBasis::Spent => [spent, plan, unknown],
            scry_query::SpendBasis::PlanValue => [plan, spent, unknown],
        }
    }

    /// The existing numeric fields are display values. Only convert after grouping.
    pub(crate) fn nanos(self) -> Result<CostByBillingKind, Problem> {
        let nano = |cost: Cost| u64::try_from(cost.nano_usd()).map_err(Problem::internal);
        Ok(CostByBillingKind {
            included: nano(self.included)?,
            overflow: nano(self.overflow)?,
            metered: nano(self.metered)?,
            unknown: nano(self.unknown)?,
        })
    }
}

/// Which rows this response includes from the full ranking.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct RankingPage {
    /// Decimal count identifier shared with the figures and total.
    pub(crate) table: String,
    /// Exact costs across all matching groups.
    pub(crate) total_usd: ExactCost,
    /// Exact costs of groups outside this page, including earlier pages.
    pub(crate) omitted_usd: ExactCost,
    /// Repeat the same query with this token for the next page.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
}

struct Ranking {
    filters: UsageTotalParams,
    range: TimeRange,
    basis: SpendBasis,
    limit: usize,
    token: PageToken,
}

impl Ranking {
    fn new(
        app: &App,
        tenant: TenantId,
        range: TimeRange,
        basis: SpendBasis,
        limit: u32,
        group: &str,
        pairs: Vec<(String, String)>,
    ) -> Result<Self, Problem> {
        let mut page = None;
        let mut selection = Vec::new();
        for (key, value) in pairs {
            match key.as_str() {
                "page_token" => metrics::set_once(&mut page, &key, value)?,
                "rank_by" | "tree" | "limit" | "group_by" => (),
                "bucket" => return Err(metrics::invalid("a ranking has no buckets".to_owned())),
                _ => selection.push((key, value)),
            }
        }
        let mut filters = UsageTotalParams::parse(selection, &app.time_zones)?;
        let table = filters.table.take();
        let mut hasher = DefaultHasher::new();
        (
            tenant,
            range,
            scry_query::SpendBasis::from(basis).as_str(),
            group,
            &filters,
        )
            .hash(&mut hasher);
        let query_hash = hasher.finish();
        let token = if let Some(text) = page {
            let token: PageToken = text.parse().map_err(|_| page_token_problem())?;
            if token.query_hash != query_hash
                || token.table.is_none()
                || token.offset == 0
                || (table.is_some() && table != token.table)
            {
                return Err(page_token_problem());
            }
            token
        } else {
            PageToken {
                offset: 0,
                query_hash,
                table,
            }
        };
        Ok(Self {
            filters,
            range,
            basis,
            limit: limit as usize,
            token,
        })
    }

    fn page<T>(
        &self,
        number: u64,
        mut rows: Vec<T>,
        cost: impl Fn(&T) -> ExactCost,
    ) -> Result<(Vec<T>, RankingPage), Problem> {
        // The input map is in tie-break order. Stable sorting preserves it.
        rows.sort_by_key(|row| std::cmp::Reverse(cost(row).rank(self.basis.into())));
        let start = usize::try_from(self.token.offset).map_err(|_| page_token_problem())?;
        if start != 0 && start >= rows.len() {
            return Err(page_token_problem());
        }
        let end = (start + self.limit).min(rows.len());
        let mut total_usd = ExactCost::default();
        let mut omitted_usd = ExactCost::default();
        for (i, row) in rows.iter().enumerate() {
            total_usd.merge(cost(row));
            if !(start..end).contains(&i) {
                omitted_usd.merge(cost(row));
            }
        }
        let next_page_token = (end < rows.len()).then(|| {
            PageToken {
                offset: end as u64,
                table: Some(number),
                ..self.token
            }
            .to_string()
        });
        Ok((
            rows.drain(start..end).collect(),
            RankingPage {
                table: number.to_string(),
                total_usd,
                omitted_usd,
                next_page_token,
            },
        ))
    }
}

#[derive(Default)]
struct Spend<'a> {
    sum: Sum,
    cost: ExactCost,
    own: ExactCost,
    models: BTreeMap<Option<ModelId>, ExactCost>,
    children: BTreeSet<SessionId>,
    harness: &'a str,
}

impl Ranking {
    fn rebuild(
        &self,
        counted: &Counted,
        id: SessionId,
        children: &BTreeSet<SessionId>,
    ) -> ExactCost {
        let mut rebuild = ExactCost::default();
        let members = std::iter::once(id).chain(children.iter().copied());
        usage_cost::visit_requests(&counted.table, members, self.range, |lines, missed| {
            if !missed {
                return;
            }
            for part in lines {
                let class = counted.attribution(part.cell);
                if class.harness == "claude-code"
                    && self.filters.matches(counted, part.cell)
                    && let Some(cost) = part.cache_write_cost
                {
                    rebuild.add(class.billing_kind, cost);
                }
            }
        });
        rebuild
    }

    fn sessions(&self, counted: &Counted, tree: bool) -> Result<CostliestSessions, Problem> {
        let mut groups = BTreeMap::<_, Spend>::new();
        let sums = counted
            .table
            .sum_by(self.range.start()..self.range.end(), |cell| {
                self.filters.matches(counted, cell).then(|| {
                    let class = counted.attribution(cell);
                    (
                        cell.session,
                        cell.model.clone(),
                        class.harness,
                        class.billing_kind,
                    )
                })
            });
        for ((session, model, harness, billing), sum) in sums {
            let id = if tree {
                counted.projects.root(session)
            } else {
                session
            };
            let spend = groups.entry(id).or_default();
            spend.harness = harness;
            spend.sum += sum;
            spend.cost.add(billing, sum.cost);
            spend
                .models
                .entry(model)
                .or_default()
                .add(billing, sum.cost);
            if id == session {
                spend.own.add(billing, sum.cost);
            } else {
                spend.children.insert(session);
            }
        }
        let (rows, page) = self.page(counted.number, groups.into_iter().collect(), |(_, s)| {
            s.cost
        })?;
        let items = rows
            .into_iter()
            .map(|(id, spend)| {
                let detail = if tree {
                    let rebuild = self.rebuild(counted, id, &spend.children);
                    Some(SessionTreeCost {
                        own_cost_estimated_nano_usd: spend.own.nanos()?,
                        own_cost_usd: spend.own,
                        child_session_count: spend.children.len() as u64,
                        compaction_count: 0,
                        context_peak_tokens: None,
                        context_window_tokens: None,
                        cache_rebuild_nano_usd: rebuild.nanos()?,
                        cache_rebuild_usd: rebuild,
                    })
                } else {
                    None
                };
                let token_count = spend.sum.tokens.iter().sum::<u64>();
                let model = spend
                    .models
                    .into_iter()
                    .max_by_key(|(_, cost)| cost.rank(self.basis.into()))
                    .and_then(|(model, _)| model);
                Ok(SessionCost {
                    session_id: id.to_string(),
                    is_deleted: false,
                    harness: counted
                        .harnesses
                        .get(&id)
                        .map_or(spend.harness, AsRef::as_ref)
                        .to_owned(),
                    title: None,
                    first_prompt: None,
                    cwd: None,
                    model: model.map_or_else(String::new, |m| m.as_str().to_owned()),
                    turn_count: 0,
                    llm_call_count: spend.sum.calls,
                    token_count,
                    new_token_count: token_count - spend.sum.tokens[1],
                    cost_estimated_nano_usd: spend.cost.nanos()?,
                    cost_usd: spend.cost,
                    unpriced_line_count: spend.sum.unpriced,
                    tree: detail,
                })
            })
            .collect::<Result<_, Problem>>()?;
        Ok(CostliestSessions { page, items })
    }
}

/// Fill presentation fields only after selecting the winning sessions. Facts
/// can be missing for a new session or one whose usage alone was retained.
pub(super) async fn sessions(
    app: &App,
    caller: Caller,
    params: CostliestSessionsParams,
    range: TimeRange,
    pairs: Vec<(String, String)>,
) -> Result<(CostliestSessions, UsageRead), Problem> {
    let tenant = app.reader_tenant(caller).await?;
    let query = Ranking::new(
        app,
        tenant,
        range,
        params.rank_by,
        params.limit.map_or(8, CostliestLimit::get),
        if params.tree { "tree" } else { "session" },
        pairs,
    )?;
    let (page, read) = metrics::counted::read(app, tenant, query.token.table, move |counted| {
        query.sessions(counted, params.tree)
    })
    .await?;
    let mut page = page?;
    // A purge can leave facts in the store after the deletion is listed.
    let mut ids = Vec::new();
    for item in &mut page.items {
        let id = item.session_id.parse().map_err(Problem::internal)?;
        item.is_deleted = app.deletions.get(id).is_some();
        if !item.is_deleted {
            ids.push(item.session_id.clone());
        }
    }
    if !ids.is_empty() {
        let facts = app
            .stores
            .clickhouse
            .fetch(&usage_cost::ranked_facts(ids.into_boxed_slice()))
            .await
            .map_err(Problem::internal)?;
        for fact in facts {
            if let Some(row) = page
                .items
                .iter_mut()
                .find(|s| s.session_id == fact.session_id)
            {
                row.title = fact.title;
                row.cwd = fact.cwd;
                row.turn_count = fact.turn_count;
                if let Some(tree) = &mut row.tree {
                    tree.compaction_count = fact.compaction_count;
                    tree.context_peak_tokens = fact.context_peak_tokens;
                    tree.context_window_tokens = fact.context_window_tokens;
                }
            }
        }
    }
    Ok((page, read))
}

#[derive(Default)]
struct WorkSpend {
    cost: ExactCost,
    unpriced: u64,
    roots: BTreeSet<SessionId>,
}

// ClickHouse breaks equal spends by repository, branch and URL, nulls last.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group<'a> {
    Repository(Result<&'a str, ()>),
    Branch(Result<&'a str, ()>, Result<&'a str, ()>),
    PullRequest(&'a str, &'a str, &'a PullRequest),
    NoPullRequest,
}

impl Group<'_> {
    fn owned(self) -> WorkGroup {
        match self {
            Self::Repository(repo) => WorkGroup::Repository {
                repository: repo.ok().map(str::to_owned),
            },
            Self::Branch(repo, branch) => WorkGroup::Branch {
                repository: repo.ok().map(str::to_owned),
                branch: branch.ok().map(str::to_owned),
            },
            Self::PullRequest(repository, branch, pr) => WorkGroup::PullRequest {
                repository: repository.to_owned(),
                branch: branch.to_owned(),
                pull_request: WorkPullRequest {
                    url: pr.url.clone(),
                    number: pr.number,
                    title: pr.title.clone(),
                },
            },
            Self::NoPullRequest => WorkGroup::NoPullRequest,
        }
    }
}

impl Ranking {
    fn work(&self, counted: &Counted, by: WorkGroupBy) -> Result<WorkCosts, Problem> {
        let projects = &counted.projects;
        let group = |root, at| {
            let checkout = projects.members.get(&root);
            let repo = checkout.and_then(|p| p.repository.as_deref());
            let branch = || checkout.and_then(|p| p.branch_at(at));
            match by {
                WorkGroupBy::Repository => Group::Repository(repo.ok_or(())),
                WorkGroupBy::Branch => Group::Branch(repo.ok_or(()), branch().ok_or(())),
                WorkGroupBy::PullRequest => repo
                    .zip(branch())
                    .and_then(|(r, b)| {
                        Some(Group::PullRequest(r, b, projects.pull_request(r, b, at)?))
                    })
                    .unwrap_or(Group::NoPullRequest),
            }
        };
        // The one group of a quarter hour, or none when its lines can differ: a branch moved,
        // or a pull request was linked, within it.
        let settled = |cell: &CellView, root| {
            let from = cell.quarter * QUARTER;
            let to = from + QUARTER - 1;
            let moves = by != WorkGroupBy::Repository
                && projects
                    .members
                    .get(&root)
                    .is_some_and(|p| p.moves_between(from, to));
            let first = group(root, from);
            (!moves && first == group(root, to)).then_some(first)
        };
        let range = self.range.start()..self.range.end();
        let whole = counted.table.sum_by(range.clone(), |cell| {
            let root = projects.root(cell.session);
            self.filters.matches(counted, cell).then_some(())?;
            Some((
                root,
                settled(cell, root)?,
                counted.attribution(cell).billing_kind,
            ))
        });
        let mut groups = BTreeMap::<_, WorkSpend>::new();
        let mut add = |root, key, billing, sum: Sum| {
            let spend = groups.entry(key).or_default();
            spend.roots.insert(root);
            spend.cost.add(billing, sum.cost);
            spend.unpriced += sum.unpriced;
        };
        for ((root, key, billing), sum) in whole {
            add(root, key, billing, sum);
        }
        for lines in counted.table.cells_in(range.clone()) {
            let mut lines = lines.peekable();
            let Some(first) = lines.peek() else { continue };
            let cell = first.cell;
            let root = projects.root(cell.session);
            if !self.filters.matches(counted, cell) || settled(cell, root).is_some() {
                continue;
            }
            let billing = counted.attribution(cell).billing_kind;
            for line in lines.filter(|l| range.contains(&l.at)) {
                let at = line.at.timestamp_nanos_opt().expect("a stored instant");
                add(root, group(root, at), billing, line.sum);
            }
        }
        let (rows, page) = self.page(counted.number, groups.into_iter().collect(), |(_, s)| {
            s.cost
        })?;
        let items = rows
            .into_iter()
            .map(|(key, spend)| {
                Ok(WorkCost {
                    group: key.owned(),
                    session_count: spend.roots.len() as u64,
                    cost_estimated_nano_usd: spend.cost.nanos()?,
                    cost_usd: spend.cost,
                    unpriced_line_count: spend.unpriced,
                })
            })
            .collect::<Result<_, Problem>>()?;
        Ok(WorkCosts {
            items,
            is_truncated: page.next_page_token.is_some(),
            page,
        })
    }
}

pub(crate) async fn work(
    app: &App,
    caller: Caller,
    params: WorkCostsParams,
    range: TimeRange,
    pairs: Vec<(String, String)>,
) -> Result<(WorkCosts, UsageRead), Problem> {
    let tenant = app.reader_tenant(caller).await?;
    let group = match params.group_by {
        WorkGroupBy::Repository => "repository",
        WorkGroupBy::Branch => "branch",
        WorkGroupBy::PullRequest => "pull_request",
    };
    let query = Ranking::new(
        app,
        tenant,
        range,
        params.rank_by,
        params.limit.map_or(10, CostliestLimit::get),
        group,
        pairs,
    )?;
    let (page, read) = metrics::counted::read(app, tenant, query.token.table, move |counted| {
        query.work(counted, params.group_by)
    })
    .await?;
    Ok((page?, read))
}
