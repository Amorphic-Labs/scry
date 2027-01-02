//! Store full ids and nanosecond times. A session usually repeats the same few
//! models and pricing attributes, so rows refer to them by index. Outsize counts
//! and iterations live alongside those attributes, off the common path.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use scry_schema::{
    EventId, InferenceGeo, LlmCallId, ModelId, ServiceTier, SessionId, Speed, UsageSource,
};
use serde::Serialize;
use thiserror::Error;

use crate::{CallKey, CallLine, Held, LineOrigin, ModelCallLine, Tokens};

/// Index of an account, identity, billing kind and turn starter in the caller's
/// class dictionary. Zero is unknown. All holders use the same dictionary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ClassId(pub u32);

/// Billing classes by call id. A missing entry never makes a call disappear.
pub type CallFacts = HashMap<EventId, ClassId>;

/// The class is stored beside the detail but excluded from version comparisons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Attribution {
    pub class: ClassId,
    pub disagree: bool,
}

impl Attribution {
    pub(crate) fn join(self, other: Self) -> Self {
        // The larger id breaks ties consistently and always beats unknown.
        Self {
            class: self.class.max(other.class),
            disagree: self.disagree
                || other.disagree
                || self.class.0 != 0 && other.class.0 != 0 && self.class != other.class,
        }
    }
}

/// A batch the list cannot accept.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum JoinError {
    /// The receiving list belongs to a different session.
    #[error("line belongs to another session {0}")]
    OtherSession(SessionId),
    /// The stores hold signed nanoseconds.
    #[error("line time outside the range of signed nanoseconds")]
    Time,
    /// The list has more distinct attributes than a row index can address.
    #[error("too many distinct call attributes in one session")]
    TooManyAttributes,
}

/// Everything known about one holder, including marks received before or after the calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallList {
    pub(crate) session: SessionId,
    pub(crate) parent: Option<(i64, SessionId)>,
    pub(crate) launcher: Option<EventId>,
    pub(crate) own_times: Box<[i64]>,
    pub(crate) copies_end: Option<i64>,
    pub(crate) copied_without_counts: bool,
    pub(crate) covered: Box<[LlmCallId]>,
    pub(crate) totals: Box<[SessionTotal]>,
    pub(crate) calls: Box<[Row]>,
    pub(crate) details: Box<[(Detail, Attribution)]>,
    pub(crate) tools: Box<[Tool]>,
    pub(crate) copied_tools: Box<[EventId]>,
}

/// One model's cumulative reading. The series changes when its counter restarts.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SessionTotal {
    pub offset: u64,
    pub series: LlmCallId,
    pub file: Option<EventId>,
    pub at: i64,
    pub observed: bool,
    pub model: ModelId,
    pub tokens: Tokens,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Tool {
    pub id: EventId,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Row {
    pub event: EventId,
    pub key: u32,
    millis: i32,
    offset: u32,
    pub detail: u32,
    read: u16,
    reasoning: u16,
    counts: [u16; 4],
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Detail {
    // File timestamps usually have millisecond precision. Keep the other
    // nanoseconds and the common high part here so the offset fits in the row.
    epoch: i64,
    pub file: Option<(EventId, u32)>,
    pub has_request: bool,
    pub offset_high: Option<u32>,
    pub model: Option<ModelId>,
    pub origin: LineOrigin,
    pub source: UsageSource,
    pub is_finished: bool,
    pub speed: Option<Speed>,
    pub service_tier: Option<ServiceTier>,
    pub region: Option<InferenceGeo>,
    pub parts: Box<[(Option<ModelId>, Tokens)]>,
    // High words repeat even when each reading differs.
    read_high: u16,
    reasoning_high: u16,
    tokens: Reading,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Reading {
    Inline([bool; 6]),
    Missing,
    Wide(Tokens),
}

impl Row {
    pub(crate) fn at(&self, detail: &Detail) -> i64 {
        detail.epoch + i64::from(self.millis) * 1_000_000
    }

    pub(crate) fn position(&self, detail: &Detail) -> Option<(EventId, u64)> {
        let (file, high) = detail.file?;
        Some((file, (u64::from(high) << 32) | u64::from(self.offset)))
    }

    pub(crate) fn id(&self, detail: &Detail) -> CallKey {
        if let Some(offset) = self.total_offset(detail) {
            CallKey::RunningTotal {
                call: LlmCallId::from_bytes(*self.event.as_bytes()),
                offset,
            }
        } else if detail.has_request {
            CallKey::Request {
                call: LlmCallId::from_bytes(*self.event.as_bytes()),
                message: self.key,
            }
        } else {
            CallKey::Message {
                message: self.event,
                line: self.key,
            }
        }
    }

    pub(crate) fn total_offset(&self, detail: &Detail) -> Option<u64> {
        detail
            .offset_high
            .map(|high| (u64::from(high) << 32) | u64::from(self.key))
    }

    pub(crate) fn tokens(&self, detail: &Detail) -> Option<Tokens> {
        match detail.tokens {
            Reading::Missing => None,
            Reading::Wide(tokens) => Some(tokens),
            Reading::Inline(known) => {
                let [input, short, long, output] = self.counts.map(u32::from);
                let read = u32::from(self.read) | (u32::from(detail.read_high) << 16);
                Some(Tokens([input, read, short, long, output, 0], known))
            }
        }
    }

    pub(crate) fn reasoning(&self, detail: &Detail) -> u32 {
        u32::from(self.reasoning) | (u32::from(detail.reasoning_high) << 16)
    }

    fn packed(at: i64, line: ModelCallLine) -> (Self, Detail) {
        let ModelCallLine {
            position,
            id,
            model,
            tokens,
            origin,
            source,
            is_finished,
            speed,
            service_tier,
            region,
            parts,
            reasoning,
        } = line;
        let (has_request, key, offset_high) = match id {
            CallKey::Request { message, .. } => (true, message, None),
            CallKey::Message { line, .. } => (false, line, None),
            CallKey::RunningTotal { offset, .. } => {
                let low = u32::try_from(offset & u64::from(u32::MAX)).expect("low word");
                let high = u32::try_from(offset >> 32).expect("high word");
                (true, low, Some(high))
            }
        };
        let [low, high, upper, top] = reasoning.to_le_bytes();
        let mut read_high = 0;
        let millis = i32::try_from(at / 1_000_000 % (1 << 31)).expect("low milliseconds");
        let mut row = Self {
            event: id.event(),
            key,
            millis,
            offset: position.map_or(0, |(_, offset)| {
                u32::try_from(offset & u64::from(u32::MAX)).expect("low word")
            }),
            detail: 0,
            read: 0,
            reasoning: u16::from_le_bytes([low, high]),
            counts: [0; 4],
        };
        let tokens = match tokens {
            None => Reading::Missing,
            Some(Tokens([input, read, short, long, output, 0], known))
                if let [Ok(input), Ok(short), Ok(long), Ok(output)] =
                    [input, short, long, output].map(u16::try_from) =>
            {
                row.counts = [input, short, long, output];
                let [a, b, c, d] = read.to_le_bytes();
                row.read = u16::from_le_bytes([a, b]);
                read_high = u16::from_le_bytes([c, d]);
                Reading::Inline(known)
            }
            Some(tokens) => Reading::Wide(tokens),
        };
        (
            row,
            Detail {
                epoch: at - i64::from(millis) * 1_000_000,
                file: position
                    .map(|(file, offset)| (file, u32::try_from(offset >> 32).expect("high word"))),
                has_request,
                offset_high,
                model,
                origin,
                source,
                is_finished,
                speed,
                service_tier,
                region,
                parts,
                read_high,
                reasoning_high: u16::from_le_bytes([upper, top]),
                tokens,
            },
        )
    }
}

impl CallList {
    /// An empty holder, before any of its files have arrived.
    pub fn new(session: SessionId) -> Self {
        Self {
            session,
            parent: None,
            launcher: None,
            own_times: Box::default(),
            copies_end: None,
            copied_without_counts: false,
            covered: Box::default(),
            totals: Box::default(),
            calls: Box::default(),
            details: Box::default(),
            tools: Box::default(),
            copied_tools: Box::default(),
        }
    }

    /// Join a batch as a set. The order of records, batch boundaries and rereads
    /// have no effect. A rejected batch leaves the list untouched.
    pub fn join(&mut self, lines: impl IntoIterator<Item = CallLine>) -> Result<(), JoinError> {
        let mut next = Self::new(self.session);
        let mut tools = Vec::new();
        let mut own_times = Vec::new();
        let mut copied = Vec::new();
        let mut covered = Vec::new();
        let mut totals = Vec::new();
        let mut rows = Vec::new();
        let mut attributes = BTreeMap::new();
        for CallLine { session, at, holds } in lines {
            if session != self.session {
                return Err(JoinError::OtherSession(session));
            }
            let at = at.timestamp_nanos_opt().ok_or(JoinError::Time)?;
            match holds {
                Held::Model(ModelCallLine {
                    id:
                        CallKey::RunningTotal {
                            call: series,
                            offset,
                        },
                    source: UsageSource::Unlisted,
                    position,
                    is_finished,
                    model,
                    tokens,
                    ..
                }) => {
                    if let (Some(model), Some(tokens)) = (model, tokens) {
                        totals.push(SessionTotal {
                            offset,
                            series,
                            file: position.map(|(file, _)| file),
                            at,
                            observed: is_finished,
                            model,
                            tokens,
                        });
                    }
                }
                Held::Model(call) => {
                    let (mut row, detail) = Row::packed(at, call);
                    let index = attributes.len();
                    row.detail = u32::try_from(*attributes.entry(detail).or_insert(index))
                        .map_err(|_| JoinError::TooManyAttributes)?;
                    rows.push(row);
                }
                Held::Tool {
                    id,
                    is_copied: true,
                } => copied.push(id),
                Held::Tool {
                    id,
                    is_copied: false,
                } => tools.push(Tool { id, at }),
                Held::Parent(parent) => next.parent = next.parent.max(Some((at, parent))),
                Held::LaunchedBy(tool) => next.launcher = next.launcher.max(Some(tool)),
                Held::Own => own_times.push(at),
                Held::CopiesEnd => next.copies_end = next.copies_end.max(Some(at)),
                Held::CoveredTotal(id) => covered.push(id),
                Held::CopiedWithoutCounts => next.copied_without_counts = true,
            }
        }
        remap(&mut rows, attributes.values().copied())?;
        rows.sort_unstable();
        rows.dedup();
        next.calls = rows.into();
        next.details = attributes
            .into_keys()
            .map(|d| (d, Attribution::default()))
            .collect();
        next.covered = covered.into();
        next.totals = totals.into();
        next.tools = tools.into();
        next.own_times = own_times.into();
        next.copied_tools = copied.into();
        self.merge(next)
    }

    /// Replace billing classes from a complete snapshot. Missing ids become
    /// unknown. Unchanged lists remain shared with the previous count.
    pub fn set_facts(self: &mut Arc<Self>, facts: &CallFacts) -> Result<(), JoinError> {
        let classes: Vec<_> = self
            .calls
            .iter()
            .map(|row| Attribution {
                class: facts.get(&row.event).copied().unwrap_or_default(),
                disagree: false,
            })
            .collect();
        if self
            .calls
            .iter()
            .map(|r| self.attribution(r))
            .eq(classes.iter().copied())
        {
            return Ok(());
        }
        let updated = IndexedCalls::new(
            self.calls
                .iter()
                .zip(classes)
                .map(|(row, class)| (row, self.detail(row), class)),
        )?;
        let list = Arc::make_mut(self);
        list.calls = updated.rows;
        list.details = updated.details;
        Ok(())
    }

    /// Combine independently read batches of the same session. A known class
    /// survives a reread. Different known classes keep the larger id and mark
    /// one disagreement on the call.
    pub fn merge(&mut self, mut next: Self) -> Result<(), JoinError> {
        if self.session != next.session {
            return Err(JoinError::OtherSession(next.session));
        }
        next.parent = self.parent.max(next.parent);
        next.launcher = self.launcher.max(next.launcher);
        next.copies_end = self.copies_end.max(next.copies_end);
        next.copied_without_counts |= self.copied_without_counts;
        if next.calls.is_empty() {
            next.calls = std::mem::take(&mut self.calls);
            next.details = std::mem::take(&mut self.details);
        } else if !self.calls.is_empty() {
            // New versions and rereads may arrive without their billing facts.
            let mut lines: Vec<_> = [&*self, &next]
                .into_iter()
                .flat_map(|list| {
                    list.calls
                        .iter()
                        .map(|r| (r, list.detail(r), list.attribution(r)))
                })
                .collect();
            // A reused request id can stand for several messages or models.
            lines.sort_unstable_by_key(call_key);
            for group in lines.chunk_by_mut(|a, b| call_key(a) == call_key(b)) {
                let class = group
                    .iter()
                    .map(|&(_, _, class)| class)
                    .fold(Attribution::default(), Attribution::join);
                for (_, _, current) in group {
                    *current = class;
                }
            }
            let merged = IndexedCalls::new(lines.into_iter())?;
            next.calls = merged.rows;
            next.details = merged.details;
        }
        next.covered = union(next.covered, std::mem::take(&mut self.covered)).into();
        next.totals = union(next.totals, std::mem::take(&mut self.totals)).into();
        // All observations are copies only if even the latest unmarked one
        // precedes the directive. An explicit copy never needs its time.
        let mut tools = next.tools.into_vec();
        tools.extend(std::mem::take(&mut self.tools));
        tools.sort_unstable_by_key(|t| (t.id, std::cmp::Reverse(t.at)));
        tools.dedup_by_key(|t| t.id);
        let mut copied = union(next.copied_tools, std::mem::take(&mut self.copied_tools));
        copied.retain(|id| tools.binary_search_by_key(id, |t| t.id).is_err());
        next.tools = tools.into();
        next.copied_tools = copied.into();
        // A later directive can disqualify any prefix of the apparent own lines.
        let mut times = union(next.own_times, std::mem::take(&mut self.own_times));
        if let Some(end) = next.copies_end {
            times.retain(|&at| at >= end);
        }
        next.own_times = times.into();
        *self = next;
        Ok(())
    }

    pub(crate) fn detail(&self, row: &Row) -> &Detail {
        &self.details[row.detail as usize].0
    }

    pub(crate) fn attribution(&self, row: &Row) -> Attribution {
        self.details[row.detail as usize].1
    }

    pub(crate) fn is_copied(&self, row: &Row) -> bool {
        matches!(self.detail(row).origin, LineOrigin::Copied { .. })
            || self.before_directive(row.at(self.detail(row)))
    }

    pub(crate) fn before_directive(&self, at: i64) -> bool {
        self.copies_end.is_some_and(|end| at < end)
    }

    pub(crate) fn tools(&self) -> impl Iterator<Item = (EventId, bool)> + Clone {
        self.tools
            .iter()
            .map(|t| (t.id, self.before_directive(t.at)))
            .chain(self.copied_tools.iter().map(|&id| (id, true)))
    }
}

fn call_key<'a>(
    (row, detail, _): &(&Row, &'a Detail, Attribution),
) -> (CallKey, Option<&'a ModelId>) {
    (row.id(detail), detail.model.as_ref())
}

struct IndexedCalls {
    rows: Box<[Row]>,
    details: Box<[(Detail, Attribution)]>,
}

impl IndexedCalls {
    fn new<'a>(
        lines: impl ExactSizeIterator<Item = (&'a Row, &'a Detail, Attribution)>,
    ) -> Result<Self, JoinError> {
        let mut attributes = BTreeMap::new();
        let mut rows = Vec::with_capacity(lines.len());
        for (row, detail, class) in lines {
            let index = attributes.len();
            let slot = *attributes.entry((detail, class)).or_insert(index);
            rows.push(Row {
                detail: u32::try_from(slot).map_err(|_| JoinError::TooManyAttributes)?,
                ..*row
            });
        }
        remap(&mut rows, attributes.values().copied())?;
        rows.sort_unstable();
        rows.dedup();
        Ok(Self {
            rows: rows.into(),
            details: attributes
                .into_keys()
                .map(|(d, class)| (d.clone(), class))
                .collect(),
        })
    }
}

// Canonical indices make two equal sets identical even after different joins.
fn remap(rows: &mut [Row], indices: impl ExactSizeIterator<Item = usize>) -> Result<(), JoinError> {
    let mut ordered = vec![0; indices.len()];
    for (index, old) in indices.enumerate() {
        ordered[old] = u32::try_from(index).map_err(|_| JoinError::TooManyAttributes)?;
    }
    for row in rows {
        row.detail = ordered[row.detail as usize];
    }
    Ok(())
}

fn union<T: Ord>(batch: Box<[T]>, previous: Box<[T]>) -> Vec<T> {
    let mut all = batch.into_vec();
    all.extend(previous);
    all.sort_unstable();
    all.dedup();
    all
}
