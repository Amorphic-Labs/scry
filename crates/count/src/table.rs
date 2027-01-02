//! A session's cells index its list. Only winners from shared ids and iterations
//! need separate storage. Price lookup happens once per cell and prompt tier.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use scry_schema::{EventId, InferenceGeo, ModelId, ServiceTier, SessionId, Speed, UsageSource};
use serde::Serialize;

use crate::belongs::{Decisions, owners};
use crate::list::{Detail, Row};
use crate::{CallKey, CallList, ClassId, Cost, LineOrigin, PriceBook, PricedCallKey, Tokens};

mod readings;

/// The counts whose ownership or usage depends on incomplete evidence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Marks {
    /// Model calls settled by session id.
    pub owner_uncertain: u64,
    /// Tool calls settled by session id.
    pub tool_owner_uncertain: u64,
    /// No holder kept the original timestamp.
    pub day_uncertain: u64,
    /// Calls with conflicting final versions or billing classes.
    pub disagree: u64,
    /// A parent was missing and its copy had no readings.
    pub copied_without_counts: bool,
}

/// One exact aggregate, with missing costs counted separately.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Sum {
    /// Count of requests, including those with more than one iteration.
    pub calls: u64,
    /// Usage lines missing a cost.
    pub unpriced: u64,
    /// Counts in [`Tokens`] order.
    pub tokens: [u64; 6],
    /// Subset of output.
    pub reasoning: u64,
    /// Sum of known costs.
    pub cost: Cost,
}

impl std::ops::AddAssign for Sum {
    fn add_assign(&mut self, other: Self) {
        self.calls += other.calls;
        self.unpriced += other.unpriced;
        self.reasoning += other.reasoning;
        self.cost += other.cost;
        for (total, n) in self.tokens.iter_mut().zip(other.tokens) {
            *total += n;
        }
    }
}

/// The dimensions shared by every line in a cell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CellView {
    /// Owning session.
    pub session: SessionId,
    /// UTC quarter hours since the Unix epoch.
    pub quarter: i64,
    /// Earlier observation for usage inferred between readings.
    pub since: Option<DateTime<Utc>>,
    /// Iteration's model, else the call's.
    pub model: Option<ModelId>,
    /// Billing class from [`CallList::set_facts`], or zero if unknown.
    pub class: ClassId,
    /// Whether these counts belong to individual calls.
    pub source: UsageSource,
    /// Price speed.
    pub speed: Option<Speed>,
    /// Service tier.
    pub service_tier: Option<ServiceTier>,
    /// Inference region.
    pub region: Option<InferenceGeo>,
}

impl CellView {
    /// The day this usage belongs to in the selected zone. An unexplained balance or
    /// a rise across local midnight has only an observation time.
    pub fn day_in(&self, zone: &impl TimeZone) -> Option<NaiveDate> {
        self.day_by(|quarter| {
            Some(
                DateTime::from_timestamp(quarter.checked_mul(900)?, 0)?
                    .with_timezone(zone)
                    .date_naive(),
            )
        })
    }

    /// The same rule for a calendar indexed by UTC quarter hours.
    pub fn day_by<D: PartialEq>(&self, date: impl Fn(i64) -> Option<D>) -> Option<D> {
        let day = date(self.quarter)?;
        match self.source {
            UsageSource::Recorded => Some(day),
            UsageSource::WorkedOut => {
                let earlier = date(self.since?.timestamp().div_euclid(900))?;
                (earlier == day).then_some(day)
            }
            UsageSource::Unexplained | UsageSource::Unlisted => None,
        }
    }
}

/// A priced usage line. Only the first iteration of a call contributes to
/// `sum.calls`. A remainder contributes tokens and any known cost, never a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CountedCall<'a> {
    /// The matching key of the winning version.
    pub id: CallKey,
    /// Time assigned by the owning session.
    pub at: DateTime<Utc>,
    /// Grouping dimensions.
    pub cell: &'a CellView,
    /// This line's contribution to the total.
    pub sum: Sum,
}

/// One finished version of a reply whose copies disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct UsageVersion {
    /// The shared reply.
    pub id: CallKey,
    /// Session holding this version.
    pub holder: SessionId,
    /// The six token buckets, summed over iterations.
    pub tokens: [u64; 6],
    /// Whether this version contributed to the count.
    pub selected: bool,
}

/// An immutable count, ordered by session id.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CallTable(BTreeMap<SessionId, Arc<Session>>);

#[derive(Debug, PartialEq, Eq)]
struct Session {
    list: Arc<CallList>,
    parent: Option<SessionId>,
    marks: Marks,
    versions: Vec<UsageVersion>,
    tools: u64,
    cells: Vec<Cell>,
}

#[derive(Debug, PartialEq, Eq)]
struct Cell {
    view: CellView,
    total: Sum,
    rates: Prices,
    rows: Vec<usize>,
    extra: Vec<Usage>,
}

#[derive(Debug, PartialEq, Eq)]
struct Prices {
    base: [Option<u64>; 5],
    long: Option<(u64, [Option<u64>; 5])>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Usage {
    id: CallKey,
    at: i64,
    tokens: Option<Tokens>,
    reasoning: u32,
    first: bool,
}

const QUARTER: i64 = 900_000_000_000;

impl Prices {
    fn new(book: &PriceBook, view: &CellView, at: i64) -> Self {
        let day = DateTime::from_timestamp_nanos(at).date_naive();
        let key = PricedCallKey {
            model: view.model.as_ref().map_or("", ModelId::as_str),
            speed: view.speed,
            service_tier: view.service_tier.as_ref().map_or("", ServiceTier::as_str),
            region: view.region.as_ref().map_or("", InferenceGeo::as_str),
            source: view.source,
            prompt_tokens: 0,
        };
        let Some((base, limit)) = book.selection(key, day) else {
            return Self {
                base: [None; 5],
                long: None,
            };
        };
        let long = limit.filter(|_| key.source.is_call()).and_then(|limit| {
            let rates = book.rates(
                PricedCallKey {
                    prompt_tokens: u64::MAX,
                    ..key
                },
                day,
            )?;
            Some((limit, rates.prices))
        });
        Self {
            base: base.prices,
            long,
        }
    }

    fn cost(&self, tokens: Tokens) -> Option<Cost> {
        let prices = match self.long {
            Some((limit, prices)) if tokens.prompt() > limit => prices,
            _ => self.base,
        };
        tokens.cost(prices)
    }
}

impl Usage {
    fn new(row: &Row, detail: &Detail) -> Self {
        Self {
            id: row.id(detail),
            at: row.at(detail),
            tokens: row.tokens(detail),
            reasoning: row.reasoning(detail),
            // A running total can include several replies without naming any of them.
            first: detail.source == UsageSource::Recorded || row.total_offset(detail).is_none(),
        }
    }
}

impl Cell {
    fn contribution(&self, usage: Usage) -> Sum {
        let cost = usage.tokens.and_then(|t| self.rates.cost(t));
        Sum {
            calls: u64::from(usage.first && self.view.source.is_call()),
            unpriced: u64::from(cost.is_none()),
            tokens: usage.tokens.unwrap_or_default().0.map(u64::from),
            reasoning: u64::from(usage.reasoning),
            cost: cost.unwrap_or_default(),
        }
    }

    fn usages<'a>(&'a self, list: &'a CallList) -> impl Iterator<Item = Usage> + 'a {
        self.rows
            .iter()
            .map(|&i| {
                let row = &list.calls[i];
                Usage::new(row, list.detail(row))
            })
            .chain(self.extra.iter().copied())
    }

    fn lines<'a>(&'a self, list: &'a CallList) -> impl Iterator<Item = CountedCall<'a>> {
        self.usages(list).map(|line| CountedCall {
            id: line.id,
            at: DateTime::from_timestamp_nanos(line.at),
            cell: &self.view,
            sum: self.contribution(line),
        })
    }
}

struct Builder<'a> {
    prices: &'a PriceBook,
    session: SessionId,
    cells: Vec<Cell>,
    readings: BTreeMap<(Option<EventId>, u64), i64>,
}

impl Builder<'_> {
    fn push(&mut self, row: &Row, detail: &Detail, class: ClassId, at: i64, slot: Option<usize>) {
        let usage = Usage {
            at,
            ..Usage::new(row, detail)
        };
        if detail.parts.is_empty() {
            self.line(usage, detail, detail.model.as_ref(), class, slot);
        } else {
            for (i, (model, tokens)) in detail.parts.iter().enumerate() {
                let model = model.as_ref().or(detail.model.as_ref());
                let part = Usage {
                    tokens: Some(*tokens),
                    first: i == 0,
                    reasoning: if i == 0 { usage.reasoning } else { 0 },
                    ..usage
                };
                self.line(part, detail, model, class, None);
            }
        }
    }

    fn line(
        &mut self,
        usage: Usage,
        detail: &Detail,
        model: Option<&ModelId>,
        class: ClassId,
        slot: Option<usize>,
    ) {
        let quarter = usage.at.div_euclid(QUARTER);
        let since = if let (UsageSource::WorkedOut, CallKey::RunningTotal { offset, .. }) =
            (detail.source, usage.id)
        {
            let file = detail.file.map(|(file, _)| file);
            self.readings
                .range((file, 0)..(file, offset))
                .next_back()
                .map(|(_, &at)| DateTime::from_timestamp_nanos(at))
        } else {
            None
        };
        let matches = |cell: &Cell| {
            let view = &cell.view;
            view.quarter == quarter
                && view.since == since
                && view.class == class
                && view.source == detail.source
                && view.speed == detail.speed
                && view.model.as_ref() == model
                && view.service_tier == detail.service_tier
                && view.region == detail.region
        };
        let index = self.cells.iter().rposition(matches).unwrap_or_else(|| {
            let view = CellView {
                session: self.session,
                quarter,
                since,
                model: model.cloned(),
                class,
                source: detail.source,
                speed: detail.speed,
                service_tier: detail.service_tier.clone(),
                region: detail.region.clone(),
            };
            let rates = Prices::new(self.prices, &view, usage.at);
            self.cells.push(Cell {
                view,
                total: Sum::default(),
                rates,
                rows: Vec::new(),
                extra: Vec::new(),
            });
            self.cells.len() - 1
        });
        let cell = &mut self.cells[index];
        cell.total += cell.contribution(usage);
        if let Some(i) = slot {
            cell.rows.push(i);
        } else {
            cell.extra.push(usage);
        }
    }
}

fn session(list: &Arc<CallList>, decisions: Decisions<'_>, prices: &PriceBook) -> Session {
    let mut readings = BTreeMap::new();
    if list
        .details
        .iter()
        .any(|(d, _)| d.source == UsageSource::WorkedOut)
    {
        for row in &list.calls {
            let detail = list.detail(row);
            if let Some(offset) = row.total_offset(detail) {
                let file = detail.file.map(|(file, _)| file);
                readings.insert((file, offset), row.at(detail));
            }
        }
        if let Some(&start) = list.own_times.first() {
            // Only legacy rows without a file position can share this fallback.
            readings.entry((None, 0)).or_insert(start);
        }
    }
    let mut builder = Builder {
        prices,
        session: list.session,
        // Most short sessions fit in one quarter. The default first allocation
        // reserves four full sets of prices and counters for each of them.
        cells: Vec::with_capacity(1),
        readings,
    };
    let mut marks = decisions.marks;
    for (i, row) in list.calls.iter().enumerate() {
        if !decisions.skip[i] {
            let detail = list.detail(row);
            if matches!(
                detail.origin,
                LineOrigin::Copied {
                    has_new_time: true,
                    ..
                }
            ) {
                marks.day_uncertain += 1;
            }
            let attribution = list.attribution(row);
            marks.disagree += u64::from(attribution.disagree);
            builder.push(row, detail, attribution.class, row.at(detail), Some(i));
        }
    }
    for winner in decisions.winners {
        builder.push(winner.row, winner.detail, winner.class, winner.at, None);
    }
    Session {
        list: Arc::clone(list),
        parent: decisions.parent,
        marks,
        versions: decisions.versions,
        tools: decisions.tools,
        cells: builder.cells,
    }
}

/// Count one tenant's lists, combining independent batches of the same session.
pub fn count(lists: &[Arc<CallList>], prices: &PriceBook) -> CallTable {
    let mut sorted = lists.to_vec();
    sorted.sort_unstable_by_key(|l| l.session);
    sorted.dedup_by(|later, earlier| {
        if earlier.session != later.session {
            return false;
        }
        if earlier != later {
            Arc::make_mut(earlier)
                .merge((**later).clone())
                .expect("same session and its distinct attributes fit in memory");
        }
        true
    });
    let mut decisions = owners(&sorted);
    // Once ownership is settled, each half can price its own range of sessions.
    let sessions = |lists: &[Arc<CallList>], decisions: Vec<Decisions<'_>>| {
        lists
            .iter()
            .zip(decisions)
            .map(|(list, decision)| (list.session, Arc::new(session(list, decision, prices))))
            .collect::<BTreeMap<_, _>>()
    };
    if sorted.len() < 2 {
        return readings::reconcile(sessions(&sorted, decisions), prices);
    }
    let (first, second) = sorted.split_at(sorted.len() / 2);
    let tail = decisions.split_off(first.len());
    std::thread::scope(|threads| {
        let other = threads.spawn(|| sessions(second, tail));
        let mut counted = sessions(first, decisions);
        counted.append(&mut other.join().expect("counting the other sessions"));
        readings::reconcile(counted, prices)
    })
}

impl CallTable {
    /// Share unchanged sessions with a previous count, including their detail lines.
    pub fn reuse(&mut self, previous: &Self) {
        for (id, session) in &mut self.0 {
            if let Some(old) = previous.0.get(id)
                && old == session
            {
                *session = Arc::clone(old);
            }
        }
    }

    /// Holders in session-id order, including those without calls.
    pub fn sessions(&self) -> impl Iterator<Item = SessionId> + '_ {
        self.0.keys().copied()
    }

    /// The named parent if present, else the owner of the launching tool.
    pub fn parent(&self, id: SessionId) -> Option<SessionId> {
        self.0.get(&id)?.parent
    }

    /// Ownership and time ambiguities for one session.
    pub fn marks(&self, id: SessionId) -> Option<Marks> {
        self.0.get(&id).map(|s| s.marks)
    }

    /// Finished versions of disputed calls counted under this session.
    pub fn disagreements(&self, id: SessionId) -> &[UsageVersion] {
        self.0.get(&id).map_or(&[], |s| &s.versions)
    }

    /// Number of tool calls owned by this session.
    pub fn tools(&self, id: SessionId) -> u64 {
        self.0.get(&id).map_or(0, |s| s.tools)
    }

    /// One session's usage in chronological order.
    pub fn calls(&self, id: SessionId) -> Vec<CountedCall<'_>> {
        let mut calls: Vec<_> = self
            .0
            .get(&id)
            .into_iter()
            .flat_map(|s| s.cells.iter().flat_map(|c| c.lines(&s.list)))
            .collect();
        calls.sort_by_key(|line| (line.at, line.id));
        calls
    }

    /// Individual lines whose time falls in the half-open range.
    pub fn calls_in(&self, range: Range<DateTime<Utc>>) -> impl Iterator<Item = CountedCall<'_>> {
        self.0
            .values()
            .flat_map(|s| s.cells.iter().flat_map(|c| c.lines(&s.list)))
            .filter(move |line| range.contains(&line.at))
    }

    /// Group whole cells and the exact lines of the two partial quarters.
    /// A key of `None` excludes the cell.
    pub fn sum_by<K: Ord>(
        &self,
        range: Range<DateTime<Utc>>,
        key: impl Fn(&CellView) -> Option<K>,
    ) -> BTreeMap<K, Sum> {
        let mut totals = BTreeMap::<K, Sum>::new();
        let start = range.start.timestamp().div_euclid(900);
        let end = range.end.timestamp().div_euclid(900);
        for session in self.0.values() {
            for cell in &session.cells {
                let quarter = cell.view.quarter;
                if quarter < start || quarter > end {
                    continue;
                }
                let Some(k) = key(&cell.view) else { continue };
                if quarter > start && quarter < end {
                    *totals.entry(k).or_default() += cell.total;
                } else {
                    let mut lines = cell
                        .lines(&session.list)
                        .filter(|l| range.contains(&l.at))
                        .peekable();
                    if lines.peek().is_some() {
                        let total = totals.entry(k).or_default();
                        for line in lines {
                            *total += line.sum;
                        }
                    }
                }
            }
        }
        totals
    }
}
