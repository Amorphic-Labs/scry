//! Each tenant has one writer. Scans merge into the next batch while it counts.
//! Readers hold an immutable table and never wait for a store read or a recount.

mod copies;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use scry_count::{
    CallFacts, CallList, CallTable, CatalogPrice, ClassId, JoinError, PriceBook, PriceEntry,
    PriceKind, PriceRow,
};
use scry_feature_usage_cost as usage;
use scry_schema::{CallCopyRow, CoreRow, CoreTable, SessionId, TableRows, TenantId};
use scry_store::server::counter::{CallClass, Holders, Projects, UsageState};
use scry_store::{ClickHouseError, IDS_PER_QUERY, Postgres, PostgresError, PostgresQueryError};
use thiserror::Error;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::instrument;

use self::copies::Batch;
pub(crate) use self::copies::CopyError;
use crate::normalize::run_off_workers;
use crate::{Problem, ProblemKind, Stores};

const KEEP: Duration = Duration::from_mins(5);

#[expect(
    clippy::disallowed_methods,
    reason = "publication expiry and wakeups use monotonic time"
)]
fn monotonic_now() -> Instant {
    Instant::now()
}

#[derive(Clone, Default)]
pub(crate) struct Counters {
    tenants: Arc<RwLock<BTreeMap<TenantId, Arc<Counter>>>>,
    enabled: bool,
}

/// The selected count outlives aggregation. Check its lifetime again once the
/// complete answer is ready, including any encoding for the caller.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UsageRead {
    tenant: TenantId,
    pub(crate) number: u64,
    pinned: bool,
}

impl UsageRead {
    pub(crate) fn start(
        app: &crate::App,
        tenant: TenantId,
        table: Option<u64>,
    ) -> Result<(Arc<Counted>, Self), Problem> {
        let counter = app
            .counters
            .get(tenant)
            .ok_or_else(|| Problem::busy("Usage is loading.".into(), Duration::from_secs(1)))?;
        let counted = counter.at(table)?;
        let read = Self {
            tenant,
            number: counted.number,
            pinned: table.is_some(),
        };
        Ok((counted, read))
    }

    pub(crate) async fn check(self, app: &crate::App) -> Result<bool, Problem> {
        let state = app
            .stores
            .postgres
            .usage_state(self.tenant)
            .await
            .map_err(Problem::internal)?;
        let counter = app.counters.get(self.tenant).ok_or_else(table_gone)?;
        Ok(counter.check_read(self.number, self.pinned, state.as_ref())? || counter.is_pending())
    }
}

/// A count and the dimensions in force when it was made.
#[derive(Debug)]
pub(crate) struct Counted {
    pub(crate) number: u64,
    pub(crate) table: CallTable,
    pub(crate) aborted: Arc<Vec<(i64, String)>>,
    pub(crate) classes: BTreeMap<ClassId, CallClass>,
    pub(crate) harnesses: Arc<BTreeMap<SessionId, Box<str>>>,
    pub(crate) projects: Arc<Projects>,
}

#[derive(Default)]
struct Tables {
    current: Option<Arc<Counted>>,
    recent: VecDeque<(Instant, Arc<Counted>)>,
    // A deletion during a recount also invalidates the count still being built.
    deletions: u64,
    changes: Changes,
    counting: bool,
    /// Whether the last count failed, so the current one is older than it should be.
    has_failed: bool,
    state: Option<UsageState>,
    // The last store revision for which this process received the changes in order.
    joined: i64,
}

#[derive(Default)]
struct Changes {
    reload: BTreeSet<SessionId>,
    facts: BTreeSet<SessionId>,
    prices: bool,
    identities: bool,
    repositories: bool,
}

impl Changes {
    fn is_empty(&self) -> bool {
        self.reload.is_empty()
            && self.facts.is_empty()
            && !self.prices
            && !self.identities
            && !self.repositories
    }
}

#[derive(Default)]
pub(crate) struct Counter {
    removed: CancellationToken,
    // Only blocking workers lock the batch. No store operation runs under either lock.
    batch: Mutex<Batch>,
    tables: Mutex<Tables>,
}

#[derive(Default)]
pub(crate) struct ScanInput {
    pub(crate) copies: Vec<CallCopyRow>,
    aborted: BTreeSet<(TenantId, SessionId)>,
}

impl Counters {
    pub(crate) async fn for_stores(stores: &Stores) -> Result<Self, crate::ServerError> {
        Ok(Self::new(
            stores
                .postgres
                .fetch_tenants()
                .await
                .map_err(crate::ServerError::CountTenants)?,
        ))
    }

    pub(crate) fn new(tenants: Vec<TenantId>) -> Self {
        Self {
            tenants: Arc::new(RwLock::new(
                tenants
                    .into_iter()
                    .map(|tenant| (tenant, Arc::default()))
                    .collect(),
            )),
            enabled: true,
        }
    }

    pub(crate) fn get(&self, tenant: TenantId) -> Option<Arc<Counter>> {
        self.tenants
            .read()
            .expect("tenant update panicked")
            .get(&tenant)
            .cloned()
    }

    fn reconcile(&self, tenants: Vec<TenantId>) -> Vec<(TenantId, Arc<Counter>)> {
        let mut counters = self.tenants.write().expect("tenant update panicked");
        let mut added = Vec::new();
        let active: BTreeSet<_> = tenants.into_iter().collect();
        counters.retain(|tenant, counter| {
            if active.contains(tenant) {
                return true;
            }
            counter.removed.cancel();
            false
        });
        for tenant in active {
            counters.entry(tenant).or_insert_with(|| {
                let counter = Arc::default();
                added.push((tenant, Arc::clone(&counter)));
                counter
            });
        }
        added
    }

    pub(crate) fn spawn(
        &self,
        stores: &Arc<Stores>,
        feeds: &watch::Sender<usize>,
        tracker: &TaskTracker,
        cancel: &CancellationToken,
    ) {
        let counters = self.clone();
        let stores = Arc::clone(stores);
        let feeds = feeds.subscribe();
        let workers = tracker.clone();
        let cancel = cancel.clone();
        tracker.spawn(async move {
            let mut added: Vec<_> = counters
                .tenants
                .read()
                .expect("tenant update panicked")
                .iter()
                .map(|(&id, counter)| (id, Arc::clone(counter)))
                .collect();
            loop {
                for (tenant, counter) in added {
                    workers.spawn(counter.run(
                        tenant,
                        Arc::clone(&stores),
                        feeds.clone(),
                        cancel.clone(),
                    ));
                }
                let Some(tenants) = cancel
                    .run_until_cancelled(async {
                        tokio::time::sleep(Duration::from_secs(15)).await;
                        stores.postgres.fetch_tenants().await
                    })
                    .await
                else {
                    break;
                };
                added = match tenants {
                    Ok(tenants) => counters.reconcile(tenants),
                    Err(error) => {
                        tracing::warn!(%error, "cannot update usage tenants");
                        Vec::new()
                    }
                };
            }
        });
    }

    /// Save the count's inputs before the insert takes the rows.
    pub(crate) fn input(&self, tables: &[TableRows]) -> ScanInput {
        if !self.enabled {
            return ScanInput::default();
        }
        let aborted = tables
            .iter()
            .filter(|rows| rows.table() == CoreTable::Error)
            .flat_map(TableRows::rows)
            .filter_map(|row| match row {
                CoreRow::Error(error) if error.is_cost_unknown => {
                    Some((error.header.tenant_id, error.session_id))
                }
                _ => None,
            })
            .collect();
        let copies = tables
            .iter()
            .filter(|rows| rows.table() == CoreTable::CallCopy)
            .flat_map(TableRows::rows)
            .filter_map(|row| match row {
                CoreRow::CallCopy(copy) => Some((**copy).clone()),
                _ => None,
            })
            .collect();
        ScanInput { copies, aborted }
    }

    /// Join everything the pass stored, including rows that landed on a failed first try.
    pub(crate) async fn join(
        &self,
        postgres: &Postgres,
        ScanInput {
            mut copies,
            aborted,
        }: ScanInput,
        replaying: BTreeSet<(TenantId, SessionId)>,
    ) -> Result<(), CopyError> {
        if copies.is_empty() && aborted.is_empty() {
            return Ok(());
        }
        let counters = self.clone();
        let changed = run_off_workers(move || {
            let mut changed = BTreeMap::new();
            copies.sort_unstable_by_key(|row| {
                (
                    row.header.tenant_id,
                    row.session_id,
                    row.source_id,
                    row.part,
                )
            });
            let mut rows = copies.into_iter().peekable();
            while let Some(first) = rows.peek() {
                let tenant = first.header.tenant_id;
                let Some(counter) = counters.get(tenant) else {
                    while rows.next_if(|row| row.header.tenant_id == tenant).is_some() {}
                    changed.insert(tenant, None);
                    continue;
                };
                let mut joined = Vec::new();
                let mut batch = counter.batch.lock().expect("a scan worker panicked");
                while let Some(first) = rows.peek().filter(|row| row.header.tenant_id == tenant) {
                    let session = first.session_id;
                    let mut holder = Vec::new();
                    while let Some(row) = rows
                        .next_if(|row| row.header.tenant_id == tenant && row.session_id == session)
                    {
                        holder.push(row);
                    }
                    if !replaying.contains(&(tenant, session)) {
                        copies::join(&mut batch, holder)?;
                        joined.push(session);
                    }
                }
                if !joined.is_empty() {
                    counter.facts_changed(joined.into_iter());
                    drop(batch);
                    changed.insert(tenant, Some(counter));
                }
            }
            // An aborted request has no copy. Its coverage still changes on every server.
            for &(tenant, session) in aborted.difference(&replaying) {
                let local = changed
                    .entry(tenant)
                    .or_insert_with(|| counters.get(tenant));
                if let Some(counter) = local {
                    counter.reload(&[session]);
                }
            }
            Ok::<_, CopyError>(changed)
        })
        .await?;
        for (tenant, counter) in changed {
            self.advance(postgres, tenant, counter.as_deref()).await?;
        }
        Ok(())
    }

    /// A peer may already serve a new tenant before this server discovers it. Always
    /// record the write, but only credit a local counter that received the batch.
    pub(crate) async fn advance(
        &self,
        postgres: &Postgres,
        tenant: TenantId,
        joined: Option<&Counter>,
    ) -> Result<(), PostgresError> {
        if !self.enabled {
            return Ok(());
        }
        if let (Some(revision), Some(counter)) = (postgres.advance_usage(tenant).await?, joined) {
            let mut tables = counter.tables.lock().expect("counter panicked");
            if revision == tables.joined + 1 {
                tables.joined = revision;
            }
        }
        Ok(())
    }
}

impl Counter {
    /// Keep old readings out of the next table, even if they had more tokens.
    pub(crate) fn reload(&self, sessions: &[SessionId]) {
        self.tables
            .lock()
            .expect("counter panicked")
            .changes
            .reload
            .extend(sessions);
    }

    /// Deletion also removes identities that might be shared across sessions.
    pub(crate) async fn invalidate(&self) {
        let old = {
            let mut tables = self.tables.lock().expect("counter panicked");
            tables.deletions += 1;
            (tables.current.take(), std::mem::take(&mut tables.recent))
        };
        run_off_workers(move || drop(old)).await;
    }

    pub(crate) fn facts_changed(&self, sessions: impl Iterator<Item = SessionId>) {
        self.tables
            .lock()
            .expect("counter panicked")
            .changes
            .facts
            .extend(sessions);
    }

    pub(crate) fn repositories_changed(&self) {
        self.tables
            .lock()
            .expect("counter panicked")
            .changes
            .repositories = true;
    }

    pub(crate) fn prices_changed(&self) {
        self.tables.lock().expect("counter panicked").changes.prices = true;
    }

    pub(crate) fn identities_changed(&self) {
        self.tables
            .lock()
            .expect("counter panicked")
            .changes
            .identities = true;
    }

    /// A pinned read never falls forward to a newer count.
    pub(crate) fn at(&self, number: Option<u64>) -> Result<Arc<Counted>, Problem> {
        let tables = self.tables.lock().expect("counter panicked");
        let Some(number) = number else {
            return tables.current.clone().ok_or_else(|| {
                Problem::busy(
                    "The first usage count is loading.".into(),
                    Duration::from_secs(1),
                )
            });
        };
        tables.at(number).cloned()
    }

    pub(crate) fn is_pending(&self) -> bool {
        let tables = self.tables.lock().expect("counter panicked");
        tables.counting || !tables.changes.is_empty()
    }

    pub(crate) fn has_failed(&self) -> bool {
        self.tables.lock().expect("counter panicked").has_failed
    }

    /// Recheck the selected number after the read. Even a pinned read must observe
    /// purges on other servers, and an old table must never claim to be caught up.
    pub(crate) fn check_read(
        &self,
        number: u64,
        pinned: bool,
        state: Option<&UsageState>,
    ) -> Result<bool, Problem> {
        let tables = self.tables.lock().expect("counter panicked");
        tables.at(number)?;
        if !tables.can_serve(state) {
            return Err(if pinned {
                table_gone()
            } else {
                Problem::busy("Usage is reloading.".into(), Duration::from_secs(1))
            });
        }
        Ok(tables
            .current
            .as_ref()
            .is_none_or(|current| current.number != number)
            || tables.state.as_ref() != state)
    }

    async fn run(
        self: Arc<Self>,
        tenant: TenantId,
        stores: Arc<Stores>,
        mut feeds: watch::Receiver<usize>,
        cancel: CancellationToken,
    ) {
        let mut inputs = Inputs::default();
        'running: loop {
            let started = monotonic_now();
            let counter = Arc::clone(&self);
            let stores = Arc::clone(&stores);
            inputs = run_off_workers(move || {
                // RowBinary decoding and list construction run on the same worker as the count.
                let result = tokio::runtime::Handle::current().block_on(counter.refresh(
                    &stores,
                    tenant,
                    &mut inputs,
                ));
                if let Err(error) = result {
                    tracing::warn!(%tenant, %error, "cannot count usage");
                    let mut tables = counter.tables.lock().expect("counter panicked");
                    tables.counting = true;
                    tables.has_failed = true;
                    drop(tables);
                    // The stores include every drained batch. Start over on the next tick.
                    inputs = Inputs::default();
                }
                inputs
            })
            .await;
            loop {
                let wait = if *feeds.borrow_and_update() == 0 {
                    15
                } else {
                    1
                };
                tokio::select! {
                    // A count can take longer than the wait. Then the next one is due as well, and
                    // the stop has to win.
                    biased;
                    () = cancel.cancelled() => break 'running,
                    () = self.removed.cancelled() => break 'running,
                    changed = feeds.changed() => if changed.is_err() { break 'running },
                    () = tokio::time::sleep_until(started + Duration::from_secs(wait)) => break,
                }
            }
        }
        run_off_workers(move || drop((inputs, self))).await;
    }

    #[instrument(skip_all, fields(%tenant))]
    async fn refresh(
        &self,
        stores: &Stores,
        tenant: TenantId,
        inputs: &mut Inputs,
    ) -> Result<(), CountError> {
        let Some(state) = stores
            .postgres
            .usage_state(tenant)
            .await?
            .filter(|s| s.purge.is_some())
        else {
            self.invalidate().await;
            *inputs = Inputs::default();
            return Ok(());
        };
        let mut expired = Vec::new();
        let (batch, changes, previous, deletions, reload) = {
            let mut batch = self.batch.lock().expect("a scan worker panicked");
            let mut tables = self.tables.lock().expect("counter panicked");
            let now = monotonic_now();
            while tables
                .recent
                .front()
                .is_some_and(|(until, _)| *until <= now)
            {
                if let Some((_, old)) = tables.recent.pop_front() {
                    expired.push(old);
                }
            }
            if !tables.can_serve(Some(&state)) {
                tables.deletions += 1;
                expired.extend(tables.recent.drain(..).map(|(_, old)| old));
                expired.extend(tables.current.take());
                tables.joined = state.revision;
            }
            if tables.current.is_some()
                && inputs.prices.is_some()
                && tables.changes.is_empty()
                && tables.state.as_ref() == Some(&state)
            {
                return Ok(());
            }
            if let Some(old) = &tables.state {
                let prices = old.prices != state.prices;
                let identities = old.identities != state.identities;
                tables.changes.prices |= prices;
                tables.changes.identities |= identities;
            }
            let reload = state.revision > tables.joined;
            tables.joined = tables.joined.max(state.revision);
            tables.counting = true;
            (
                std::mem::take(&mut *batch),
                std::mem::take(&mut tables.changes),
                tables.current.clone(),
                tables.deletions,
                reload,
            )
        };
        drop(expired);
        // A replay replaces copies and clears derived facts in separate writes.
        // Share the monitor readers' lock only while taking those inputs.
        let reading = stores.postgres.lock_monitor_run().await?;
        if reload || previous.is_none() || inputs.prices.is_none() {
            *inputs = Inputs::load(stores, tenant).await?;
        } else {
            inputs.update(stores, tenant, batch, changes).await?;
        }
        reading.release().await?;
        let mut table = inputs.count();
        if let Some(previous) = &previous {
            table.reuse(&previous.table);
        }
        // The durable sequence also orders counts across restarts and backwards clock changes.
        let number = stores.postgres.draw_generation().await?;
        let counted = Arc::new(Counted {
            number,
            table,
            aborted: Arc::clone(&inputs.aborted),
            classes: inputs
                .classes
                .iter()
                .map(|(class, &id)| (id, class.clone()))
                .collect(),
            harnesses: Arc::clone(&inputs.harnesses),
            projects: Arc::clone(&inputs.projects),
        });
        let latest = stores.postgres.usage_state(tenant).await?;
        if latest.as_ref().is_some_and(|s| same_lifetime(s, &state)) {
            self.publish(counted, deletions, Some(state));
        } else {
            self.invalidate().await;
        }
        Ok(())
    }

    fn publish(&self, counted: Arc<Counted>, deletions: u64, state: Option<UsageState>) {
        let mut tables = self.tables.lock().expect("counter panicked");
        if tables.deletions == deletions {
            if let Some(old) = tables.current.replace(counted) {
                tables.recent.push_back((monotonic_now() + KEEP, old));
            }
            tables.counting = false;
            tables.has_failed = false;
            tables.state = state;
        }
    }
}

fn table_gone() -> Problem {
    Problem::detailed(
        ProblemKind::TableGone,
        "Read the latest usage without `table`, then refresh the view with the returned number."
            .into(),
    )
}

fn same_lifetime(old: &UsageState, new: &UsageState) -> bool {
    old.created_at == new.created_at && old.purge.is_some() && old.purge == new.purge
}

impl Tables {
    fn at(&self, number: u64) -> Result<&Arc<Counted>, Problem> {
        let now = monotonic_now();
        self.current
            .iter()
            .chain(
                self.recent
                    .iter()
                    .filter(|(until, _)| *until > now)
                    .map(|(_, count)| count),
            )
            .find(|count| count.number == number)
            .ok_or_else(table_gone)
    }

    fn can_serve(&self, state: Option<&UsageState>) -> bool {
        self.state
            .as_ref()
            .zip(state)
            .is_some_and(|(old, new)| same_lifetime(old, new))
    }
}

#[derive(Debug, Error)]
enum CountError {
    #[error("cannot read the holders")]
    Load(#[from] ClickHouseError),
    #[error("cannot join call lists")]
    Join(#[from] JoinError),
    #[error("cannot read prices")]
    Prices(#[from] PostgresQueryError),
    #[error("cannot read the usage state or number the count")]
    Number(#[from] PostgresError),
}

#[derive(Default)]
pub(crate) struct Inputs {
    prices: Option<PriceBook>,
    aborted: Arc<Vec<(i64, String)>>,
    lists: BTreeMap<SessionId, Arc<CallList>>,
    classes: BTreeMap<CallClass, ClassId>,
    harnesses: Arc<BTreeMap<SessionId, Box<str>>>,
    projects: Arc<Projects>,
}

impl Inputs {
    fn count(&self) -> CallTable {
        let links = self
            .classes
            .iter()
            .map(|(class, &id)| {
                (
                    id,
                    scry_count::LinkedModel {
                        model: class.call_model.clone(),
                        speed: class.speed,
                        service_tier: class.service_tier.clone(),
                    },
                )
            })
            .collect();
        scry_count::count_with_links(
            &self.lists.values().cloned().collect::<Vec<_>>(),
            self.prices.as_ref().expect("prices loaded"),
            &links,
        )
    }

    #[cfg(test)]
    pub(crate) async fn tick(&mut self, app: &crate::App, tenant: TenantId) -> Arc<Counted> {
        let counter = app.counters.get(tenant).expect("configured tenant");
        counter
            .refresh(&app.stores, tenant, self)
            .await
            .expect("counts usage");
        counter.at(None).expect("a table")
    }

    async fn load(stores: &Stores, tenant: TenantId) -> Result<Self, CountError> {
        let mut inputs = Self {
            aborted: Arc::new(stores.clickhouse.aborted_requests(tenant).await?),
            prices: Some(load_prices(stores, tenant).await?),
            projects: Arc::new(stores.clickhouse.read_call_projects(tenant).await?),
            ..Self::default()
        };
        inputs.replace(stores, tenant, Holders::All).await?;
        inputs.load_facts(stores, tenant, Holders::All).await?;
        Ok(inputs)
    }

    async fn update(
        &mut self,
        stores: &Stores,
        tenant: TenantId,
        batch: Batch,
        mut changes: Changes,
    ) -> Result<(), CountError> {
        for (session, holder) in batch {
            if !changes.reload.contains(&session) {
                if !self.harnesses.contains_key(&session) {
                    Arc::make_mut(&mut self.harnesses).insert(session, holder.harness);
                }
                Arc::make_mut(
                    self.lists
                        .entry(session)
                        .or_insert_with(|| Arc::new(CallList::new(session))),
                )
                .merge(holder.list)?;
            }
        }
        if !changes.reload.is_empty() {
            self.aborted = Arc::new(stores.clickhouse.aborted_requests(tenant).await?);

            let sessions: Vec<_> = changes.reload.into_iter().collect();
            for chunk in sessions.chunks(IDS_PER_QUERY) {
                self.replace(stores, tenant, Holders::Sessions(chunk))
                    .await?;
            }
            changes.facts.extend(sessions);
            changes.repositories = true;
        }
        if changes.identities {
            self.classes.clear();
            self.load_facts(stores, tenant, Holders::All).await?;
        } else {
            for chunk in changes
                .facts
                .into_iter()
                .collect::<Vec<_>>()
                .chunks(IDS_PER_QUERY)
            {
                self.load_facts(stores, tenant, Holders::Sessions(chunk))
                    .await?;
            }
        }
        if changes.prices {
            self.prices = Some(load_prices(stores, tenant).await?);
        }
        if changes.repositories {
            // A running session stores new facts on every pass, seldom with other labels. Each
            // count is kept for five minutes, so they share what hasn't changed.
            let mut projects = stores.clickhouse.read_call_projects(tenant).await?;
            if *self.projects != projects {
                projects.reuse(&self.projects);
                self.projects = Arc::new(projects);
            }
        }
        Ok(())
    }

    async fn replace(
        &mut self,
        stores: &Stores,
        tenant: TenantId,
        holders: Holders<'_>,
    ) -> Result<(), CountError> {
        let mut batch = Batch::new();
        stores
            .clickhouse
            .read_call_copies(tenant, holders, |rows| copies::join(&mut batch, rows))
            .await?;
        if let Holders::Sessions(sessions) = holders {
            for session in sessions {
                self.lists.remove(session);
                Arc::make_mut(&mut self.harnesses).remove(session);
            }
        }
        for (session, holder) in batch {
            Arc::make_mut(&mut self.harnesses).insert(session, holder.harness);
            self.lists.insert(session, Arc::new(holder.list));
        }
        Ok(())
    }

    async fn load_facts(
        &mut self,
        stores: &Stores,
        tenant: TenantId,
        holders: Holders<'_>,
    ) -> Result<(), CountError> {
        let mut facts = BTreeMap::<SessionId, CallFacts>::new();
        stores
            .clickhouse
            .read_call_classes(tenant, holders, |session, id, class| {
                let next = ClassId(
                    u32::try_from(self.classes.len() + 1).expect("fewer than four billion classes"),
                );
                let class = *self.classes.entry(class).or_insert(next);
                facts.entry(session).or_default().insert(id, class);
            })
            .await?;
        let empty = CallFacts::new();
        match holders {
            Holders::All => {
                for (session, list) in &mut self.lists {
                    list.set_facts(facts.get(session).unwrap_or(&empty))?;
                }
            }
            Holders::Sessions(sessions) => {
                for session in sessions {
                    if let Some(list) = self.lists.get_mut(session) {
                        list.set_facts(facts.get(session).unwrap_or(&empty))?;
                    }
                }
            }
        }
        Ok(())
    }
}

async fn load_prices(stores: &Stores, tenant: TenantId) -> Result<PriceBook, PostgresQueryError> {
    let rates = stores
        .postgres
        .fetch(tenant, &usage::list_prices(None, i32::MAX.unsigned_abs()))
        .await?;
    let aliases = stores
        .postgres
        .fetch(
            tenant,
            &usage::list_model_aliases(None, i32::MAX.unsigned_abs()),
        )
        .await?;
    let rates = rates
        .into_iter()
        .rev()
        .filter(|rate| rate.origin == usage::Origin::User)
        .map(|rate| PriceEntry {
            model: rate.model.into(),
            kind: PriceKind::Change,
            row: PriceRow::Rate(CatalogPrice {
                bucket: rate.bucket,
                speed: rate.speed,
                service_tier: rate.service_tier.into(),
                region: rate.region.into(),
                prompt_tier: rate.prompt_tier,
                effective_from: rate.effective_from,
                nano_usd_per_mtok: rate.nano_usd_per_mtok,
            }),
        });
    let aliases = aliases.into_iter().rev().map(|alias| PriceEntry {
        model: alias.alias.into(),
        kind: PriceKind::Change,
        row: PriceRow::Alias {
            from: alias.effective_from,
            target: alias.model.into(),
        },
    });
    Ok(PriceBook::built_in().with(rates.chain(aliases)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_tenants_retires_only_their_own_counter() {
        let [a, b] = [1, 2].map(|id| TenantId::from_uuid(uuid::Uuid::from_u128(id)));
        let counters = Counters::new(vec![a]);
        let first = counters.get(a).expect("one tenant");
        assert_eq!(counters.reconcile(vec![a, b]).len(), 1);
        assert!(Arc::ptr_eq(
            &first,
            &counters.get(a).expect("still present")
        ));
        assert!(counters.reconcile(vec![b]).is_empty());
        assert!(first.removed.is_cancelled());
        assert!(counters.get(a).is_none());
        let added = counters.reconcile(vec![a, b]);
        assert_eq!(added.len(), 1);
        assert!(!Arc::ptr_eq(&first, &added[0].1));
    }

    fn counted(number: u64) -> Arc<Counted> {
        Arc::new(Counted {
            number,
            table: CallTable::default(),
            aborted: Arc::default(),
            classes: BTreeMap::new(),
            harnesses: Arc::default(),
            projects: Arc::default(),
        })
    }

    #[tokio::test(start_paused = true)]
    async fn five_minutes_start_when_the_next_count_arrives() {
        let counter = Counter::default();
        counter.publish(counted(1), 0, None);
        tokio::time::advance(KEEP).await;
        counter.publish(counted(2), 0, None);
        tokio::time::advance(Duration::from_secs(299)).await;
        assert_eq!(counter.at(Some(1)).expect("still pinned").number, 1);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(counter.at(Some(1)).is_err());
        assert_eq!(counter.at(None).expect("latest count").number, 2);
    }

    #[tokio::test]
    async fn a_deletion_also_revokes_the_count_being_built() {
        let counter = Counter::default();
        counter.publish(counted(1), 0, None);
        counter.publish(counted(2), 0, None);
        let reader = counter.at(None).expect("a request in progress");
        counter.invalidate().await;
        counter.publish(counted(3), 0, None);
        assert!(counter.at(None).is_err());
        assert!(counter.at(Some(reader.number)).is_err());
        assert!(counter.at(Some(1)).is_err());
        counter.publish(counted(4), 1, None);
        assert_eq!(counter.at(None).expect("the reloaded table").number, 4);
    }
}
