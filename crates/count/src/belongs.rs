//! Only shared ids need a choice. A small counting filter finds candidates in
//! two linear scans. Collisions here only add work: the sort compares full ids.

use std::cell::LazyCell;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use scry_schema::{EventId, LlmCallId, SessionId, UsageSource};

use crate::list::{Attribution, Detail, Row};
use crate::{CallList, ClassId, LineOrigin, Marks, UsageVersion};

#[derive(Default)]
pub(crate) struct Decisions<'a> {
    pub skip: Vec<bool>,
    pub winners: Vec<Winner<'a>>,
    pub versions: Vec<UsageVersion>,
    pub tools: u64,
    pub marks: Marks,
    pub parent: Option<SessionId>,
}

pub(crate) struct Winner<'a> {
    pub class: ClassId,
    pub at: i64,
    pub row: &'a Row,
    pub detail: &'a Detail,
}

struct Histories<'a> {
    lists: &'a [Arc<CallList>],
    parents: Vec<Option<usize>>,
    shared: BTreeMap<(usize, usize), bool>,
}

#[derive(Clone, Copy)]
struct Holder {
    index: usize,
    copied: bool,
}

#[derive(Clone, Copy)]
struct Version<'a> {
    position: Option<(EventId, u64)>,
    attribution: Attribution,
    holder: Holder,
    key: u32,
    row: &'a Row,
    detail: &'a Detail,
}

impl Version<'_> {
    // Iterations replace the top-level reading, including for comparisons.
    fn counts(self) -> Option<[u64; 6]> {
        if self.detail.parts.is_empty() {
            return self.row.tokens(self.detail).map(|t| t.0.map(u64::from));
        }
        let mut sum = [0; 6];
        for (_, part) in &self.detail.parts {
            for (bucket, n) in sum.iter_mut().zip(part.0) {
                *bucket += u64::from(n);
            }
        }
        Some(sum)
    }

    fn copied_from(self) -> Option<SessionId> {
        match self.detail.origin {
            LineOrigin::Copied { from, .. } => from,
            LineOrigin::Own
            | LineOrigin::Telemetry
            | LineOrigin::SessionTelemetry
            | LineOrigin::ModelTelemetry => None,
        }
    }

    fn is_request(self) -> bool {
        self.detail.has_request && self.row.total_offset(self.detail).is_none()
    }

    fn retimed(self) -> bool {
        matches!(
            self.detail.origin,
            LineOrigin::Copied {
                has_new_time: true,
                ..
            }
        )
    }

    fn finished_counts(self) -> Option<[u64; 6]> {
        if self.detail.is_finished && self.detail.source == UsageSource::Recorded {
            self.counts()
        } else {
            None
        }
    }

    fn corrects(self, earlier: Self) -> bool {
        self.holder.index == earlier.holder.index
            && self
                .position
                .zip(earlier.position)
                .is_some_and(|((file, at), (other, before))| file == other && at > before)
            && self.finished_counts().is_some()
            && earlier.finished_counts().is_some()
    }

    fn beats(self, other: Self) -> bool {
        let priority = |v: Self| {
            (
                v.detail.source == UsageSource::Recorded,
                v.detail.is_finished,
            )
        };
        if priority(self) != priority(other) {
            return priority(self) > priority(other);
        }
        let left = self.counts();
        let right = other.counts();
        match (left, right) {
            (Some(a), Some(b)) if a != b => a.into_iter().zip(b).all(|(x, y)| x >= y),
            _ if left == right => {
                self.row.reasoning(self.detail) > other.row.reasoning(other.detail)
            }
            _ => left > right,
        }
    }
}

fn repeated<T: Copy>(
    ids: impl Iterator<Item = (EventId, T)> + Clone,
    len: usize,
) -> Vec<(EventId, T)> {
    let size = (len * 8).next_power_of_two();
    let mut counts = vec![0_u8; size];
    let bucket = |id: EventId| {
        let bytes = id.as_bytes();
        let head = u32::from_ne_bytes(bytes[..4].try_into().expect("16 bytes"));
        let tail = u32::from_ne_bytes(bytes[12..].try_into().expect("16 bytes"));
        ((head ^ tail) as usize) & (size - 1)
    };
    for (id, _) in ids.clone() {
        let count = &mut counts[bucket(id)];
        *count = count.saturating_add(1);
    }
    let mut hits: Vec<_> = ids.filter(|&(id, _)| counts[bucket(id)] > 1).collect();
    hits.sort_unstable_by_key(|&(id, _)| id);
    hits
}

// Older Codex rollouts identify a reply by the cumulative buckets at its
// end. One file can omit replies another file lists between the same two
// totals. Replace the coarser inference only if the entire interval agrees.
#[derive(Default)]
struct Snapshot {
    reply: Option<(EventId, crate::Tokens)>,
    gap: Option<usize>,
    tokens: [u64; 6],
}

fn skip_explained_gaps(list: &CallList, skip: &mut [bool]) {
    if !list
        .details
        .iter()
        .any(|(d, _)| d.offset_high.is_some() && d.source == UsageSource::WorkedOut)
    {
        return;
    }
    let mut files = BTreeMap::<_, BTreeMap<_, Snapshot>>::new();
    for (slot, row) in list.calls.iter().enumerate() {
        let detail = list.detail(row);
        if detail.offset_high.is_none() || list.is_copied(row) {
            continue;
        }
        let Some((file, offset)) = row.position(detail) else {
            continue;
        };
        let reading = files.entry(file).or_default().entry(offset).or_default();
        let Some(tokens) = row.tokens(detail) else {
            return;
        };
        match detail.source {
            UsageSource::Recorded if reading.reply.is_none() => {
                reading.reply = Some((row.event, tokens));
            }
            UsageSource::WorkedOut if reading.gap.is_none() => reading.gap = Some(slot),
            // A reset or conflicting versions at one position break the chain.
            _ => return,
        }
        for (n, amount) in reading.tokens.iter_mut().zip(tokens.0) {
            *n += u64::from(amount);
        }
    }
    for (file, readings) in &files {
        for (before, after) in readings.values().zip(readings.values().skip(1)) {
            let (Some(start), Some(end), Some(gap)) = (before.reply, after.reply, after.gap) else {
                continue;
            };
            for (other, copy) in &files {
                if file == other {
                    continue;
                }
                let interval = copy.values().skip_while(|r| r.reply != Some(start)).skip(1);
                let mut total = [0_u64; 6];
                let mut intermediate = false;
                for reading in interval {
                    let Some(reply) = reading.reply else { break };
                    if reply == start {
                        break;
                    }
                    for (n, amount) in total.iter_mut().zip(reading.tokens) {
                        *n += amount;
                    }
                    if reply == end {
                        skip[gap] |= intermediate && total == after.tokens;
                        break;
                    }
                    intermediate = true;
                }
            }
        }
    }
}

fn skip_fallbacks(
    list: &CallList,
    decision: &mut Decisions<'_>,
    covered: impl Fn(&LlmCallId) -> bool,
) {
    if !list.details.iter().any(|(d, _)| {
        matches!(
            d.origin,
            LineOrigin::SessionTelemetry | LineOrigin::ModelTelemetry
        ) || d.offset_high.is_some()
    }) {
        return;
    }
    skip_explained_gaps(list, &mut decision.skip);
    for (slot, row) in list.calls.iter().enumerate() {
        let detail = list.detail(row);
        let same_model = match detail.origin {
            LineOrigin::SessionTelemetry => false,
            LineOrigin::ModelTelemetry => true,
            // The response may follow its total, even across a pause in capture.
            // A fork can keep either or both of those lines.
            LineOrigin::Own | LineOrigin::Copied { .. } => {
                if let crate::CallKey::RunningTotal { call, .. } = row.id(detail) {
                    decision.skip[slot] |= covered(&call);
                }
                continue;
            }
            LineOrigin::Telemetry => continue,
        };
        decision.skip[slot] = list.details.iter().any(|(d, _)| {
            matches!(d.origin, LineOrigin::Own | LineOrigin::Copied { .. })
                && (!same_model || d.model == detail.model)
        });
    }
}

pub(crate) fn owners(lists: &[Arc<CallList>]) -> Vec<Decisions<'_>> {
    let find = |id| lists.binary_search_by_key(&id, |l| l.session).ok();
    let mut histories = Histories {
        lists,
        parents: lists
            .iter()
            .map(|l| l.parent.and_then(|(_, id)| find(id)))
            .collect(),
        shared: BTreeMap::new(),
    };
    // The total id includes its thread. A sibling can hold the only surviving
    // response, so look across holders when a total needs a match.
    let covered = LazyCell::new(|| {
        lists
            .iter()
            .flat_map(|list| list.covered.iter().copied())
            .collect::<HashSet<_>>()
    });
    let mut output: Vec<_> = lists
        .iter()
        .enumerate()
        .map(|(i, list)| {
            let parent = histories.parents[i].map(|p| lists[p].session);
            let mut decision = Decisions {
                skip: vec![false; list.calls.len()],
                tools: (list.tools.len() + list.copied_tools.len()) as u64,
                parent,
                ..Decisions::default()
            };
            decision.marks.copied_without_counts = list.copied_without_counts && parent.is_none();
            skip_fallbacks(list, &mut decision, |id| covered.contains(id));
            decision
        })
        .collect();

    let ids = lists.iter().enumerate().flat_map(|(i, l)| {
        l.calls
            .iter()
            .enumerate()
            .map(move |(j, r)| (r.event, (i, j)))
    });
    let tools = lists.iter().enumerate().flat_map(|(index, list)| {
        list.tools()
            .map(move |(id, copied)| (id, Holder { index, copied }))
    });
    // The scans are independent. Only the ownership decision for a shared
    // tool must wait until we know which sessions share a model call.
    let scan_tools = || {
        repeated(
            tools.clone(),
            lists
                .iter()
                .map(|l| l.tools.len() + l.copied_tools.len())
                .sum(),
        )
    };
    let scan_calls = || repeated(ids, lists.iter().map(|l| l.calls.len()).sum());
    let (calls, hits) = if lists.len() < 2 {
        (scan_calls(), scan_tools())
    } else {
        std::thread::scope(|threads| {
            let other = threads.spawn(scan_tools);
            (scan_calls(), other.join().expect("scanning tool ids"))
        })
    };
    for group in calls.chunk_by(|a, b| a.0 == b.0).filter(|g| g.len() > 1) {
        let mut versions = Vec::with_capacity(group.len());
        for &(_, (i, slot)) in group {
            if std::mem::replace(&mut output[i].skip[slot], true) {
                continue;
            }
            let list = &lists[i];
            let row = &list.calls[slot];
            versions.push(Version {
                position: row.position(list.detail(row)),
                attribution: list.attribution(row),
                key: row.key,
                holder: Holder {
                    index: i,
                    copied: list.is_copied(row),
                },
                row,
                detail: list.detail(row),
            });
        }
        prefer_file_usage(&mut versions);
        histories.resolve(versions, &mut output);
    }

    resolve_tools(&histories, &mut output, tools, &hits);
    output
}

fn prefer_file_usage(versions: &mut Vec<Version<'_>>) {
    if !versions.iter().any(|v| {
        v.is_request() && matches!(v.detail.origin, LineOrigin::Own | LineOrigin::Copied { .. })
    }) {
        return;
    }
    // A file supersedes a request facet's usage but can lack its class.
    let facets: Vec<_> = versions
        .extract_if(.., |v| v.detail.origin == LineOrigin::Telemetry)
        .collect();
    for facet in facets {
        for file in versions.iter_mut().filter(|v| v.is_request()) {
            if (facet.key == 0 || file.key == 0 || facet.key == file.key)
                && (facet.detail.model.is_none() || file.detail.model == facet.detail.model)
            {
                file.attribution = file.attribution.join(facet.attribution);
            }
        }
    }
}

fn resolve_tools(
    histories: &Histories<'_>,
    output: &mut [Decisions<'_>],
    tools: impl Iterator<Item = (EventId, Holder)>,
    hits: &[(EventId, Holder)],
) {
    let lists = histories.lists;
    // A missing parent may still have a surviving copy of the launching tool.
    let mut launches: BTreeMap<_, _> = lists
        .iter()
        .filter_map(|l| l.launcher.map(|id| (id, None)))
        .collect();
    if !launches.is_empty() {
        for (id, holder) in tools {
            if let Some(owner) = launches.get_mut(&id) {
                *owner = Some(holder.index);
            }
        }
    }
    for group in hits.chunk_by(|a, b| a.0 == b.0).filter(|g| g.len() > 1) {
        let mut holders = Vec::new();
        for &(_, holder) in group {
            output[holder.index].tools -= 1;
            holders.push(holder);
        }
        holders.sort_unstable_by_key(|h| (h.copied, h.index));
        let mut ambiguous = false;
        while let Some(first) = holders.first().copied() {
            let same = holders
                .extract_if(.., |h| histories.same_tool(first, *h))
                .collect::<Vec<_>>();
            let (owner, uncertain) = histories.owner(&same, &[]);
            output[owner].tools += 1;
            output[owner].marks.tool_owner_uncertain += u64::from(uncertain);
            if let Some(found) = launches.get_mut(&group[0].0) {
                // A reused tool id alone cannot identify the parent.
                ambiguous |= !holders.is_empty();
                *found = (!ambiguous).then_some(owner);
            }
        }
    }
    for (list, decision) in lists.iter().zip(output) {
        if let Some(launcher) = list.launcher
            && decision.parent.is_none()
            && let Some(&Some(owner)) = launches.get(&launcher)
            && lists[owner].session != list.session
        {
            decision.parent = Some(lists[owner].session);
        }
    }
}

impl Histories<'_> {
    // Bound the walk even for corrupt parent cycles.
    fn above(&self, ancestor: usize, mut child: usize) -> bool {
        for _ in 0..self.lists.len() {
            let Some(parent) = self.parents[child] else {
                break;
            };
            if parent == ancestor {
                return true;
            }
            child = parent;
        }
        false
    }

    fn related(&self, a: usize, b: usize) -> bool {
        self.above(a, b)
            || self.above(b, a)
            || self.lists[a]
                .parent
                .is_some_and(|(_, id)| self.lists[b].parent.is_some_and(|(_, other)| id == other))
    }

    fn same_tool(&self, a: Holder, b: Holder) -> bool {
        if a.index == b.index {
            return true;
        }
        let shared = self.shared.get(&pair(a.index, b.index));
        if a.copied || b.copied {
            shared.is_some() || self.related(a.index, b.index)
        } else {
            shared == Some(&true)
        }
    }

    fn owner(&self, holders: &[Holder], named: &[SessionId]) -> (usize, bool) {
        let mut own = holders.iter().filter(|h| !h.copied);
        let all_copied = match own.next() {
            Some(first) if own.all(|h| h.index == first.index) => return (first.index, false),
            Some(_) => false,
            None => true,
        };
        let mut candidates: Vec<_> = holders
            .iter()
            .filter(|h| h.copied == all_copied)
            .map(|h| h.index)
            .collect();
        candidates.sort_unstable();
        candidates.dedup();
        if let [only] = candidates[..] {
            return (only, false);
        }
        let roots: Vec<_> = candidates
            .iter()
            .copied()
            .filter(|&i| !candidates.iter().any(|&j| j != i && self.above(j, i)))
            .collect();
        let cycle = roots.is_empty();
        if !cycle {
            candidates = roots;
        }
        let rank = |&i: &usize| {
            let list = &self.lists[i];
            (
                !cycle && !named.contains(&list.session),
                list.own_times.first().copied().unwrap_or(i64::MAX),
            )
        };
        candidates.sort_by_key(rank);
        let owner = candidates[0];
        let tied = candidates
            .get(1)
            .is_some_and(|other| rank(other) == rank(&owner));
        (owner, tied)
    }

    fn resolve<'a>(&mut self, mut versions: Vec<Version<'a>>, output: &mut [Decisions<'a>]) {
        // A retimed Codex response can inherit the wrong turn's model.
        // Only reconcile those copies within one thread.
        let thread = |v: &Version<'_>| {
            v.copied_from()
                .unwrap_or(self.lists[v.holder.index].session)
        };
        let mut models = versions
            .iter()
            .filter(|v| !v.retimed())
            .filter_map(|v| v.detail.model.as_ref());
        if versions.first().is_some_and(|first| {
            versions
                .iter()
                .all(|v| v.is_request() && v.key == first.key)
                && (versions
                    .iter()
                    .all(|v| v.detail.model == first.detail.model)
                    || first.key == 0
                        && versions.iter().all(|v| thread(v) == thread(first))
                        && models.next().is_none_or(|model| models.all(|m| m == model)))
        }) {
            self.choose(&versions, output);
            return;
        }
        // Offsets order readings only within a holder. Choose the owner
        // among the first readings, even when only copies remain.
        let mut billing = Attribution::default();
        let mut totals: Vec<_> = versions
            .extract_if(.., |v| v.row.total_offset(v.detail).is_some())
            .inspect(|v| billing = billing.join(v.attribution))
            .collect();
        if !totals.is_empty() {
            totals.sort_unstable_by_key(|v| {
                (
                    v.holder.index,
                    v.holder.copied,
                    v.row.total_offset(v.detail),
                    v.row.at(v.detail),
                    v.row,
                )
            });
            totals.dedup_by_key(|v| v.holder.index);
            totals[0].attribution = billing;
            self.choose(&totals, output);
        }
        // A seed lacks a message id. Prefer a matching holder or explicit
        // copy over the first unrelated message with the same request id.
        for i in 0..versions.len() {
            let seed = versions[i];
            if !seed.detail.has_request || seed.key != 0 {
                continue;
            }
            versions[i].key = versions
                .iter()
                .filter(|v| {
                    v.detail.has_request && v.row.key != 0 && v.detail.model == seed.detail.model
                })
                .min_by_key(|v| {
                    (
                        v.holder.index != seed.holder.index,
                        v.copied_from() != Some(self.lists[seed.holder.index].session),
                        !self.related(v.holder.index, seed.holder.index),
                        v.row.key,
                    )
                })
                .map_or(0, |v| v.row.key);
        }
        // Own messages must be matched before copies without line evidence.
        versions.sort_by_key(|v| (v.holder.copied, v.key, v.holder.index, v.row));
        // Keep all possible originals in view. Extracting one must never
        // turn two possible ancestors into a unique match.
        let messages: Vec<_> = versions
            .iter()
            .copied()
            .filter(|v| !v.detail.has_request)
            .collect();
        while let Some(first) = versions.first().copied() {
            let same: Vec<_> = versions
                .extract_if(.., |v| {
                    v.detail.has_request == first.detail.has_request
                        && v.detail.model == first.detail.model
                        && (v.key == first.key
                            || !v.detail.has_request
                                && self.inherited_message(first, *v, &messages))
                })
                .collect();
            self.choose(&same, output);
        }
    }

    // A copied line with a new id needs a unique original in its history.
    // Never let this fallback take a line that already matches an original.
    fn inherited_message(&self, a: Version<'_>, b: Version<'_>, messages: &[Version<'_>]) -> bool {
        let same_model = messages.iter().filter(|v| v.detail.model == b.detail.model);
        let own = same_model.clone().filter(|v| !v.holder.copied);
        if !b.holder.copied || own.clone().any(|v| v.key == b.key) {
            return false;
        }
        let (i, j) = (a.holder.index, b.holder.index);
        if a.holder.copied {
            // A gateway may reuse its message id twice in the same file.
            // Two orphans can be paired by history only if both are unique.
            return (self.related(i, j)
                || a.copied_from().is_some() && a.copied_from() == b.copied_from())
                && !same_model.filter(|v| v.holder.copied).any(|v| {
                    v.holder.index == i && v.key != a.key || v.holder.index == j && v.key != b.key
                });
        }
        let mut matches = own.filter(|v| {
            self.above(v.holder.index, j)
                || b.copied_from() == Some(self.lists[v.holder.index].session)
        });
        matches.next().is_some_and(|v| v.key == a.key) && matches.all(|v| v.key == a.key)
    }

    fn choose<'a>(&mut self, versions: &[Version<'a>], output: &mut [Decisions<'a>]) {
        let mut billing = Attribution::default();
        let mut named = Vec::new();
        let mut holders = Vec::<Holder>::new();
        for v in versions {
            billing = billing.join(v.attribution);
            if let LineOrigin::Copied { from: Some(id), .. } = v.detail.origin {
                named.push(id);
            }
            for other in &holders {
                if other.index != v.holder.index {
                    *self
                        .shared
                        .entry(pair(other.index, v.holder.index))
                        .or_default() |= !other.copied && !v.holder.copied;
                }
            }
            holders.push(v.holder);
        }
        let (owner, uncertain) = self.owner(&holders, &named);
        let decision = &mut output[owner];
        decision.marks.owner_uncertain += u64::from(uncertain);
        // A later finished line in the same file can correct even a larger
        // reading. Remove superseded lines before comparing across files.
        let latest: Vec<_> = versions
            .iter()
            .copied()
            .filter(|&v| !versions.iter().any(|other| other.corrects(v)))
            .collect();
        let mut best = latest
            .iter()
            .copied()
            .filter(|&v| !latest.iter().any(|other| other.beats(v)));
        let rank = |v: &Version<'a>| {
            let counts = v.counts().unwrap_or_default();
            // Clocks in different files cannot establish a last writer. Prefer
            // more output, then more tokens overall, and retain both readings.
            (
                v.detail.model.is_some(),
                !v.retimed(),
                counts[4],
                counts.into_iter().sum::<u64>(),
                counts,
                v.row.reasoning(v.detail),
                v.detail,
                v.row.key,
                v.holder.index,
            )
        };
        let winner = best
            .clone()
            .max_by_key(rank)
            .expect("a finite set has a maximal version");
        if billing.disagree
            || winner.finished_counts().is_some_and(|chosen| {
                versions
                    .iter()
                    .filter(|v| v.holder.index != winner.holder.index || v.position.is_some())
                    .filter_map(|v| v.finished_counts())
                    .any(|n| n != chosen)
            })
            || winner.detail.is_finished
                && best.any(|v| {
                    v.counts() != winner.counts()
                        || v.detail.parts != winner.detail.parts
                        || v.detail.speed != winner.detail.speed
                        || v.detail.service_tier != winner.detail.service_tier
                        || v.detail.region != winner.detail.region
                })
        {
            self.record_disagreement(versions, winner, decision);
        }
        let original = |v: &&Version<'_>| !v.retimed();
        let at = versions
            .iter()
            .filter(|v| v.holder.index == owner)
            .filter(original)
            .map(|v| v.row.at(v.detail))
            .min()
            .or_else(|| {
                versions
                    .iter()
                    .filter(original)
                    .map(|v| v.row.at(v.detail))
                    .min()
            })
            .unwrap_or_else(|| {
                decision.marks.day_uncertain += 1;
                versions
                    .iter()
                    .filter(|v| v.holder.index == owner)
                    .map(|v| v.row.at(v.detail))
                    .min()
                    .expect("an owner holds a line")
            });
        decision.winners.push(Winner {
            class: billing.class,
            at,
            row: winner.row,
            detail: winner.detail,
        });
    }

    fn record_disagreement(
        &self,
        versions: &[Version<'_>],
        winner: Version<'_>,
        decision: &mut Decisions<'_>,
    ) {
        decision.marks.disagree += 1;
        let start = decision.versions.len();
        decision.versions.extend(versions.iter().filter_map(|v| {
            Some(UsageVersion {
                id: winner.row.id(winner.detail),
                holder: self.lists[v.holder.index].session,
                tokens: v.finished_counts()?,
                selected: std::ptr::eq(v.row, winner.row),
            })
        }));
        decision.versions[start..].sort_unstable();
    }
}

fn pair(a: usize, b: usize) -> (usize, usize) {
    (a.min(b), a.max(b))
}
