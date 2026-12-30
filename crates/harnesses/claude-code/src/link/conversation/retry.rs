//! Failed request attempts to their call, and the cut and fallback marks.
//!
//! The rule reads one chain at a time in file order: a session's main transcript, or one
//! subagent's file, which is its own session. Each attempt takes the prompt of the nearest
//! `user` line above it. A failed attempt (one no call names as its own) links to the next
//! call whose own attempt has the same digest and prompt. A call is fallback-marked when its
//! digest is new in the chain, the attempt just before its own is a failed one with another
//! digest, and no `user` or `assistant` line lies between the two; then, unless a call of that
//! prompt carries the earlier digest, that attempt and the failed attempts with its digest
//! directly before it link to the marked call. A call is cut-marked when its
//! `usage.iterations` is empty or a cut notice follows it.

use std::collections::BTreeSet;

use scry_pipeline::{LinkInput, Linker, Related};
use scry_schema::{
    CLAUDE_CODE_RETRY_LINKER, CoreRow, CoreTable, EdgeKind, EventId, Link, LinkerId, MarkKind,
    MessageRole, NativeId, TurnId, UnitKind,
};

use crate::TRANSCRIPT;
use crate::normalize::conversation::{EMPTY_ITERATIONS, STREAM_CUT_CAUSE};

/// Links one session's failed attempts and marks its cut and fallback calls.
pub(crate) struct Retry {
    id: LinkerId,
}

impl Retry {
    pub(crate) fn new() -> Self {
        Self {
            id: CLAUDE_CODE_RETRY_LINKER.parse().expect("a valid linker id"),
        }
    }
}

impl Linker for Retry {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        1
    }

    fn unit(&self) -> UnitKind {
        UnitKind::Session
    }

    // The session end settles the unit before the idle timeout.
    fn reads(&self) -> &[CoreTable] {
        &[
            CoreTable::LlmCall,
            CoreTable::ClaudeCodeApiRequest,
            CoreTable::ClaudeCodeLlmCallEnd,
            CoreTable::Message,
            CoreTable::SessionEnd,
        ]
    }

    fn related(&self) -> Related {
        Related::Nothing
    }

    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        links(&chain(input.rows))
    }
}

/// A line of a chain at its byte offset in the chain's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Placed {
    pub(crate) offset: u64,
    pub(crate) line: ChainLine,
}

/// One transcript line as the rule reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChainLine {
    /// A `user` line, with its `promptId`.
    User { prompt: Option<TurnId> },
    /// An `assistant` line; a cut notice marks the call before it.
    Assistant { is_cut_notice: bool },
    /// An `api-request` line: one HTTP attempt.
    Attempt(Attempt),
    /// A call's first line.
    Call(Call),
}

/// One HTTP attempt, from its `api-request` line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Attempt {
    /// The attempt row's `event_id`.
    pub(crate) id: EventId,
    /// Its `requestDigest`, `None` when the line has none.
    pub(crate) digest: Option<NativeId>,
}

/// A transcript call, at its first line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Call {
    /// The call row's `event_id`.
    pub(crate) id: EventId,
    /// The attempt its `requestRef` names.
    pub(crate) own_attempt: Option<EventId>,
    /// Whether its stop line's `usage.iterations` was `[]`: a cut response kept as the call.
    pub(crate) has_empty_iterations: bool,
}

/// The unit's chain, in file order; rows without an offset can't be placed and are left out.
pub(crate) fn chain(rows: &[CoreRow]) -> Vec<Placed> {
    let cut_ends: BTreeSet<EventId> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::ClaudeCodeLlmCallEnd(end)
                if end.header.attributes.contains_key(EMPTY_ITERATIONS) =>
            {
                Some(end.header.event_id)
            }
            _ => None,
        })
        .collect();
    let mut chain: Vec<Placed> = rows
        .iter()
        .filter_map(|row| match row {
            CoreRow::Message(message) => Some(Placed {
                offset: message.source_offset?,
                line: match message.role {
                    MessageRole::User => ChainLine::User {
                        prompt: message.turn_id,
                    },
                    MessageRole::Assistant | MessageRole::System | MessageRole::Developer => {
                        ChainLine::Assistant {
                            is_cut_notice: message.header.attributes.contains_key(STREAM_CUT_CAUSE),
                        }
                    }
                },
            }),
            CoreRow::ClaudeCodeApiRequest(attempt) => Some(Placed {
                offset: attempt.source_offset,
                line: ChainLine::Attempt(Attempt {
                    id: attempt.header.event_id,
                    digest: attempt.request_digest.clone(),
                }),
            }),
            // A compaction's summary call comes from OTel and is never a link target. OTel calls
            // carry no offset today; the stream keeps one out of the chain if one ever does.
            CoreRow::LlmCall(call) if call.header.stream.as_str() == TRANSCRIPT => Some(Placed {
                offset: call.source_offset?,
                line: ChainLine::Call(Call {
                    id: call.header.event_id,
                    own_attempt: call.claude_code_api_request_id.map(EventId::from),
                    has_empty_iterations: cut_ends.contains(&call.header.event_id),
                }),
            }),
            _ => None,
        })
        .collect();
    sort(&mut chain);
    chain
}

/// Orders a chain by offset; a call follows the message row of its own line.
pub(crate) fn sort(chain: &mut [Placed]) {
    chain.sort_by_key(|placed| {
        let rank = match placed.line {
            ChainLine::User { .. } | ChainLine::Assistant { .. } | ChainLine::Attempt(_) => 0,
            ChainLine::Call(_) => 1,
        };
        (placed.offset, rank)
    });
}

/// An attempt with its place in the chain and its prompt.
struct AttemptAt<'c> {
    position: usize,
    line: &'c Attempt,
    prompt: Option<TurnId>,
    /// The index of the call that names it as its own.
    call_index: Option<usize>,
}

impl AttemptAt<'_> {
    /// What links a failed attempt to a call: the digest within one prompt, since the same text
    /// sent again after an interrupt has the same digest.
    fn key(&self) -> Option<(&NativeId, Option<TurnId>)> {
        Some((self.line.digest.as_ref()?, self.prompt))
    }

    /// Whether no call names it as its own.
    const fn is_failed(&self) -> bool {
        self.call_index.is_none()
    }
}

/// A call with its place in the chain and the index of its own attempt.
struct CallAt<'c> {
    position: usize,
    line: &'c Call,
    /// The index of its own attempt.
    attempt_index: Option<usize>,
}

/// The links and marks of one chain, sorted.
pub(crate) fn links(chain: &[Placed]) -> Vec<Link> {
    let reading = Reading::new(chain);
    let mut links = BTreeSet::new();
    reading.link_by_digest(&mut links);
    reading.link_fallbacks(&mut links);
    reading.mark_cuts(&mut links);
    links.into_iter().collect()
}

/// A chain's attempts and calls, each with its place in the chain.
struct Reading<'c> {
    chain: &'c [Placed],
    attempts: Vec<AttemptAt<'c>>,
    calls: Vec<CallAt<'c>>,
}

impl<'c> Reading<'c> {
    fn new(chain: &'c [Placed]) -> Self {
        // Each attempt takes the prompt of the nearest user line above it.
        let mut prompt = None;
        let mut attempts = Vec::new();
        let mut calls = Vec::new();
        for (position, placed) in chain.iter().enumerate() {
            match &placed.line {
                ChainLine::User { prompt: Some(id) } => prompt = Some(*id),
                ChainLine::Attempt(line) => attempts.push(AttemptAt {
                    position,
                    line,
                    prompt,
                    call_index: None,
                }),
                ChainLine::Call(line) => calls.push(CallAt {
                    position,
                    line,
                    attempt_index: None,
                }),
                ChainLine::User { prompt: None } | ChainLine::Assistant { .. } => {}
            }
        }
        for (index, call) in calls.iter_mut().enumerate() {
            call.attempt_index = attempts
                .iter()
                .position(|attempt| Some(attempt.line.id) == call.line.own_attempt);
            if let Some(own) = call.attempt_index {
                attempts[own].call_index = Some(index);
            }
        }
        Self {
            chain,
            attempts,
            calls,
        }
    }

    /// Whether a `user` or `assistant` line lies between attempts `first` and `last`.
    fn has_message_between(&self, first: usize, last: usize) -> bool {
        let (start, end) = (self.attempts[first].position, self.attempts[last].position);
        self.chain[start + 1..end].iter().any(|placed| {
            matches!(
                placed.line,
                ChainLine::User { .. } | ChainLine::Assistant { .. }
            )
        })
    }

    /// The digest and prompt of a call's own attempt.
    fn call_key(&self, call: &CallAt<'_>) -> Option<(&NativeId, Option<TurnId>)> {
        call.attempt_index.and_then(|own| self.attempts[own].key())
    }

    /// A failed attempt links to the next call of its prompt with its digest.
    fn link_by_digest(&self, links: &mut BTreeSet<Link>) {
        for attempt in self.attempts.iter().filter(|attempt| attempt.is_failed()) {
            let Some(wanted) = attempt.key() else {
                continue;
            };
            let target = self
                .calls
                .iter()
                .filter(|call| call.position > attempt.position)
                .find(|call| self.call_key(call) == Some(wanted));
            if let Some(call) = target {
                links.insert(attempt_of(attempt.line.id, call.line.id));
            }
        }
    }

    /// A non-streaming fallback gets a new digest, so the streaming attempts just before it
    /// link by position.
    fn link_fallbacks(&self, links: &mut BTreeSet<Link>) {
        for call in &self.calls {
            let Some(own) = call.attempt_index.filter(|own| *own > 0) else {
                continue;
            };
            let before = own - 1;
            let digest = self.attempts[own].line.digest.as_ref();
            let is_new = digest.is_some_and(|digest| {
                self.attempts[..own]
                    .iter()
                    .all(|attempt| attempt.line.digest.as_ref() != Some(digest))
            });
            let is_fallback = is_new
                && self.attempts[before].is_failed()
                && self.attempts[before].line.digest.as_ref() != digest
                && !self.has_message_between(before, own);
            if !is_fallback {
                continue;
            }
            links.insert(Link::Mark {
                kind: MarkKind::FallbackCall,
                child: call.line.id,
            });
            let repair_key = self.attempts[before].key();
            if self
                .calls
                .iter()
                .any(|other| self.call_key(other) == repair_key)
            {
                continue;
            }
            let mut index = before;
            loop {
                links.insert(attempt_of(self.attempts[index].line.id, call.line.id));
                let Some(earlier) = index.checked_sub(1) else {
                    break;
                };
                let is_same_run = self.attempts[earlier].is_failed()
                    && self.attempts[earlier].line.digest == self.attempts[before].line.digest
                    && !self.has_message_between(earlier, index);
                if !is_same_run {
                    break;
                }
                index = earlier;
            }
        }
    }

    /// A cut response kept as the call: its iterations are empty, or a cut notice follows it.
    fn mark_cuts(&self, links: &mut BTreeSet<Link>) {
        let mut last_call = None;
        for placed in self.chain {
            match &placed.line {
                ChainLine::Call(call) => {
                    last_call = Some(call.id);
                    if call.has_empty_iterations {
                        links.insert(cut(call.id));
                    }
                }
                ChainLine::Assistant {
                    is_cut_notice: true,
                } => {
                    if let Some(call) = last_call {
                        links.insert(cut(call));
                    }
                }
                ChainLine::User { .. } | ChainLine::Assistant { .. } | ChainLine::Attempt(_) => {}
            }
        }
    }
}

const fn attempt_of(attempt: EventId, call: EventId) -> Link {
    Link::Edge {
        kind: EdgeKind::AttemptOf,
        child: attempt,
        parent: call,
    }
}

const fn cut(call: EventId) -> Link {
    Link::Mark {
        kind: MarkKind::CutCall,
        child: call,
    }
}

#[cfg(test)]
mod tests;
