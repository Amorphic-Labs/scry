//! The tools linking rules: an inner command to the `exec` call whose cell it ran in, and a
//! permission wait to its end and to the tool call it asked about.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use scry_pipeline::{LinkInput, Linker, Related};
use scry_schema::{
    CODEX_WAIT_LINKER, CodexCellId, CodexCellRole, CodexToolCallCellRow, CodexToolHookRow, CoreRow,
    CoreTable, EdgeKind, EventId, Link, LinkerId, NativeId, RowHeader, SessionId, TurnId, UnitKind,
    WaitEndRow, WaitRow,
};

use crate::normalize::tools::{CALL_ID, TOOL_DIGEST_KEY, tool_call};

// Every new tool call can restart the session's idle wait. Bound the delay without
// rereading the whole session on each call.
// Tuning the span collector's wait must not change when approvals settle.
const TOOL_LINK_WAIT_MAX: Duration = Duration::from_mins(30);

pub(crate) fn linkers() -> Vec<Box<dyn Linker>> {
    vec![
        Box::new(InnerCommand::new()),
        Box::new(PermissionWait::new()),
    ]
}

/// Links each inner command (`exec-…`) to the model-level `exec` call (`call_…`) whose code-mode
/// cell it ran in, as a `parent_tool_call` edge. Codex numbers cells from 1 in every process, so
/// a resumed session can hold two cells of one number; a cell's commands carry the turn of the
/// call that started it, so session, turn and cell together name one cell.
pub(crate) struct InnerCommand {
    id: LinkerId,
}

impl InnerCommand {
    pub(crate) fn new() -> Self {
        Self {
            id: "codex.tools.inner_commands"
                .parse()
                .expect("a valid linker id"),
        }
    }
}

impl Linker for InnerCommand {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        1
    }

    fn unit(&self) -> UnitKind {
        UnitKind::Session
    }

    fn reads(&self) -> &[CoreTable] {
        &[CoreTable::CodexToolCallCell]
    }

    fn related(&self) -> Related {
        Related::Nothing
    }

    fn wait_max(&self) -> Option<Duration> {
        Some(TOOL_LINK_WAIT_MAX)
    }

    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        let cells: Vec<&CodexToolCallCellRow> = input
            .rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::CodexToolCallCell(cell) => Some(cell.as_ref()),
                _ => None,
            })
            .collect();
        let execs: BTreeMap<(SessionId, TurnId, &CodexCellId), EventId> = cells
            .iter()
            .filter(|cell| cell.role == CodexCellRole::Exec)
            .map(|cell| {
                (
                    (cell.session_id, cell.turn_id, &cell.cell_id),
                    cell.header.event_id,
                )
            })
            .collect();
        cells
            .iter()
            .filter(|cell| cell.role == CodexCellRole::Nested)
            .filter_map(|cell| {
                let parent = execs.get(&(cell.session_id, cell.turn_id, &cell.cell_id))?;
                Some(Link::Edge {
                    kind: EdgeKind::ParentToolCall,
                    child: cell.header.event_id,
                    parent: *parent,
                })
            })
            .collect()
    }
}

/// Pairs each `PermissionRequest` wait with the tool call it asked about and the
/// `codex.tool_decision` that ended it, whoever decided: a `parent_tool_call` edge from the
/// `core_wait` row to the call's `core_tool_call` row, and an `end_of` edge from the decision's
/// `core_wait_end` row to the wait.
///
/// A decision names its call. A prompt doesn't, save for one about input to a running command, but
/// the call's `PreToolUse` hook carries the prompt's turn, tool and input. Times decide only
/// between calls of one turn that share all three, and a prompt more than one of them can have
/// sent stays unpaired.
pub(crate) struct PermissionWait {
    id: LinkerId,
}

impl PermissionWait {
    pub(crate) fn new() -> Self {
        Self {
            id: CODEX_WAIT_LINKER.parse().expect("a valid linker id"),
        }
    }
}

impl Linker for PermissionWait {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        7
    }

    fn unit(&self) -> UnitKind {
        UnitKind::Session
    }

    fn reads(&self) -> &[CoreTable] {
        &[
            CoreTable::Wait,
            CoreTable::WaitEnd,
            CoreTable::CodexToolHook,
        ]
    }

    fn related(&self) -> Related {
        Related::Nothing
    }

    fn wait_max(&self) -> Option<Duration> {
        Some(TOOL_LINK_WAIT_MAX)
    }

    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        let mut inputs: BTreeMap<_, ToolInput<'_>> = BTreeMap::new();
        let mut named: BTreeMap<EventId, Vec<&WaitRow>> = BTreeMap::new();
        let mut decisions: HashMap<EventId, Vec<&WaitEndRow>> = HashMap::new();
        for row in input.rows {
            match row {
                CoreRow::CodexToolHook(hook) => {
                    if let Some(key) = input_key(hook.turn_id, &hook.header) {
                        inputs.entry(key).or_default().calls.push(hook);
                    }
                }
                CoreRow::Wait(wait) => {
                    if let Some(call) = wait.step.parent_event_id {
                        named.entry(call).or_default().push(wait);
                    } else if let Some(key) = input_key(wait.step.turn_id, &wait.header) {
                        inputs.entry(key).or_default().prompts.push(wait);
                    }
                }
                CoreRow::WaitEnd(end) => {
                    if let Some(call) = decided_call(end) {
                        decisions.entry(call).or_default().push(end);
                    }
                }
                _ => {}
            }
        }
        let named_ends = named.iter().filter_map(|(call, prompts)| {
            match (&prompts[..], &decisions.get(call)?[..]) {
                ([prompt], [end]) => Some(end_of(end, prompt)),
                _ => None,
            }
        });
        inputs
            .values()
            .flat_map(|input| input.links(&decisions))
            .chain(named_ends)
            .collect()
    }
}

/// The turn, tool and input a hook names, which a call and its prompts share.
fn input_key(turn: Option<TurnId>, header: &RowHeader) -> Option<(TurnId, &str)> {
    Some((turn?, header.attributes.get(TOOL_DIGEST_KEY)?.as_str()))
}

fn decided_call(end: &WaitEndRow) -> Option<EventId> {
    let id: NativeId = end.header.attributes.get(CALL_ID)?.parse().ok()?;
    Some(tool_call(&id))
}

/// The calls that ran one tool with one input in a turn, and the prompts that asked about it.
#[derive(Default)]
struct ToolInput<'a> {
    calls: Vec<&'a CodexToolHookRow>,
    prompts: Vec<&'a WaitRow>,
}

impl<'a> ToolInput<'a> {
    /// The edges of every prompt here with one possible call, given each call's `decisions`.
    fn links(&self, decisions: &HashMap<EventId, Vec<&'a WaitEndRow>>) -> Vec<Link> {
        let mut windows: Vec<PromptWindow<'_>> = self
            .calls
            .iter()
            .filter_map(|call| Some((call, decisions.get(&call.tool_call_id)?)))
            .flat_map(|(call, ends)| {
                ends.iter().map(|end| PromptWindow {
                    call: call.tool_call_id,
                    end,
                    earliest: earliest_prompt(call),
                    latest: end.end_time + PROMPT_HOOK_LAG,
                })
            })
            .collect();
        windows.sort_unstable_by_key(|window| window.earliest);

        // Windows that overlap can compete for a prompt, so they are decided together.
        let mut contests: Vec<Vec<PromptWindow<'_>>> = Vec::new();
        for window in windows {
            match contests.last_mut() {
                Some(contest) if contest.iter().any(|other| window.earliest <= other.latest) => {
                    contest.push(window);
                }
                _ => contests.push(vec![window]),
            }
        }
        let pairs: Vec<Link> = contests
            .into_iter()
            .filter_map(|contest| {
                let prompts = self
                    .prompts
                    .iter()
                    .copied()
                    .filter(|prompt| contest.iter().any(|window| window.holds(prompt)))
                    .collect();
                only_pairing(contest, prompts)
            })
            .flatten()
            .collect();

        match (&self.calls[..], &self.prompts[..]) {
            // Still open, or asked again after the decision: the call is known, its end isn't.
            ([call], [prompt])
                if pairs.is_empty() && earliest_prompt(call) <= prompt.step.start_time =>
            {
                vec![parent_tool_call(prompt, call.tool_call_id)]
            }
            _ => pairs,
        }
    }
}

// Codex doesn't wait for scry's hooks, so payloads can arrive out of order. The widest gaps seen:
// one prompt arrived 244 ms before its call's `PreToolUse`, one 432 ms after its decision.
const CALL_HOOK_LAG: TimeDelta = TimeDelta::milliseconds(300);
const PROMPT_HOOK_LAG: TimeDelta = TimeDelta::milliseconds(500);

/// The earliest a prompt of `call` can have arrived.
fn earliest_prompt(call: &CodexToolHookRow) -> DateTime<Utc> {
    call.header.ts - CALL_HOOK_LAG
}

/// When the prompt that `end` decided can have arrived. A call has a window for each decision, and
/// all of them start with the call: one command can wait on two network prompts at once.
struct PromptWindow<'a> {
    call: EventId,
    end: &'a WaitEndRow,
    earliest: DateTime<Utc>,
    latest: DateTime<Utc>,
}

impl PromptWindow<'_> {
    fn holds(&self, prompt: &WaitRow) -> bool {
        (self.earliest..=self.latest).contains(&prompt.step.start_time)
    }
}

/// The edges of `windows` when each holds exactly one of `prompts` once the others have theirs, and
/// `None` when one is left with several or none: a lost hook then makes every pair here doubtful.
fn only_pairing(
    mut windows: Vec<PromptWindow<'_>>,
    mut prompts: Vec<&WaitRow>,
) -> Option<Vec<Link>> {
    let mut links = Vec::with_capacity(windows.len() * 2);
    while !windows.is_empty() {
        let (window_index, prompt_index) =
            windows
                .iter()
                .enumerate()
                .find_map(|(window_index, window)| {
                    let mut held = prompts
                        .iter()
                        .enumerate()
                        .filter(|(_, prompt)| window.holds(prompt));
                    match (held.next(), held.next()) {
                        (Some((prompt_index, _)), None) => Some((window_index, prompt_index)),
                        _ => None,
                    }
                })?;
        let window = windows.swap_remove(window_index);
        let prompt = prompts.swap_remove(prompt_index);
        links.extend([
            end_of(window.end, prompt),
            parent_tool_call(prompt, window.call),
        ]);
    }
    Some(links)
}

const fn end_of(end: &WaitEndRow, prompt: &WaitRow) -> Link {
    Link::Edge {
        kind: EdgeKind::EndOf,
        child: end.header.event_id,
        parent: prompt.header.event_id,
    }
}

const fn parent_tool_call(prompt: &WaitRow, call: EventId) -> Link {
    Link::Edge {
        kind: EdgeKind::ParentToolCall,
        child: prompt.header.event_id,
        parent: call,
    }
}

#[cfg(test)]
mod tests {
    use scry_pipeline::envelope::HOOK_ID;
    use scry_pipeline::{RawRecord, test_util};
    use scry_schema::Unit;

    use super::*;
    use crate::normalize::tools::tests::{
        at, call_event, decision_end, dispatch, event_timestamp, execute, hook_wait, log, wait,
    };
    use crate::normalize::tools::{normalizers, session};
    use crate::test_rows::{THREAD, native};
    use crate::{HOOK, OTEL};

    /// A tool and its input, as both hooks carry them.
    type Tool = (&'static str, &'static str);

    const MAKE: Tool = ("Bash", r#"{"command":"make"}"#);

    /// `ms` milliseconds after the tests' first moment.
    fn after(ms: i64) -> DateTime<Utc> {
        at(20) + TimeDelta::milliseconds(ms)
    }

    fn hook(event: &str, id: &str, turn: &str, (tool, input): Tool, ms: i64) -> RawRecord {
        let payload = format!(
            r#"{{"session_id":"{THREAD}","hook_event_name":"{event}","turn_id":"{turn}","tool_name":"{tool}","tool_input":{input},"tool_use_id":"{id}"}}"#
        );
        log(
            HOOK,
            after(ms),
            "",
            &payload,
            &[],
            &[(HOOK_ID, &format!("{event}-{id}"))],
        )
    }

    /// The `PreToolUse` of `call`, received at `ms`.
    fn runs(call: &str, turn: &str, tool: Tool, ms: i64) -> RawRecord {
        hook("PreToolUse", call, turn, tool, ms)
    }

    /// The `PermissionRequest` named `prompt`, received at `ms`.
    fn asks(prompt: &str, turn: &str, tool: Tool, ms: i64) -> RawRecord {
        hook("PermissionRequest", prompt, turn, tool, ms)
    }

    /// `source`'s decision on `call` at `ms`.
    fn decides(call: &str, decision: &str, source: &str, ms: i64) -> RawRecord {
        log(
            OTEL,
            after(ms),
            "codex.tool_decision",
            "",
            &[],
            &[
                ("conversation.id", THREAD),
                ("call_id", call),
                ("tool_name", "exec_command"),
                ("decision", decision),
                ("source", source),
                ("event.timestamp", &event_timestamp(after(ms))),
            ],
        )
    }

    /// The records of `call`, which runs [`MAKE`] in `turn-1` from `started`, prompts at `asked`
    /// under its own name and is approved at `decided`.
    fn approved(call: &str, started: i64, asked: i64, decided: i64) -> [RawRecord; 3] {
        [
            runs(call, "turn-1", MAKE, started),
            asks(call, "turn-1", MAKE, asked),
            decides(call, "approved", "User", decided),
        ]
    }

    type Edge = (EdgeKind, EventId, EventId);

    /// The rows the tools normalizers write from `records`, routed as the normalize loop routes
    /// them.
    fn normalized(records: &[RawRecord]) -> Vec<CoreRow> {
        let normalizers = normalizers();
        records
            .iter()
            .flat_map(|raw| test_util::rows(&normalizers, raw))
            .collect()
    }

    /// The wait linker's edges over `records`, the same whichever arrives first.
    fn linked(records: &[RawRecord]) -> Vec<Edge> {
        let mut rows = normalized(records);
        let links = edges(&PermissionWait::new(), &rows);
        rows.reverse();
        assert_eq!(edges(&PermissionWait::new(), &rows), links, "reversed");
        links
    }

    /// `linker`'s edges over those of `rows` it reads, as the server loads them.
    fn edges(linker: &dyn Linker, rows: &[CoreRow]) -> Vec<Edge> {
        let read: Vec<CoreRow> = rows
            .iter()
            .filter(|row| linker.reads().contains(&row.table()))
            .cloned()
            .collect();
        let input = LinkInput {
            unit: Unit::Session(session(&native(THREAD))),
            rows: &read,
            related: &[],
            raw: scry_pipeline::RawLines::Read(&[]),
        };
        sorted(linker.link(&input).into_iter().map(|link| match link {
            Link::Edge {
                kind,
                child,
                parent,
            } => (kind, child, parent),
            link @ (Link::Mark { .. } | Link::Hash { .. }) => {
                panic!("an unexpected link: {link:?}")
            }
        }))
    }

    /// The edge of `prompt` to its `call`.
    fn asked_by(prompt: &str, call: &str) -> Edge {
        let prompt = hook_wait(&format!("PermissionRequest-{prompt}"));
        (EdgeKind::ParentToolCall, prompt, call_event(call))
    }

    /// The edges of `prompt`, which `call`'s decision at `decided` ended.
    fn paired_with(prompt: &str, call: &str, decided: i64) -> [Edge; 2] {
        let parent = asked_by(prompt, call);
        [
            (
                EdgeKind::EndOf,
                decision_end(call, after(decided)),
                parent.1,
            ),
            parent,
        ]
    }

    /// The edges of an [`approved`] call and its prompt.
    fn paired(call: &str, decided: i64) -> [Edge; 2] {
        paired_with(call, call, decided)
    }

    fn sorted(edges: impl IntoIterator<Item = Edge>) -> Vec<Edge> {
        let mut edges: Vec<_> = edges.into_iter().collect();
        edges.sort();
        edges
    }

    const LIST: Tool = ("mcp__issue_tracker__list", "{}");
    const CONFIGURE: Tool = ("mcp__issue_tracker__configure", "{}");

    #[test]
    fn a_prompt_is_paired_by_its_own_tool_when_another_ran_with_the_same_arguments() {
        let records = [
            runs("exec-a", "turn-1", LIST, -272),
            runs("exec-b", "turn-1", CONFIGURE, -1),
            decides("exec-b", "approved", "User", 0),
            asks("exec-b", "turn-1", CONFIGURE, 1),
        ];
        assert_eq!(linked(&records), sorted(paired("exec-b", 0)));
    }

    #[test]
    fn an_in_flight_call_without_a_rollout_row_does_not_contest_a_prompt() {
        let records = [
            runs("exec-a", "turn-1", LIST, -8900),
            dispatch("exec-a", "turn-1", "1"),
            runs("exec-b", "turn-1", CONFIGURE, -1),
            decides("exec-b", "approved", "User", 0),
            asks("exec-b", "turn-1", CONFIGURE, 1),
        ];
        assert_eq!(linked(&records), sorted(paired("exec-b", 0)));
    }

    #[test]
    fn a_prompt_received_after_its_decision_is_paired() {
        assert_eq!(
            linked(&approved("exec-a", 0, 1383, 1000)),
            sorted(paired("exec-a", 1000))
        );
    }

    #[test]
    fn a_prompt_seconds_after_its_calls_decision_names_the_call_and_stays_open() {
        assert_eq!(
            linked(&approved("exec-a", 0, 5000, 2000)),
            [asked_by("exec-a", "exec-a")]
        );
    }

    #[test]
    fn a_reviewers_decision_and_a_denial_end_their_own_waits() {
        let records = [
            runs("exec-a", "turn-1", MAKE, 0),
            asks("exec-a", "turn-1", MAKE, 2),
            decides("exec-a", "denied", "AutomatedReviewer", 1000),
            runs("exec-b", "turn-1", MAKE, 5000),
            asks("exec-b", "turn-1", MAKE, 5002),
            decides("exec-b", "denied", "User", 7000),
        ];
        assert_eq!(
            linked(&records),
            sorted([paired("exec-a", 1000), paired("exec-b", 7000)].concat())
        );
    }

    #[test]
    fn identical_calls_in_sequence_pair_in_order() {
        // The closest decisions observed on one input, 330 ms apart: the second prompt arrives
        // within reach of the first decision.
        let first = approved("exec-a", 0, 1001, 1000);
        let second = approved("exec-b", 1325, 1332, 1330);
        assert_eq!(
            linked(&[first, second].concat()),
            sorted([paired("exec-a", 1000), paired("exec-b", 1330)].concat())
        );
    }

    #[test]
    fn a_prompt_received_before_its_calls_hook_is_paired() {
        let first = approved("exec-a", 0, 2, 1000);
        let second = approved("exec-b", 5244, 5000, 6000);
        assert_eq!(
            linked(&[first, second].concat()),
            sorted([paired("exec-a", 1000), paired("exec-b", 6000)].concat())
        );
    }

    #[test]
    fn an_identical_call_decided_while_another_waits_takes_the_only_prompt_it_can_have_sent() {
        let long = approved("exec-a", 0, 2, 9000);
        let short = approved("exec-b", 4000, 4002, 5000);
        assert_eq!(
            linked(&[long, short].concat()),
            sorted([paired("exec-a", 9000), paired("exec-b", 5000)].concat())
        );
    }

    #[test]
    fn identical_calls_that_ask_together_stay_unpaired() {
        let first = approved("exec-a", 0, 2, 1000);
        let second = approved("exec-b", 10, 12, 2000);
        let later = approved("exec-c", 5000, 5002, 6000);
        assert_eq!(
            linked(&[first, second, later].concat()),
            sorted(paired("exec-c", 6000)),
            "the later call has one possible prompt"
        );
    }

    #[test]
    fn a_lost_prompt_leaves_every_identical_call_it_overlaps_unpaired() {
        // `exec-b`'s prompt is lost. The one it can have sent is `exec-a`'s, which then has none.
        let records = [
            approved("exec-a", 0, 2000, 5000).to_vec(),
            vec![
                runs("exec-b", "turn-1", MAKE, 1000),
                decides("exec-b", "approved", "User", 3000),
            ],
            approved("exec-c", 4000, 4002, 8000).to_vec(),
        ]
        .concat();
        assert_eq!(linked(&records), []);
    }

    #[test]
    fn a_call_that_never_asked_does_not_contest_an_identical_calls_prompt() {
        // Codex reruns a command outside the sandbox after its sandboxed run fails.
        let mut records = vec![runs("exec-a", "turn-1", MAKE, 0)];
        records.extend(approved("exec-b", 3000, 3002, 5000));
        assert_eq!(linked(&records), sorted(paired("exec-b", 5000)));
    }

    #[test]
    fn each_decision_on_one_call_ends_its_own_wait() {
        // Codex asks again about an approved command whose sandboxed run the network blocked.
        let records = [
            runs("exec-a", "turn-1", MAKE, 0),
            asks("prompt-1", "turn-1", MAKE, 2),
            decides("exec-a", "approved", "User", 1000),
            asks("prompt-2", "turn-1", MAKE, 2000),
            decides("exec-a", "denied", "User", 3000),
        ];
        assert_eq!(
            linked(&records),
            sorted(
                [
                    paired_with("prompt-1", "exec-a", 1000),
                    paired_with("prompt-2", "exec-a", 3000),
                ]
                .concat()
            )
        );
    }

    #[test]
    fn prompts_one_call_has_open_together_stay_unpaired() {
        // One command contacts two hosts. The second host's prompt is decided first and arrives
        // after its decision.
        let records = [
            runs("exec-a", "turn-1", MAKE, 0),
            asks("prompt-1", "turn-1", MAKE, 2000),
            decides("exec-a", "approved", "User", 3000),
            asks("prompt-2", "turn-1", MAKE, 3150),
            decides("exec-a", "denied", "User", 9000),
        ];
        assert_eq!(linked(&records), []);
    }

    #[test]
    fn a_patch_a_command_ran_is_paired_with_the_command() {
        const PATCH: Tool = ("apply_patch", r#"{"command":"*** Begin Patch"}"#);
        let patch_runs = format!(
            r#"{{"session_id":"{THREAD}","hook_event_name":"PreToolUse","turn_id":"turn-1","tool_name":"apply_patch","tool_input":{},"tool_use_id":"hook-1","parent_tool_use_id":"exec-a"}}"#,
            PATCH.1
        );
        let records = [
            runs("exec-a", "turn-1", MAKE, 0),
            log(HOOK, after(1), "", &patch_runs, &[], &[(HOOK_ID, "patch")]),
            asks("exec-a", "turn-1", PATCH, 2),
            decides("exec-a", "approved", "User", 1000),
        ];
        assert_eq!(linked(&records), sorted(paired("exec-a", 1000)));
    }

    #[test]
    fn a_prompt_that_names_its_call_ends_with_that_calls_decision() {
        const YES: Tool = ("write_stdin", r#"{"chars":"y","approval_id":"exec-b"}"#);
        const NO: Tool = ("write_stdin", r#"{"chars":"n","approval_id":"exec-c"}"#);
        let records = [
            asks("exec-b", "turn-1", YES, 0),
            asks("exec-c", "turn-1", NO, 1),
            decides("exec-c", "approved", "User", 1000),
            decides("exec-b", "denied", "User", 2000),
        ];
        // The rows name their calls, so only the ends need edges.
        let ends = [paired("exec-b", 2000)[0], paired("exec-c", 1000)[0]];
        assert_eq!(linked(&records), sorted(ends));
    }

    #[test]
    fn a_prompt_received_before_the_only_call_with_its_input_stays_unlinked() {
        // A user's hook rewrote `exec-a`'s command to the one `exec-b` runs later without asking.
        let records = [
            runs("exec-a", "turn-1", ("Bash", r#"{"command":"make -s"}"#), 0),
            asks("exec-a", "turn-1", MAKE, 2),
            decides("exec-a", "approved", "User", 1000),
            runs("exec-b", "turn-1", MAKE, 10_000),
        ];
        assert_eq!(linked(&records), []);
    }

    #[test]
    fn a_decision_skips_an_open_wait_of_another_turn() {
        // The first prompt's turn ended unanswered; the next turn runs the same command.
        let mut records = vec![
            runs("exec-a", "turn-0", MAKE, 0),
            asks("exec-a", "turn-0", MAKE, 2),
        ];
        records.extend(approved("exec-b", 10, 12, 1000));
        let mut expected = paired("exec-b", 1000).to_vec();
        expected.push(asked_by("exec-a", "exec-a"));
        assert_eq!(linked(&records), sorted(expected));
    }

    #[test]
    fn open_identical_prompts_with_one_known_call_stay_unlinked() {
        let mut records = vec![
            runs("exec-a", "turn-1", MAKE, 0),
            asks("exec-a", "turn-1", MAKE, 2),
        ];
        assert_eq!(linked(&records), [asked_by("exec-a", "exec-a")]);
        records.push(asks("exec-b", "turn-1", MAKE, 500));
        assert_eq!(linked(&records), []);
    }

    #[test]
    fn a_decision_whose_call_has_no_hook_and_a_prompt_with_a_rewritten_input_stay_unlinked() {
        let rewritten = ("Bash", r#"{"command":"make --silent"}"#);
        let records = [
            decides("exec-a", "approved", "User", 0),
            asks("exec-a", "turn-1", MAKE, 0),
            runs("exec-b", "turn-1", LIST, 1000),
            runs("exec-c", "turn-1", rewritten, 2000),
            asks(
                "exec-c",
                "turn-1",
                ("Bash", r#"{"command":"make -s"}"#),
                2002,
            ),
            decides("exec-c", "approved", "User", 3000),
        ];
        assert_eq!(linked(&records), []);
    }

    #[test]
    fn an_inner_command_joins_the_exec_call_of_its_turns_cell() {
        // A resumed session numbers its cells from 1 again.
        let records = [
            execute("call_1", "turn-1", "1"),
            dispatch("exec-1", "turn-1", "1"),
            execute("call_2", "turn-2", "1"),
            dispatch("exec-2", "turn-2", "1"),
            dispatch("exec-3", "turn-2", "2"),
            wait("call_3", "turn-2", "2"),
        ];
        assert_eq!(
            edges(&InnerCommand::new(), &normalized(&records)),
            sorted([
                (
                    EdgeKind::ParentToolCall,
                    call_event("exec-1"),
                    call_event("call_1")
                ),
                (
                    EdgeKind::ParentToolCall,
                    call_event("exec-2"),
                    call_event("call_2")
                ),
            ]),
            "a cell with no exec span links nothing, though a wait span names it"
        );
    }

    #[test]
    fn the_harness_runs_both_tools_linkers() {
        let ids: Vec<(String, u32)> = linkers()
            .iter()
            .map(|linker| (linker.id().as_str().to_owned(), linker.version()))
            .collect();
        assert_eq!(
            ids,
            [
                ("codex.tools.inner_commands".to_owned(), 1),
                ("codex.tools.waits".to_owned(), 7),
            ]
        );
    }
}
