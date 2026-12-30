//! Each sampling try's spans to its call by order, token buckets and timing.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use scry_pipeline::{LinkInput, Linker, Related};
use scry_schema::{
    CODEX_SPAN_LINKER, CodexLlmCallSpanRow, CodexSpanKind, CoreRow, CoreTable, EdgeKind, EventId,
    Link, LinkerId, LlmCallRow, MarkKind, SpanId, TraceId, TurnId, Unit, UnitKind,
};

use crate::normalize::conversation::token_check;

/// Links a turn's usage-bearing tries to non-compaction calls. Repeated token counts must
/// line up at every position. A missing stream can displace a unique, timed match.
/// Each unmatched usage span gets a flag.
pub(crate) struct SpanOf {
    id: LinkerId,
}

impl SpanOf {
    pub(crate) fn new() -> Self {
        Self {
            id: CODEX_SPAN_LINKER.parse().expect("a valid linker id"),
        }
    }
}

/// One sampling try's stored spans.
struct Try<'a> {
    start: DateTime<Utc>,
    spans: Vec<&'a CodexLlmCallSpanRow>,
}

impl Try<'_> {
    fn usages(&self) -> impl Iterator<Item = &CodexLlmCallSpanRow> {
        self.spans
            .iter()
            .copied()
            .filter(|span| span.kind == CodexSpanKind::HandleResponsesUsage)
    }

    fn agrees_with(&self, call: &LlmCallRow) -> bool {
        // Multiple leaves under one parent cannot identify a single call.
        self.usages().count() == 1
            && self
                .spans
                .iter()
                .filter(|span| span.kind == CodexSpanKind::Sampling)
                .count()
                <= 1
            && self.spans.iter().all(|span| {
                span.turn_id
                    .is_none_or(|turn| Some(turn) == call.step.turn_id)
                    && span
                        .session_id
                        .is_none_or(|session| session == call.step.session_id)
            })
    }

    fn last_ms(&self) -> i64 {
        self.spans
            .iter()
            .map(|span| span.end_time.timestamp_millis())
            .max()
            .expect("a try or sampling span identifies each attempt")
    }

    fn timing_agrees(
        &self,
        call: &LlmCallRow,
        is_aligned: bool,
        unnumbered: &BTreeMap<i64, i64>,
    ) -> bool {
        let Some(end) = call.step.end_time else {
            return is_aligned;
        };
        let completed_ms = end.timestamp_millis();
        if let Some((_, &last)) = unnumbered.range(..=completed_ms).next_back()
            && last >= completed_ms
        {
            return false;
        }
        // A previous call can finish in the millisecond this stream opens.
        // The rollout truncates to milliseconds, so it cannot establish order then.
        if self.spans.iter().any(|span| {
            span.kind == CodexSpanKind::ReceivingStream
                && span.start_time.timestamp_millis() >= completed_ms
        }) {
            return false;
        }
        if is_aligned {
            return (self.start.timestamp_millis()..=self.last_ms()).contains(&completed_ms);
        }
        // Recovery needs the actual try interval. A child can outlive its parent.
        self.spans.iter().any(|span| {
            span.kind == CodexSpanKind::TryRunSamplingRequest
                && span.start_time.timestamp_millis() <= completed_ms
                && completed_ms <= span.end_time.timestamp_millis()
        })
    }
}

impl Linker for SpanOf {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        4
    }

    fn unit(&self) -> UnitKind {
        UnitKind::Turn
    }

    // The turn end settles the unit before the idle timeout.
    fn reads(&self) -> &[CoreTable] {
        &[
            CoreTable::LlmCall,
            CoreTable::CodexLlmCallSpan,
            CoreTable::Compaction,
            CoreTable::TurnEnd,
        ]
    }

    fn related(&self) -> Related {
        Related::CodexSpanTraces
    }

    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        let Unit::Turn { turn, .. } = input.unit else {
            return Vec::new();
        };

        // The turn's calls in file order, compaction calls left out.
        let compaction_calls: BTreeSet<EventId> = input
            .rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::Compaction(compaction) => compaction.llm_call_id.map(Into::into),
                _ => None,
            })
            .collect();
        let mut calls: Vec<&LlmCallRow> = input
            .rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::LlmCall(call) => Some(&**call),
                _ => None,
            })
            .filter(|call| {
                call.step.turn_id == Some(turn) && !compaction_calls.contains(&call.header.event_id)
            })
            .collect();
        calls.sort_by_key(|call| (call.header.ts, call.source_offset, call.header.event_id));

        let spans: Vec<&CodexLlmCallSpanRow> = input
            .rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::CodexLlmCallSpan(span) => Some(&**span),
                _ => None,
            })
            .collect();
        let mut turn_tries = tries(turn, &spans);
        turn_tries.sort_by_key(|found| {
            (
                found.start,
                found.usages().map(|usage| usage.header.event_id).min(),
            )
        });
        let mut numbered = Vec::new();
        let mut unnumbered = BTreeMap::new();
        let mut latest_ms = i64::MIN;
        let mut stream_count = 0;
        for chain in &turn_tries {
            if chain.usages().next().is_some() {
                numbered.push(Attempt {
                    stream_position: stream_count,
                    chain,
                });
            } else {
                // A partial try can own a completion even if its receiving stream was lost.
                // Keep the latest end through each start so nested intervals also veto a match.
                latest_ms = latest_ms.max(chain.last_ms());
                unnumbered.insert(chain.start.timestamp_millis(), latest_ms);
            }
            if chain
                .spans
                .iter()
                .any(|span| span.kind == CodexSpanKind::ReceivingStream)
            {
                stream_count += 1;
            }
        }
        let parents = call_positions(&calls, &numbered, &unnumbered);
        let mut links = Vec::new();
        for (attempt, parent) in numbered.iter().zip(parents) {
            if let Some(parent) = parent {
                links.extend(attempt.chain.spans.iter().map(|span| Link::Edge {
                    kind: EdgeKind::SpanOf,
                    child: span.header.event_id,
                    parent: calls[parent].header.event_id,
                }));
            } else {
                links.extend(attempt.chain.usages().map(|usage| Link::Mark {
                    kind: MarkKind::FlaggedSpan,
                    child: usage.header.event_id,
                }));
            }
        }
        links
    }
}

/// A numbered try and its position among streams, including those without usage.
struct Attempt<'a> {
    stream_position: usize,
    chain: &'a Try<'a>,
}

/// All occurrences of the same five buckets in a turn.
#[derive(Default)]
struct Positions {
    calls: Vec<usize>,
    attempts: Vec<usize>,
}

fn call_positions(
    calls: &[&LlmCallRow],
    attempts: &[Attempt<'_>],
    unnumbered: &BTreeMap<i64, i64>,
) -> impl Iterator<Item = Option<usize>> {
    let mut groups = HashMap::<_, Positions>::new();
    for (index, call) in calls.iter().enumerate() {
        groups
            .entry(token_check(call.tokens))
            .or_default()
            .calls
            .push(index);
    }
    for (index, attempt) in attempts.iter().enumerate() {
        for usage in attempt.chain.usages() {
            groups.entry(usage.check).or_default().attempts.push(index);
        }
    }

    // Repeated signatures must agree at every position before we attach any of them.
    let mut candidates = vec![None; attempts.len()];
    for group in groups.values() {
        let is_aligned = group.calls == group.attempts;
        if !is_aligned && (group.calls.len() != 1 || group.attempts.len() != 1) {
            continue;
        }
        let pairs = group.attempts.iter().zip(&group.calls);
        if pairs.clone().all(|(&attempt, &call)| {
            let chain = attempts[attempt].chain;
            chain.agrees_with(calls[call])
                && chain.timing_agrees(calls[call], is_aligned, unnumbered)
        }) {
            for (&attempt, &call) in pairs {
                candidates[attempt] = Some(call);
            }
        }
    }
    ordered_positions(candidates, attempts, calls.len())
}

fn ordered_positions(
    mut candidates: Vec<Option<usize>>,
    attempts: &[Attempt<'_>],
    call_count: usize,
) -> impl Iterator<Item = Option<usize>> {
    // Include backward displacements in the order check. Taking the first side of
    // an inversion would give it a call by accident of traversal order.
    let mut next = call_count;
    let mut limits = vec![call_count; candidates.len()];
    for (&candidate, limit) in candidates.iter().zip(&mut limits).rev() {
        *limit = next;
        if let Some(index) = candidate {
            next = next.min(index);
        }
    }

    let mut start = 0;
    for (position, (candidate, end)) in candidates.iter_mut().zip(limits).enumerate() {
        let Some(index) = *candidate else {
            continue;
        };
        // Each earlier stream can explain at most one earlier call, even if it lost
        // its usage. Only a surplus of calls proves that a whole stream is missing.
        if index != position
            && (index <= attempts[position].stream_position || !(start..end).contains(&index))
        {
            *candidate = None;
        }
        start = start.max(index + 1);
    }
    candidates.into_iter()
}

/// The turn's tries with their stored spans, found by the try span or its `codex.sampling`
/// child, both of which carry the turn; the turn's traces may hold other turns' tries too.
fn tries<'a>(turn: TurnId, spans: &[&'a CodexLlmCallSpanRow]) -> Vec<Try<'a>> {
    // Each try by its trace and its `try_run_sampling_request` span id.
    let mut tries: HashMap<(&'a TraceId, &'a SpanId), Try<'a>> = HashMap::new();
    for &span in spans.iter().filter(|span| span.turn_id == Some(turn)) {
        let try_span = match (span.kind, &span.parent_span_id) {
            (CodexSpanKind::TryRunSamplingRequest, _) => &span.span_id,
            (CodexSpanKind::Sampling, Some(parent)) => parent,
            _ => continue,
        };
        let entry = tries.entry((&span.trace_id, try_span)).or_insert(Try {
            start: span.start_time,
            spans: Vec::new(),
        });
        entry.start = entry.start.min(span.start_time);
    }
    let parent_of = |span: &'a CodexLlmCallSpanRow| {
        span.parent_span_id
            .as_ref()
            .map(|parent| (&span.trace_id, parent))
    };
    for &span in spans {
        let key = match span.kind {
            CodexSpanKind::TryRunSamplingRequest => Some((&span.trace_id, &span.span_id)),
            CodexSpanKind::Sampling | CodexSpanKind::ReceivingStream => parent_of(span),
            CodexSpanKind::HandleResponsesUsage => None,
        };
        if let Some(found) = key.and_then(|key| tries.get_mut(&key)) {
            found.spans.push(span);
        }
    }
    // A usage span sits under its try's `receiving_stream`.
    let receiving: HashMap<(&TraceId, &SpanId), (&TraceId, &SpanId)> = tries
        .iter()
        .flat_map(|(&key, found)| {
            found
                .spans
                .iter()
                .filter(|span| span.kind == CodexSpanKind::ReceivingStream)
                .map(move |&span| ((&span.trace_id, &span.span_id), key))
        })
        .collect();
    for &span in spans
        .iter()
        .filter(|span| span.kind == CodexSpanKind::HandleResponsesUsage)
    {
        let key = parent_of(span).and_then(|parent| receiving.get(&parent));
        if let Some(found) = key.and_then(|key| tries.get_mut(key)) {
            found.spans.push(span);
        }
    }
    tries.into_values().collect()
}
