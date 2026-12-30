//! Each call's requested tier: OTel `response.completed` facets attached to their calls by a
//! session-scoped token join.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use scry_pipeline::{LinkInput, Linker, Related};
use scry_schema::{CODEX_TIER_LINKER, CoreRow, CoreTable, EdgeKind, Link, LinkerId, UnitKind};

use crate::normalize::conversation::token_check;

/// Pairs calls and `response.completed` facets in order within a session. A requested model
/// and five buckets must occur equally often on both sides, with no facet crossing another
/// rollout completion. Compaction calls also log an ordinary `response.completed`.
pub(crate) struct TierOf {
    id: LinkerId,
}

impl TierOf {
    pub(crate) fn new() -> Self {
        Self {
            id: CODEX_TIER_LINKER.parse().expect("a valid linker id"),
        }
    }
}

impl Linker for TierOf {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        2
    }

    fn unit(&self) -> UnitKind {
        UnitKind::Session
    }

    // The session end settles the unit before the idle timeout.
    fn reads(&self) -> &[CoreTable] {
        &[
            CoreTable::LlmCall,
            CoreTable::LlmCallOtel,
            CoreTable::SessionEnd,
        ]
    }

    fn related(&self) -> Related {
        Related::Nothing
    }

    // A continuously active session may never reach the idle deadline.
    // Each pass rechecks the whole session, including previously linked groups.
    fn wait_max(&self) -> Option<Duration> {
        Some(Duration::from_mins(30))
    }

    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        let mut calls: Vec<_> = input
            .rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::LlmCall(call) => Some(call),
                _ => None,
            })
            .collect();
        calls.sort_by_key(|call| (call.header.ts, call.source_offset));
        let mut facets: Vec<_> = input
            .rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::LlmCallOtel(facet) => Some(facet),
                _ => None,
            })
            .collect();
        facets.sort_by_key(|facet| (facet.header.ts, facet.header.event_id));

        // As in calls_sql, a different or missing model can be a separate OTel-only
        // call. Linking its facet as well would attribute it to two calls.
        let mut remaining = HashMap::<_, VecDeque<_>>::new();
        for (index, facet) in facets.iter().enumerate() {
            remaining
                .entry((facet.check, facet.requested_model.as_ref()))
                .or_default()
                .push_back(index);
        }

        // Opposite losses can leave equal counts. Reject the whole group if one pair
        // straddles a neighboring call, before it can consume that call's facet.
        let mut pairs = Vec::new();
        for (position, call) in calls.iter().enumerate() {
            let key = (token_check(call.tokens), call.requested_model.as_ref());
            let Some(indices) = remaining.get_mut(&key) else {
                continue;
            };
            let Some(index) = indices.pop_front().filter(|&index| {
                let facet = facets[index];
                if let (Some(rollout), Some(otel)) = (call.output_reasoning, facet.output_reasoning)
                    && rollout != otel
                {
                    return false;
                }
                let at = facet.header.ts;
                calls[..position]
                    .last()
                    .is_none_or(|previous| previous.header.ts <= at)
                    && calls
                        .get(position + 1)
                        .is_none_or(|next| at <= next.header.ts)
            }) else {
                remaining.remove(&key);
                continue;
            };
            pairs.push((key, index, call.header.event_id));
        }

        // Only groups with exactly as many facets as calls have an empty queue.
        let mut links = Vec::new();
        let mut next = 0;
        for (key, index, parent) in pairs {
            if index < next || !remaining.get(&key).is_some_and(VecDeque::is_empty) {
                continue;
            }
            links.push(Link::Edge {
                kind: EdgeKind::TierOf,
                child: facets[index].header.event_id,
                parent,
            });
            next = index + 1;
        }
        links
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeDelta, Utc};
    use scry_schema::{
        ClaudeCodeAttribution, CoreTable, EventId, LlmCallOtelRow, LlmCallRow, StepHeader,
        StepStatus, TokenBuckets, Unit,
    };

    use super::*;
    use crate::normalize::conversation::{call_id, owner, session_id};
    use crate::test_rows::{header, native};

    /// Call `index` of `thread`: its input grows with every call, as a thread's context does.
    struct Case {
        thread: &'static str,
        index: u64,
    }

    impl Case {
        fn at(&self) -> DateTime<Utc> {
            let index = i64::try_from(self.index).expect("small");
            DateTime::UNIX_EPOCH + TimeDelta::seconds(index * 7)
        }

        fn tokens(&self) -> TokenBuckets {
            TokenBuckets {
                input_uncached: Some(1_000 + 97 * self.index),
                cache_read: Some(10_000 + 1_301 * self.index),
                cache_write_5m: Some(0),
                cache_write_1h: None,
                output: Some(40 + self.index),
            }
        }

        fn call_id(&self) -> EventId {
            call_id(&native(&format!("resp-{}-{}", self.thread, self.index))).into()
        }

        fn call(&self) -> CoreRow {
            let session = session_id(&native(self.thread));
            CoreRow::LlmCall(Box::new(LlmCallRow {
                header: header(self.call_id(), self.at()),
                step: StepHeader {
                    session_id: session,
                    root_session_id: None,
                    turn_id: None,
                    parent_event_id: None,
                    start_time: self.at(),
                    end_time: Some(self.at()),
                    status: StepStatus::Ok,
                    trace_id: None,
                    span_id: None,
                },
                request_id: native(&format!("resp-{}", self.index)),
                claude_code_api_request_id: None,
                claude_code_agent_id: None,
                claude_code_agent_name: None,
                source_offset: Some(self.index * 100),
                requested_model: None,
                served_model: None,
                reasoning_effort: None,
                output_reasoning: None,
                tokens: self.tokens(),
                service_tier: None,
                claude_code_inference_geo: None,
                speed: None,
                requested_speed: None,
            }))
        }

        fn facet_id(&self) -> EventId {
            EventId::derive_in(
                CoreTable::LlmCallOtel,
                owner(),
                &[&native(self.thread), &native(&self.index.to_string())],
            )
        }

        /// The call's `response.completed`, logged a moment after the rollout wrote the call.
        fn facet(&self) -> CoreRow {
            CoreRow::LlmCallOtel(Box::new(LlmCallOtelRow {
                header: header(self.facet_id(), self.at() + TimeDelta::milliseconds(2)),
                session_id: session_id(&native(self.thread)),
                turn_id: None,
                duration_ms: None,
                ttft_ms: None,
                http_status: None,
                requested_model: None,
                reasoning_effort: None,
                output_reasoning: None,
                cost_reported_nano_usd: None,
                service_tier: None,
                requested_speed: None,
                account: None,
                user_email: None,
                claude_code_organization_id: None,
                claude_code_user_id: None,
                person: None,
                claude_code_attribution: ClaudeCodeAttribution::default(),
                check: token_check(self.tokens()),
            }))
        }
    }

    /// Four threads of 3, 13, 13 and 7 calls, 36 in all, the shape of a Codex 0.165.0 capture.
    /// Compaction calls are ordinary calls here, since each logs a `response.completed` too.
    fn threads() -> Vec<Vec<Case>> {
        [("t-1", 3), ("t-2", 13), ("t-3", 13), ("t-4", 7)]
            .into_iter()
            .map(|(thread, count)| (0..count).map(|index| Case { thread, index }).collect())
            .collect()
    }

    fn attached(thread: &[Case], dropped: Option<usize>) -> Vec<(EventId, EventId)> {
        let mut rows: Vec<CoreRow> = thread
            .iter()
            .enumerate()
            .filter(|(position, _)| Some(*position) != dropped)
            .map(|(_, case)| case.facet())
            .collect();
        // Facets and calls arrive in another order than time and file order.
        rows.reverse();
        rows.extend(thread.iter().rev().map(Case::call));
        tier_edges(thread[0].thread, &rows)
    }

    fn tier_edges(thread: &str, rows: &[CoreRow]) -> Vec<(EventId, EventId)> {
        TierOf::new()
            .link(&LinkInput {
                unit: Unit::Session(session_id(&native(thread))),
                rows,
                related: &[],
                raw: scry_pipeline::RawLines::Read(&[]),
            })
            .into_iter()
            .map(|link| match link {
                Link::Edge {
                    kind: EdgeKind::TierOf,
                    child,
                    parent,
                } => (child, parent),
                other => panic!("only tier edges: {other:?}"),
            })
            .collect()
    }

    fn truth(thread: &[Case], dropped: Option<usize>) -> Vec<(EventId, EventId)> {
        thread
            .iter()
            .enumerate()
            .filter(|(position, _)| Some(*position) != dropped)
            .map(|(_, case)| (case.facet_id(), case.call_id()))
            .collect()
    }

    #[test]
    fn every_call_takes_its_own_response_completed() {
        for thread in threads() {
            assert_eq!(attached(&thread, None), truth(&thread, None));
        }
    }

    #[test]
    fn losing_any_one_event_leaves_only_its_call_unattached() {
        // Each of the 36 events lost in turn: none attaches wrongly, and only the lost call is
        // unattached, because a call skips to the next event with its own buckets.
        let mut cases = 0;
        for thread in threads() {
            for dropped in 0..thread.len() {
                assert_eq!(
                    attached(&thread, Some(dropped)),
                    truth(&thread, Some(dropped))
                );
                cases += 1;
            }
        }
        assert_eq!(cases, 36);
    }

    #[test]
    fn an_event_before_its_threads_first_call_that_matches_no_call_is_passed_over() {
        // An OTel-only call logged before the thread's first rollout call: each call still takes
        // the event with its own buckets.
        let thread = &threads()[0];
        let mut orphan = Case {
            thread: "t-1",
            index: 99,
        }
        .facet();
        if let CoreRow::LlmCallOtel(facet) = &mut orphan {
            facet.header.ts = DateTime::UNIX_EPOCH;
        }
        let mut rows: Vec<CoreRow> = thread.iter().map(Case::facet).collect();
        rows.push(orphan);
        rows.extend(thread.iter().map(Case::call));
        let session = session_id(&native("t-1"));
        let links: Vec<(EventId, EventId)> = TierOf::new()
            .link(&LinkInput {
                unit: Unit::Session(session),
                rows: &rows,
                related: &[],
                raw: scry_pipeline::RawLines::Read(&[]),
            })
            .into_iter()
            .filter_map(|link| match link {
                Link::Edge { child, parent, .. } => Some((child, parent)),
                Link::Mark { .. } | Link::Hash { .. } => None,
            })
            .collect();
        assert_eq!(links, truth(thread, None));
    }

    fn rows_with_twins(thread: &[Case], twin_index: u64) -> Vec<CoreRow> {
        let twin = thread[0].tokens();
        let mut rows: Vec<CoreRow> = Vec::new();
        for case in thread {
            let (mut facet, mut call) = (case.facet(), case.call());
            if case.index == twin_index {
                if let CoreRow::LlmCallOtel(facet) = &mut facet {
                    facet.check = token_check(twin);
                }
                if let CoreRow::LlmCall(call) = &mut call {
                    call.tokens = twin;
                }
            }
            rows.extend([facet, call]);
        }
        rows
    }

    #[test]
    fn two_calls_with_the_same_buckets_each_take_their_own_event() {
        let thread = &threads()[0];
        let rows = rows_with_twins(thread, 1);
        let links = tier_edges("t-1", &rows);
        assert_eq!(links, truth(thread, None));
    }

    #[test]
    fn a_missing_twin_tier_leaves_both_calls_unattached_but_keeps_the_unrelated_match() {
        let thread = &threads()[0];
        let rows = rows_with_twins(thread, 1);
        // The two independent deletions use the same small, complete set of owned rows.
        for kept in 0..8 {
            let mut retained = rows.clone();
            retained.retain(|row| match row {
                CoreRow::LlmCallOtel(facet) => thread.iter().enumerate().any(|(index, case)| {
                    case.facet_id() == facet.header.event_id && kept & (1 << index) != 0
                }),
                _ => true,
            });
            let mut expected = truth(thread, None);
            expected.retain(|(_, call)| {
                if *call == thread[2].call_id() {
                    kept & 0b100 != 0
                } else {
                    kept & 0b011 == 0b011
                }
            });
            assert_eq!(
                tier_edges("t-1", &retained),
                expected,
                "retained facets {kept:03b}"
            );
            let mut fewer_calls = rows.clone();
            fewer_calls.retain(|row| match row {
                CoreRow::LlmCall(call) => thread.iter().enumerate().any(|(index, case)| {
                    case.call_id() == call.header.event_id && kept & (1 << index) != 0
                }),
                _ => true,
            });
            assert_eq!(
                tier_edges("t-1", &fewer_calls),
                expected,
                "retained calls {kept:03b}"
            );
        }
    }

    #[test]
    fn a_surviving_call_between_twins_prevents_a_tier_crossing_it() {
        let thread = &threads()[0];
        let rows = rows_with_twins(thread, 2);
        // A lone facet and call have no shared id. Keep the middle rollout completion
        // as evidence of which side each twin belongs on, even if its own facet is lost.
        for calls in [0b010, 0b011, 0b110, 0b111] {
            for facets in 0..8 {
                let retained: Vec<_> = rows
                    .iter()
                    .filter(|row| {
                        thread.iter().enumerate().any(|(index, case)| match row {
                            CoreRow::LlmCall(call) => {
                                call.header.event_id == case.call_id() && calls & (1 << index) != 0
                            }
                            CoreRow::LlmCallOtel(facet) => {
                                facet.header.event_id == case.facet_id()
                                    && facets & (1 << index) != 0
                            }
                            _ => false,
                        })
                    })
                    .cloned()
                    .collect();
                let expected: Vec<_> = thread
                    .iter()
                    .filter(|case| {
                        calls & facets & (1 << case.index) != 0
                            && (case.index == 1 || calls & 0b101 == facets & 0b101)
                    })
                    .map(|case| (case.facet_id(), case.call_id()))
                    .collect();
                assert_eq!(
                    tier_edges("t-1", &retained),
                    expected,
                    "calls {calls:03b}, facets {facets:03b}"
                );
            }
        }
    }

    #[test]
    fn a_later_displacement_invalidates_the_earlier_tier_with_the_same_buckets() {
        let thread = &threads()[1];
        // Three identical calls surround the distinct third call. Lose the first rollout
        // and the last facet, so the first apparent match looks plausible in isolation.
        let mut rows = rows_with_twins(&thread[..3], 1);
        rows.retain(|row| row.header().event_id != thread[0].call_id());
        let mut last = thread[3].call();
        let CoreRow::LlmCall(call) = &mut last else {
            panic!("a rollout call")
        };
        call.tokens = thread[0].tokens();
        rows.push(last);

        assert_eq!(
            tier_edges(thread[0].thread, &rows),
            truth(&thread[2..3], None)
        );
    }

    #[test]
    fn a_side_models_event_neither_supplies_nor_displaces_the_requested_models_tier() {
        let thread = &threads()[0];
        let mut call = thread[1].call();
        let mut side = thread[0].facet();
        let mut main = thread[1].facet();
        let (CoreRow::LlmCall(rollout), CoreRow::LlmCallOtel(other), CoreRow::LlmCallOtel(own)) =
            (&mut call, &mut side, &mut main)
        else {
            panic!("one call and two facets")
        };
        rollout.requested_model = Some("main".parse().expect("a model"));
        own.requested_model = Some("main".parse().expect("a model"));
        other.requested_model = Some("side".parse().expect("a model"));
        other.check = own.check;

        let mut rows = vec![call, side];
        assert_eq!(tier_edges("t-1", &rows), []);
        rows.push(main);
        assert_eq!(tier_edges("t-1", &rows), truth(&thread[1..2], None));
    }

    #[test]
    fn reasoning_counts_rule_out_a_tier_only_when_both_are_known_and_differ() {
        let cases = &threads()[0][..1];
        for (rollout, otel, compatible) in [
            (Some(0), Some(8), false),
            (Some(8), Some(0), false),
            (Some(0), Some(0), true),
            (None, Some(8), true),
            (Some(8), None, true),
        ] {
            let mut rows = [cases[0].call(), cases[0].facet()];
            let [CoreRow::LlmCall(call), CoreRow::LlmCallOtel(facet)] = &mut rows else {
                panic!("one call and one facet")
            };
            call.output_reasoning = rollout;
            facet.output_reasoning = otel;
            let expected = if compatible {
                truth(cases, None)
            } else {
                vec![]
            };
            assert_eq!(tier_edges("t-1", &rows), expected, "{rollout:?} {otel:?}");
        }
    }

    #[test]
    fn an_event_whose_buckets_match_no_call_attaches_nowhere() {
        let thread = &threads()[0];
        let mut rows: Vec<CoreRow> = thread.iter().map(Case::call).collect();
        // Another thread's call, which only OTel saw (the TUI's title call).
        rows.push(
            Case {
                thread: "t-1",
                index: 99,
            }
            .facet(),
        );
        let session = session_id(&native("t-1"));
        let links = TierOf::new().link(&LinkInput {
            unit: Unit::Session(session),
            rows: &rows,
            related: &[],
            raw: scry_pipeline::RawLines::Read(&[]),
        });
        assert_eq!(links, []);
    }
}
