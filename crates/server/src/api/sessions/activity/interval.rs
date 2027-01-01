//! One non-overlapping partition for every view of a session.

use scry_feature_sessions::ActivityStepKind;
use serde::Serialize;
use utoipa::ToSchema;

/// The first matching state wins. Waiting covers permission prompts and questions, even
/// when they fail. Failed covers tool or model errors and linked model retries through
/// their back-off. Subagents covers a subagent call or an explicit wait for agents.
/// Model covers other model calls. Tool covers other tool calls and hooks. Idle covers
/// the rest of the session, including gaps between turns.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum ActivityState {
    Waiting,
    Failed,
    Subagents,
    Model,
    Tool,
    Idle,
}

use ActivityState::{Failed, Idle, Model, Subagents, Tool, Waiting};

const STATES: [ActivityState; 6] = [Waiting, Failed, Subagents, Model, Tool, Idle];

impl ActivityState {
    pub(super) fn of(kind: ActivityStepKind, error: bool) -> Self {
        use ActivityStepKind::{HookRun, LlmCall, Question, Subagent, ToolCall, Wait};
        match kind {
            Wait | Question => Waiting,
            LlmCall | ToolCall | Subagent if error => Failed,
            Subagent => Subagents,
            LlmCall => Model,
            ToolCall | HookRun => Tool,
        }
    }
}

/// A half-open span in Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(super) struct ActivitySegment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub state: ActivityState,
}

/// One value per state, in the enclosing field's units. See `ActivityState` for the priority order.
#[derive(Clone, Copy, Debug, Serialize, ToSchema)]
pub(super) struct ActivityValues {
    /// Permission prompts and questions, even when they fail.
    waiting: f64,
    /// Tool and model errors, including linked retry back-off.
    failed: f64,
    /// Subagent calls and explicit waits for agents.
    subagents: f64,
    /// Other model requests.
    model: f64,
    /// Other tool calls and hooks.
    tool: f64,
    /// Time with no measured activity, including gaps between turns.
    idle: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Durations([i64; STATES.len()]);

impl Durations {
    pub(super) fn add(&mut self, span: ActivitySegment) {
        self.0[span.state as usize] += span.end_ms - span.start_ms;
    }

    pub(super) fn per(self, unit_ms: i64) -> ActivityValues {
        #[expect(
            clippy::cast_precision_loss,
            reason = "agent time is displayed as a fractional measurement"
        )]
        let [waiting, failed, subagents, model, tool, idle] =
            self.0.map(|ms| ms as f64 / unit_ms as f64);
        ActivityValues {
            waiting,
            failed,
            subagents,
            model,
            tool,
            idle,
        }
    }
}

fn append(segments: &mut Vec<ActivitySegment>, start_ms: i64, end_ms: i64, state: ActivityState) {
    if start_ms >= end_ms {
        return;
    }
    if let Some(last) = segments.last_mut()
        && last.state == state
    {
        last.end_ms = end_ms;
    } else {
        segments.push(ActivitySegment {
            start_ms,
            end_ms,
            state,
        });
    }
}

/// Clip before sorting. Counts, rather than flags, keep a state active across overlapping calls.
pub(super) fn partition(
    start_ms: i64,
    end_ms: i64,
    steps: impl Iterator<Item = ActivitySegment>,
) -> Vec<ActivitySegment> {
    let mut changes = Vec::new();
    for step in steps {
        let start = step.start_ms.max(start_ms);
        let end = step.end_ms.min(end_ms);
        if start < end {
            changes.push((start, step.state, 1));
            changes.push((end, step.state, -1));
        }
    }
    changes.sort_unstable();
    let mut active = [0; STATES.len()];
    let mut segments = Vec::new();
    let mut cursor = start_ms;
    for (at, state, delta) in changes {
        if cursor < at {
            let current = STATES
                .into_iter()
                .find(|&s| active[s as usize] > 0)
                .unwrap_or(Idle);
            append(&mut segments, cursor, at, current);
            cursor = at;
        }
        active[state as usize] += delta;
    }
    append(&mut segments, cursor, end_ms, Idle);
    segments
}

/// Split a span at fixed-width boundaries starting at the range's first millisecond.
pub(super) fn split(
    span: ActivitySegment,
    origin_ms: i64,
    width_ms: i64,
    mut visit: impl FnMut(usize, ActivitySegment),
) {
    let mut start_ms = span.start_ms;
    while start_ms < span.end_ms {
        let index = (start_ms - origin_ms) / width_ms;
        let end_ms = span.end_ms.min(origin_ms + (index + 1) * width_ms);
        visit(
            usize::try_from(index).expect("the span is clipped to the bounded plot"),
            ActivitySegment {
                start_ms,
                end_ms,
                state: span.state,
            },
        );
        start_ms = end_ms;
    }
}

/// Keep exact boundaries when they fit. Otherwise each pixel shows its longest state,
/// breaking ties by the same priority as overlaps. Totals always use the exact spans.
pub(super) fn for_display(segments: Vec<ActivitySegment>, pixels: usize) -> Vec<ActivitySegment> {
    if segments.len() <= pixels {
        return segments;
    }
    let start = segments[0].start_ms;
    let end = segments[segments.len() - 1].end_ms;
    let count = i64::try_from(pixels).expect("the display width fits i64");
    let width = (end - start + count - 1) / count;
    let mut bins = vec![Durations::default(); pixels];
    for span in segments {
        split(span, start, width, |index, part| bins[index].add(part));
    }
    let mut display = Vec::new();
    let mut cursor = start;
    for bin in bins {
        let state = STATES
            .into_iter()
            .min_by_key(|&s| -bin.0[s as usize])
            .expect("there are six states");
        append(&mut display, cursor, (cursor + width).min(end), state);
        cursor += width;
    }
    display
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn uses_resolved_outcomes_and_distinguishes_messages_from_agent_waits() {
        use ActivityStepKind::{HookRun, LlmCall, Question, Subagent, ToolCall, Wait};
        use scry_schema::StepStatus::{Cancelled, Denied, Error, Ok};

        for (kind, status, expected) in [
            (Wait, Denied, Waiting),
            (Question, Error, Waiting),
            (Subagent, Ok, Subagents),
            (ToolCall, Ok, Tool),
            (Subagent, Error, Failed),
            (ToolCall, Denied, Tool),
            (LlmCall, Error, Failed),
            (LlmCall, Cancelled, Model),
            (HookRun, Error, Tool),
        ] {
            assert_eq!(
                ActivityState::of(kind, status == Error),
                expected,
                "{kind:?} {status:?}"
            );
        }
    }

    const fn span(start_ms: i64, end_ms: i64, state: ActivityState) -> ActivitySegment {
        ActivitySegment {
            start_ms,
            end_ms,
            state,
        }
    }

    #[test]
    fn clips_merges_and_resumes_lower_priority_work() {
        for (steps, expected) in [
            (vec![], vec![span(0, 10, Idle)]),
            (
                vec![span(-1, 2, Tool), span(2, 4, Tool), span(8, 12, Tool)],
                vec![span(0, 4, Tool), span(4, 8, Idle), span(8, 10, Tool)],
            ),
            (
                vec![span(2, 8, Model), span(0, 6, Model), span(5, 3, Failed)],
                vec![span(0, 8, Model), span(8, 10, Idle)],
            ),
            (
                vec![
                    span(0, 10, Tool),
                    span(1, 9, Model),
                    span(2, 8, Subagents),
                    span(3, 7, Failed),
                    span(4, 6, Waiting),
                ],
                vec![
                    span(0, 1, Tool),
                    span(1, 2, Model),
                    span(2, 3, Subagents),
                    span(3, 4, Failed),
                    span(4, 6, Waiting),
                    span(6, 7, Failed),
                    span(7, 8, Subagents),
                    span(8, 9, Model),
                    span(9, 10, Tool),
                ],
            ),
        ] {
            assert_eq!(partition(0, 10, steps.into_iter()), expected);
        }
        assert_eq!(
            for_display(
                vec![span(0, 3, Tool), span(3, 5, Idle), span(5, 10, Model)],
                1
            ),
            [span(0, 10, Model)]
        );
    }

    proptest! {
        #[test]
        fn one_state_per_instant_in_any_order(
            input in prop::collection::vec((-20_i64..120, -20_i64..120, 0_usize..5, any::<u32>()), 0..100),
            pixels in 1_usize..50,
        ) {
            let mut steps = input;
            let read = |rows: &[(i64, i64, usize, u32)]| partition(0, 100, rows.iter().map(|&(a,b,k,_)| span(a,b,STATES[k])));
            let exact = read(&steps);
            steps.sort_unstable_by_key(|row| row.3);
            prop_assert_eq!(&exact, &read(&steps));
            let display = for_display(exact.clone(), pixels);
            prop_assert!(display.len() <= pixels);
            for spans in [exact, display] {
                let mut cursor = 0;
                let mut total = Durations::default();
                for part in spans {
                    prop_assert_eq!(cursor, part.start_ms);
                    prop_assert!(part.end_ms > cursor);
                    total.add(part);
                    cursor = part.end_ms;
                }
                prop_assert_eq!(cursor, 100);
                prop_assert_eq!(total.0.iter().sum::<i64>(), 100);
            }
        }
    }
}
