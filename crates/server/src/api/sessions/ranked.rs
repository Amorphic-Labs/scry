//! The list selects roots by start and metadata. Its sort and displayed usage
//! cover their entire trees, including activity outside the selection window.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use scry_count::Sum;
use scry_feature_sessions::{RootRow, RootSortKey};
use scry_schema::{EventId, SessionId, TenantId};

use super::{
    App, ExactCost, PageRows, PageSize, Problem, RootCursor, RootOrder, RootPage, RootSort,
    SessionListItem, SortDirection, TokenCounts, refused_page_token, root_page_token, sessions,
};
use crate::counter::{Counted, UsageRead};

#[derive(Clone, Copy, Default)]
struct Usage {
    sum: Sum,
    cost: ExactCost,
    tools: u64,
}

impl Usage {
    fn amount(self, order: RootOrder) -> Option<u128> {
        match order.sort {
            RootSort::Cost if self.sum.cost.0 == 0 && self.sum.unpriced > 0 => None,
            RootSort::Cost => Some(self.cost.rank(order.cost_basis)[0]),
            RootSort::Tokens => Some(self.sum.tokens.into_iter().map(u128::from).sum()),
            RootSort::Tools => Some(self.tools.into()),
            _ => unreachable!("a usage sort"),
        }
    }

    fn tokens(self) -> TokenCounts {
        let [
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            output,
            cache_write_unspecified,
        ] = self.sum.tokens;
        TokenCounts {
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            cache_write_unspecified,
            output,
        }
    }
}

#[derive(Default)]
pub(super) struct Totals {
    own: BTreeMap<SessionId, Usage>,
    trees: BTreeMap<SessionId, Usage>,
}

impl Totals {
    fn read(counted: &Counted) -> Self {
        let mut totals = Self::default();
        // A lifetime includes every complete quarter. Reading its stored subtotals
        // avoids materializing and sorting the individual calls of every session.
        let sums = counted
            .table
            .sum_by(DateTime::<Utc>::MIN_UTC..DateTime::<Utc>::MAX_UTC, |cell| {
                Some((cell.session, counted.attribution(cell).billing_kind))
            });
        for ((id, billing), sum) in sums {
            let own = totals.own.entry(id).or_default();
            own.sum += sum;
            own.cost.add(billing, sum.cost);
        }
        for id in counted.table.sessions() {
            let usage = totals.own.entry(id).or_default();
            usage.tools = counted.table.tools(id);
            let tree = totals.trees.entry(counted.projects.root(id)).or_default();
            tree.tools += usage.tools;
            tree.sum += usage.sum;
            tree.cost.merge(usage.cost);
        }
        totals
    }

    fn tree(&self, id: SessionId) -> Usage {
        self.trees.get(&id).copied().unwrap_or_default()
    }

    pub(super) fn fill(&self, root: SessionId, item: &mut SessionListItem) -> Result<(), Problem> {
        let own = self.own.get(&root).copied().unwrap_or_default();
        let tree = self.tree(root);
        item.session.llm_call_count = own.sum.calls;
        item.session.tool_call_count = own.tools;
        item.session.tokens = own.tokens();
        item.session.cost_estimated_nano_usd = own.cost.nanos()?;
        item.session.unpriced_line_count = own.sum.unpriced;
        item.tree.llm_call_count = tree.sum.calls;
        item.tree.tool_call_count = tree.tools;
        item.tree.tokens = tree.tokens();
        item.tree.cost_estimated_nano_usd = tree.cost.nanos()?;
        item.tree.unpriced_line_count = tree.sum.unpriced;
        item.tree_cost_usd = Some(tree.cost);
        item.own_cost_usd = Some(own.cost);
        Ok(())
    }
}

/// Read metadata for all matching roots, then fetch full trees only for the selected page.
pub(super) async fn roots(
    app: &App,
    tenant: TenantId,
    page: &RootPage,
    after: Option<RootCursor>,
    size: PageSize,
) -> Result<(PageRows<RootRow>, Option<(Totals, UsageRead)>), Problem> {
    let order = page.order;
    let fetch = async |selection| {
        app.stores
            .clickhouse
            .fetch(&sessions::root_page(selection))
            .await
            .map_err(Problem::internal)
    };
    if !matches!(
        order.sort,
        RootSort::Cost | RootSort::Tokens | RootSort::Tools
    ) {
        if after.is_some_and(|c| matches!(c.key, RootSortKey::Counted { .. })) {
            return Err(refused_page_token());
        }
        let rows = fetch(page.clone()).await?;
        return Ok((
            size.rows(rows, |root| root_page_token(&root.cursor(page, tenant))),
            None,
        ));
    }
    let table = match after.as_ref().map(|cursor| &cursor.key) {
        // The cursor holds the last root's exact place, so a page whose count has expired, was
        // deleted or is another server's continues on the latest one.
        Some(RootSortKey::Counted { table, .. }) => Some(*table).filter(|&table| {
            app.counters
                .get(tenant)
                .is_some_and(|counter| counter.at(Some(table)).is_ok())
        }),
        Some(_) => return Err(refused_page_token()),
        None => None,
    };
    // shortcut: every matching root is read for each page, and the store's reader refuses more
    // than 200,000 rows. Keep roots' metadata with the count when a store nears that.
    let selection = RootPage::first(
        page.range,
        page.origin,
        page.filter.clone(),
        RootOrder::default(),
        page.as_of,
        u32::MAX,
    );
    let mut rows = fetch(selection).await?;
    let page = page.clone();
    let ((result, totals), read) =
        crate::metrics::counted::read(app, tenant, table, move |counted| {
            let totals = Totals::read(counted);
            let key = |running, value: Option<u128>, at, id: EventId| {
                let n = value.unwrap_or_default();
                let amount = if order.direction == SortDirection::Asc {
                    n
                } else {
                    u128::MAX - n
                };
                (
                    Reverse(order.running_first && running),
                    value.is_none(),
                    amount,
                    Reverse(at),
                    Reverse(id),
                )
            };
            let row_key = |row: &RootRow| {
                key(
                    row.is_running,
                    totals.tree(row.id).amount(order),
                    row.start,
                    row.id.into(),
                )
            };
            if let Some(RootCursor {
                position,
                is_running,
                key: RootSortKey::Counted { amount, .. },
                ..
            }) = after
            {
                let last = key(is_running, amount, position.at, position.id);
                rows.retain(|row| row_key(row) > last);
            }
            rows.sort_by_cached_key(row_key);
            let result = size.rows(rows, |row| {
                let mut cursor = row.cursor(&page, tenant);
                cursor.key = RootSortKey::Counted {
                    sort: order.sort,
                    table: counted.number,
                    amount: totals.tree(row.id).amount(order),
                };
                root_page_token(&cursor)
            });
            (result, totals)
        })
        .await?;
    Ok((result, Some((totals, read))))
}
