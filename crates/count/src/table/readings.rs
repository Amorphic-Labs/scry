//! Claude Code includes unlisted work and subagents in the session's cumulative totals.
//! Subtract only after resolving ownership, repeated blocks and iterations.

use super::{CallTable, Cell, CellView, CountedCall, Prices, QUARTER, Session, Sum, Usage};
use crate::catalog::model_name;
use crate::list::SessionTotal;
use crate::{CallKey, CallList, ClassId, LineOrigin, PriceBook, Tokens};
use chrono::DateTime;
use scry_schema::{SessionId, UsageSource};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

struct Rise<'a> {
    reading: &'a SessionTotal,
    since: Option<i64>,
    tokens: Tokens,
}

pub(super) fn reconcile(
    mut sessions: BTreeMap<SessionId, Arc<Session>>,
    prices: &PriceBook,
) -> CallTable {
    if sessions.values().all(|s| s.list.totals.is_empty()) {
        return CallTable(sessions);
    }
    let mut trees = BTreeMap::<_, BTreeSet<_>>::new();
    for (&id, session) in &sessions {
        // When only a fork retained the reply, it can still explain the
        // original's total. Charge the winning copy to that balance once.
        for (detail, _) in &session.list.details {
            if let LineOrigin::Copied {
                from: Some(source), ..
            } = detail.origin
                && sessions
                    .get(&source)
                    .is_some_and(|s| !s.list.totals.is_empty())
            {
                trees.entry(source).or_default().insert((id, true));
            }
        }
        let mut root = session;
        // A fork runs its own counter. An ordinary subagent contributes to the root's total.
        // Bound the walk even when damaged parent links form a cycle.
        for _ in 0..sessions.len() {
            if !root.list.totals.is_empty()
                || root
                    .list
                    .details
                    .iter()
                    .any(|(d, _)| matches!(d.origin, LineOrigin::Copied { .. }))
            {
                break;
            }
            let Some(parent) = root.parent.and_then(|p| sessions.get(&p)) else {
                break;
            };
            if parent.list.session == id {
                break;
            }
            root = parent;
        }
        if !root.list.totals.is_empty() {
            trees
                .entry(root.list.session)
                .or_default()
                .insert((id, false));
        }
    }
    for (id, members) in trees {
        let listed = members.iter().flat_map(|&(member, copies)| {
            let session = &sessions[&member];
            let inherited: BTreeSet<_> = session
                .list
                .calls
                .iter()
                .filter(|row| if copies {
                    matches!(session.list.detail(row).origin, LineOrigin::Copied { from: Some(source), .. } if source == id)
                } else {
                    session.list.is_copied(row)
                })
                .map(|row| row.id(session.list.detail(row)))
                .collect();
            session
                .cells
                .iter()
                .flat_map(|c| c.lines(&session.list))
                .filter(move |call| inherited.contains(&call.id) == copies)
        });
        let extra = balances(&sessions[&id].list, listed, prices);
        let session = Arc::get_mut(sessions.get_mut(&id).expect("root in the count"))
            .expect("the count has not been shared yet");
        session.cells.extend(extra);
    }
    CallTable(sessions)
}

fn balances<'a>(
    list: &CallList,
    listed: impl Iterator<Item = CountedCall<'a>>,
    prices: &PriceBook,
) -> Vec<Cell> {
    let mut listed: Vec<_> = listed.collect();
    listed.sort_by_key(|call| (call.at, call.id));
    let mut rises = increases(list, &listed);
    for call in listed {
        let Some(model) = call.cell.model.as_ref() else {
            return Vec::new();
        };
        let name = model_name(model.as_str());
        let at = call.at.timestamp_nanos_opt().expect("a joined call");
        let mut left = call.sum.tokens;
        // Spend a reply against the first reading that could include it, then
        // earlier surpluses. An absent output count cannot disprove input.
        let split = rises
            .iter()
            .position(|r| r.reading.at >= at)
            .unwrap_or(rises.len());
        let (before, after) = rises.split_at_mut(split);
        for rise in after.iter_mut().chain(before.iter_mut().rev()) {
            if model_name(rise.reading.model.as_str()) != name {
                continue;
            }
            for (amount, n) in left.iter_mut().zip(&mut rise.tokens.0) {
                let taken = (*amount).min(u64::from(*n));
                *amount -= taken;
                *n -= u32::try_from(taken).expect("bounded by a bucket");
            }
            // Older totals combine both cache lifetimes.
            let combined = &mut rise.tokens.0[2];
            let taken = left[3].min(u64::from(*combined));
            left[3] -= taken;
            *combined -= u32::try_from(taken).expect("bounded by the combined writes");
            if left == [0; 6] {
                break;
            }
        }
        // A positive count below the listed usage contradicts that model's
        // summary. A bucket absent from every reading says nothing about it.
        if left != [0; 6]
            && list.totals.iter().any(|reading| {
                model_name(reading.model.as_str()) == name
                    && reading
                        .tokens
                        .0
                        .iter()
                        .zip(left)
                        .any(|(&n, rest)| n > 0 && rest > 0)
            })
        {
            rises.retain(|r| model_name(r.reading.model.as_str()) != name);
        }
    }
    rises
        .into_iter()
        .filter(|r| r.tokens != Tokens::default())
        .map(|r| r.cell(list.session, prices))
        .collect()
}

fn increases<'a>(list: &'a CallList, listed: &[CountedCall<'_>]) -> Vec<Rise<'a>> {
    // Old resumes can share a reply without marking it. A call owned by another
    // session is evidence against starting this holder at zero.
    let owned: BTreeSet<_> = listed.iter().map(|call| call.id.event()).collect();
    let inherited = list.parent.is_some()
        || list.calls.iter().any(|row| {
            list.is_copied(row)
                || list.detail(row).origin == LineOrigin::Own && !owned.contains(&row.event)
        });
    let mut previous = BTreeMap::new();
    let mut rises = Vec::new();
    let mut first_series = None;
    for reading in &list.totals {
        // A restored reading at byte zero takes precedence over an implicit zero.
        if reading.offset == 0 && reading.tokens == Tokens::default() {
            previous.entry(reading.series).or_insert(reading);
            continue;
        }
        let prior = previous.insert(reading.series, reading);
        if reading.offset == 0 || !reading.observed {
            continue;
        }
        let start = *first_series.get_or_insert(reading.offset);
        let Some(prior) = prior else { continue };
        // A carried total can already include the entire original session.
        if prior.offset == 0 && inherited {
            continue;
        }
        let mut tokens = reading.tokens;
        let reset = reading
            .tokens
            .0
            .iter()
            .zip(prior.tokens.0)
            .any(|(&a, b)| a < b);
        // Byte offsets in another file cannot prove a reset. Nor can a lower
        // reading behind the listed calls. Keep the higher baseline for retries.
        if reset
            && (reading.file != prior.file
                || list.calls.iter().any(|row| {
                    let detail = list.detail(row);
                    !list.is_copied(row)
                        && match row.position(detail) {
                            Some((file, offset)) if Some(file) == prior.file => {
                                offset > prior.offset
                            }
                            _ => row.at(detail) >= prior.at,
                        }
                }))
        {
            previous.insert(reading.series, prior);
            continue;
        }
        if !reset {
            for (n, before) in tokens.0.iter_mut().zip(prior.tokens.0) {
                *n -= before;
            }
        }
        let same_series = (prior.offset != 0 || reading.offset == start)
            && !listed.iter().any(|call| {
                let at = call.at.timestamp_nanos_opt().expect("a joined call");
                at > prior.at
                    && at <= reading.at
                    && call.cell.model.as_ref().is_some_and(|m| {
                        model_name(m.as_str()) != model_name(reading.model.as_str())
                    })
            });
        if tokens != Tokens::default() {
            rises.push(Rise {
                reading,
                tokens,
                since: (!reset && same_series).then_some(prior.at),
            });
        }
    }

    rises
}

impl Rise<'_> {
    fn cell(self, session: SessionId, prices: &PriceBook) -> Cell {
        let at = self.reading.at;
        let view = CellView {
            session,
            quarter: at.div_euclid(QUARTER),
            since: self.since.map(DateTime::from_timestamp_nanos),
            model: self.since.map(|_| self.reading.model.clone()),
            class: ClassId::default(),
            source: if self.since.is_some() {
                UsageSource::WorkedOut
            } else {
                UsageSource::Unexplained
            },
            speed: None,
            service_tier: None,
            region: None,
        };
        let usage = Usage {
            id: CallKey::RunningTotal {
                call: self.reading.series,
                offset: self.reading.offset,
            },
            at,
            tokens: Some(self.tokens),
            reasoning: 0,
            first: false,
        };
        let mut cell = Cell {
            rates: Prices::new(prices, &view, at),
            view,
            total: Sum::default(),
            rows: Vec::new(),
            extra: vec![usage],
        };
        cell.total = cell.contribution(usage);
        cell
    }
}
