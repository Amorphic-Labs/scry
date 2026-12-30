// @vitest-environment node
import type { StepDetail, TimelineStep } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { sessionSummary } from "#/routes/sessions/-components/session-fixtures";
import { BASH, TURN, step } from "./session-fixtures";
import {
  contextPoints,
  isCommit,
  isRequestError,
  sessionRunningUntilMs,
  stepChildren,
  stepDurationText,
  stepEndMs,
  stepGroups,
  stepSpanMs,
  stepTiming,
  stepsSpan,
  timeSplit,
  toolName,
  toolSummary,
  turnFacts,
  visibleRows,
} from "./session-steps";
import { callInput, toolArguments } from "#/lib/tool-arguments";
import type { StepGrouping, ToolCall } from "./session-steps";

const LLM: StepDetail = {
  kind: "llm_call",
  duration_ms: null,
  requested_model: "claude-opus-4",
  served_model: "claude-opus-4",
  tokens: {
    input_uncached: 10,
    cache_read: 0,
    cache_write_5m: 0,
    cache_write_1h: 0,
    cache_write_unspecified: 0,
    output: 5,
  },
  cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 1_000_000, unknown: 0 },
  unpriced_line_count: 0,
  cost_reported_nano_usd: null,
  ttft_ms: null,
  stop_reason: "tool_use",
  service_tier: null,
  speed: null,
  failed_attempt_count: 0,
};

/** A model call that sent `input` tokens. */
function llm(input: number): Extract<StepDetail, { kind: "llm_call" }> {
  return {
    kind: "llm_call",
    duration_ms: null,
    requested_model: "claude-opus-4",
    served_model: "claude-opus-4",
    tokens: {
      input_uncached: 1,
      cache_read: input - 1,
      cache_write_5m: 0,
      cache_write_1h: 0,
      cache_write_unspecified: 0,
      output: 5,
    },
    cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 0, unknown: 0 },
    unpriced_line_count: 0,
    cost_reported_nano_usd: null,
    ttft_ms: null,
    stop_reason: null,
    service_tier: null,
    speed: null,
    failed_attempt_count: 0,
  };
}

const COMMIT: StepDetail = { ...BASH, shell_stages: [{ program: "git", subcommand: "commit" }] };

// The fixtures' steps start at 01:00:00 UTC on 2026-11-01.
const START_MS = Date.UTC(2026, 10, 1, 1, 0, 0);

const WAIT: StepDetail = {
  kind: "wait",
  wait_kind: "permission",
  permission_decision: "allow",
  decision_source: "user",
};

test("a permission hook received after the decision shows only the completion", () => {
  const end = "2026-11-01T01:00:00Z";
  for (const start of ["2026-11-01T01:00:00.082Z", "2026-11-01T01:00:00.000221Z"]) {
    const wait = { ...step("wait", WAIT), start, end };
    const timing = stepTiming(wait, START_MS + 1000);
    expect(timing).toEqual({ atMs: START_MS, anchor: "completion", durationMs: null });
    expect(stepSpanMs(timing)).toBe(0);
    expect(stepDurationText(timing, String)).toBe("no duration recorded");
    expect(stepsSpan([wait], null)).toEqual({ startMs: START_MS, endMs: START_MS });
    expect(stepTiming({ ...wait, end: start }, null).durationMs).toBe(0);
  }
});

/** A turn holding a model call and a Bash call, the Bash call holding a permission wait. */
const STEPS: TimelineStep[] = [
  step("turn", TURN, { durationSeconds: 10 }),
  step("llm", LLM, { turnId: "turn", startSecond: 0, durationSeconds: 4 }),
  step("bash", BASH, { turnId: "turn", startSecond: 4, durationSeconds: 4, status: "error" }),
  step("wait", WAIT, { turnId: "turn", parentId: "bash", startSecond: 4, durationSeconds: 2 }),
];

const label = (row: TimelineStep) => row.detail.kind;

test("nests each step under its parent, else its turn, and folds a collapsed one", () => {
  const children = stepChildren(STEPS);
  const open = visibleRows(STEPS, children, {
    collapsed: new Set(),
    filter: "all",
    query: "",
    label,
  });
  expect(open.map((row) => [row.step.id, row.depth])).toEqual([
    ["turn", 0],
    ["llm", 1],
    ["bash", 1],
    ["wait", 2],
  ]);

  const folded = visibleRows(STEPS, children, {
    collapsed: new Set(["bash"]),
    filter: "all",
    query: "",
    label,
  });
  expect(folded.map((row) => row.step.id)).toEqual(["turn", "llm", "bash"]);
});

test("each row knows its place among its siblings, mounted or not", () => {
  const children = stepChildren(STEPS);
  const tree = visibleRows(STEPS, children, {
    collapsed: new Set(),
    filter: "all",
    query: "",
    label,
  });
  expect(tree.map((row) => [row.step.id, row.posInSet, row.setSize])).toEqual([
    ["turn", 1, 1],
    ["llm", 1, 2],
    ["bash", 2, 2],
    ["wait", 1, 1],
  ]);
  const flat = visibleRows(STEPS, children, {
    collapsed: new Set(),
    filter: "all",
    query: "l",
    label,
  });
  // "l" finds the model call and the tool call by their kinds.
  expect(flat.map((row) => [row.step.id, row.posInSet, row.setSize])).toEqual([
    ["llm", 1, 2],
    ["bash", 2, 2],
  ]);
});

test("a step whose parent never arrived sits under its turn, not lost", () => {
  const orphan = step("orphan", BASH, { turnId: "turn", parentId: "missing", startSecond: 9 });
  const steps = [...STEPS, orphan];
  const rows = visibleRows(steps, stepChildren(steps), {
    collapsed: new Set(),
    filter: "all",
    query: "",
    label,
  });
  expect(rows.find((row) => row.step.id === "orphan")?.depth).toBe(1);
});

test("a filter or a search lists every matching step flat", () => {
  const children = stepChildren(STEPS);
  const errors = visibleRows(STEPS, children, {
    collapsed: new Set(["turn"]),
    filter: "errors",
    query: "",
    label,
  });
  expect(errors.map((row) => [row.step.id, row.depth])).toEqual([["bash", 0]]);

  const found = visibleRows(STEPS, children, {
    collapsed: new Set(),
    filter: "all",
    query: "wait",
    label,
  });
  expect(found.map((row) => row.step.id)).toEqual(["wait"]);
});

test("a tool call's summary comes from its arguments, by its category", () => {
  const bash: ToolCall = BASH;
  const read: ToolCall = { ...bash, name: "Read", category: "file_read", exit_code: null };
  expect(toolSummary(bash, toolArguments('{"command":"git status --short"}'))).toBe(
    "git status --short",
  );
  // Without the conversation's arguments, a shell call falls back to its parsed pipeline.
  expect(toolSummary(bash, toolArguments("not json"))).toBe("git status");
  expect(toolSummary(read, toolArguments('{"file_path":"src/lib.rs"}'))).toBe("src/lib.rs");
  const patch = '{"input":"*** Begin Patch\\n*** Update File: crates/a.rs\\n@@"}';
  expect(toolSummary({ ...read, category: "file_edit" }, toolArguments(patch))).toBe("crates/a.rs");
});

test("a tool with no declared category is summarised as a declared other is", () => {
  const args = toolArguments('{"description":"Sync the notes"}');
  const undeclared: ToolCall = { ...BASH, name: "Sync", category: null };
  expect(toolSummary(undeclared, args)).toBe("Sync the notes");
  expect(toolSummary({ ...undeclared, category: "other" }, args)).toBe("Sync the notes");
});

test("the time split counts each moment once, a wait before the tool it gates", () => {
  const startMs = Date.parse(STEPS[0]?.start ?? "");
  const split = timeSplit(STEPS, { startMs, endMs: startMs + 10_000 }, null);
  expect(split).toEqual({
    model: 4_000,
    tools: 2_000,
    subagents: 0,
    waiting: 2_000,
    hooks: 0,
    between: 2_000,
  });
});

const MINUTE = 60;
const at = (minute: number) => Date.UTC(2026, 10, 1, 1, minute);

/**
 * Two turns of a finished session: a permission wait in the first that recorded no end, as a
 * hook-allowed Codex wait doesn't, and a second turn that recorded none either.
 */
const OPEN_STEPS: TimelineStep[] = [
  step("t1", TURN, { startSecond: 0, durationSeconds: 60 * MINUTE }),
  step("c1", LLM, { turnId: "t1", startSecond: MINUTE, durationSeconds: 3 * MINUTE }),
  step("w1", WAIT, { turnId: "t1", startSecond: 5 * MINUTE, durationSeconds: null }),
  step("c2", LLM, { turnId: "t1", startSecond: 6 * MINUTE, durationSeconds: 53 * MINUTE }),
  step("t2", TURN, { startSecond: 61 * MINUTE, durationSeconds: null }),
  step("c3", LLM, { turnId: "t2", startSecond: 62 * MINUTE, durationSeconds: 57 * MINUTE }),
];

test.each([
  { name: "an ended step, its session finished", id: "c1", runningUntil: null, end: at(4) },
  { name: "an ended step, its session running", id: "c1", runningUntil: at(130), end: at(4) },
  { name: "an open step, its session running", id: "w1", runningUntil: at(130), end: at(130) },
  { name: "an open step, its session finished", id: "w1", runningUntil: null, end: null },
  {
    name: "an open step started after the running session's last moment",
    id: "w1",
    runningUntil: at(2),
    end: at(5),
  },
])("$name ends at its recorded end, the running session's last moment, or nowhere", (row) => {
  const open = OPEN_STEPS.find((candidate) => candidate.id === row.id);
  expect(open === undefined ? undefined : stepEndMs(open, row.runningUntil)).toBe(row.end);
});

test.each([
  {
    name: "finished: the open wait holds no time",
    runningUntil: null,
    span: { startMs: at(0), endMs: at(119) },
    split: { model: 113, waiting: 0, between: 6 },
  },
  {
    name: "running: the open wait holds the session to its last moment",
    runningUntil: at(130),
    span: { startMs: at(0), endMs: at(130) },
    split: { model: 3, waiting: 125, between: 2 },
  },
])("the session's span and time split, $name", ({ runningUntil, span, split }) => {
  expect(stepsSpan(OPEN_STEPS, runningUntil)).toEqual(span);
  const minutes = timeSplit(OPEN_STEPS, span, runningUntil);
  expect({
    model: minutes.model / 60_000,
    waiting: minutes.waiting / 60_000,
    between: minutes.between / 60_000,
  }).toEqual(split);
});

test.each([
  {
    name: "finished: an open turn ends at its last recorded step",
    runningUntil: null,
    t2: at(119),
  },
  { name: "running: an open turn runs to the last moment", runningUntil: at(130), t2: at(130) },
])("a turn's end, $name", ({ runningUntil, t2 }) => {
  const ends = turnFacts(OPEN_STEPS, runningUntil, undefined).map((turn) => [
    turn.step.id,
    turn.endMs,
  ]);
  expect(ends).toEqual([
    ["t1", at(60)],
    ["t2", t2],
  ]);
});

test("a missing turn end still frames the recorded steps without claiming their duration", () => {
  const steps = [
    step("turn", TURN, { durationSeconds: null }),
    step("call", BASH, { turnId: "turn", durationSeconds: 5 }),
    step("instant", TURN, { startSecond: 10, durationSeconds: 0 }),
  ];
  expect(turnFacts(steps, null, undefined).map((turn) => turn.durationMs)).toEqual([null, 0]);
  expect(turnFacts(steps, at(1), undefined).map((turn) => turn.durationMs)).toEqual([60_000, 0]);
});

test("a running turn and its call that just started span to the session's last moment", () => {
  const steps = [
    step("t", TURN, { startSecond: 0, durationSeconds: null }),
    step("c", LLM, { turnId: "t", startSecond: 0, durationSeconds: null }),
  ];
  expect(stepsSpan(steps, at(1))).toEqual({ startMs: at(0), endMs: at(1) });
  expect(stepsSpan(steps, null)).toEqual({ startMs: at(0), endMs: at(0) });
});

test("a running session's open steps run to when its facts were read, past its last activity", () => {
  const lastActivity = new Date(at(1)).toISOString();
  const running = sessionSummary({ status: "unknown", end: null, last_activity_at: lastActivity });
  expect(sessionRunningUntilMs(running, at(3))).toBe(at(3));
  const finished = sessionSummary({ status: "ok", last_activity_at: lastActivity });
  expect(sessionRunningUntilMs(finished, at(3))).toBeNull();
  // An open wait the person is blocked on now holds its time until then.
  const steps = [
    step("t", TURN, { startSecond: 0, durationSeconds: null }),
    step("w", WAIT, { turnId: "t", startSecond: 2 * MINUTE, durationSeconds: null }),
  ];
  const span = stepsSpan(steps, sessionRunningUntilMs(running, at(3)));
  expect(span === null ? null : timeSplit(steps, span, at(3)).waiting).toBe(MINUTE * 1000);
});

test("a permission wait opened after the session's last activity stays inside the span", () => {
  // The session's last activity counts the call, not the wait the call opened later.
  const steps = [
    step("t", TURN, { startSecond: 0, durationSeconds: null }),
    step("c", BASH, { turnId: "t", startSecond: 0, durationSeconds: null }),
    step("w", WAIT, { turnId: "t", parentId: "c", startSecond: 3 * MINUTE, durationSeconds: null }),
  ];
  const span = stepsSpan(steps, at(1));
  expect(span).toEqual({ startMs: at(0), endMs: at(3) });
  const split = span === null ? null : timeSplit(steps, span, at(1));
  expect(split).toEqual({
    model: 0,
    tools: MINUTE * 1000,
    subagents: 0,
    waiting: 0,
    hooks: 0,
    between: 2 * MINUTE * 1000,
  });
});

test("each turn sums its own calls' cost per billing kind, unpriced lines, errors and denials", () => {
  const included: StepDetail = {
    ...LLM,
    cost_estimated_nano_usd: { included: 2_000_000, overflow: 0, metered: 0, unknown: 0 },
    unpriced_line_count: 3,
  };
  const facts = turnFacts(
    [
      step("t1", TURN, { durationSeconds: 10 }),
      step("a", LLM, { turnId: "t1" }),
      step("b", included, { turnId: "t1", startSecond: 1, status: "error" }),
      step("bash", BASH, { turnId: "t1", parentId: "b", startSecond: 2, status: "denied" }),
      step("t2", TURN, { startSecond: 20, durationSeconds: 10 }),
      step("c", included, { turnId: "t2", startSecond: 21 }),
    ],
    null,
    undefined,
  );
  expect(
    facts.map((turn) => ({
      id: turn.step.id,
      number: turn.number,
      cost: turn.calls?.cost,
      unpriced: turn.calls?.unpricedLineCount,
      errors: turn.errorCount,
      denied: turn.deniedCount,
      lane: turn.laneSteps.map((inner) => inner.id),
    })),
  ).toEqual([
    {
      id: "t1",
      number: 1,
      cost: { included: 2_000_000, overflow: 0, metered: 1_000_000, unknown: 0 },
      unpriced: 3,
      errors: 1,
      denied: 1,
      lane: ["a", "b"],
    },
    {
      id: "t2",
      number: 2,
      cost: { included: 2_000_000, overflow: 0, metered: 0, unknown: 0 },
      unpriced: 3,
      errors: 0,
      denied: 0,
      lane: ["c"],
    },
  ]);
});

test("steps that name each other their parent sit under their turn, with their children", () => {
  const steps = [
    ...STEPS,
    step("x", BASH, { turnId: "turn", parentId: "y", startSecond: 5 }),
    step("y", BASH, { turnId: "turn", parentId: "x", startSecond: 6 }),
    step("z", WAIT, { turnId: "turn", parentId: "y", startSecond: 7 }),
  ];
  const rows = visibleRows(steps, stepChildren(steps), {
    collapsed: new Set(),
    filter: "all",
    query: "",
    label,
  });
  expect(rows.map((row) => [row.step.id, row.depth])).toEqual([
    ["turn", 0],
    ["llm", 1],
    ["bash", 1],
    ["wait", 2],
    ["x", 1],
    ["y", 1],
    ["z", 2],
  ]);
});

// The test's own limit sits well above the budget it checks, since building 200,000 steps takes
// seconds of its own on a slow runner.
test(
  "a session of hundreds of thousands of steps, in one turn, groups in linear time",
  {
    timeout: 20_000,
  },
  () => {
    const steps = [
      step("t", TURN, { durationSeconds: 1 }),
      ...Array.from({ length: 200_000 }, (_, index) =>
        step(`s${String(index)}`, LLM, { turnId: "t", startSecond: index % 60 }),
      ),
    ];
    const startedMs = performance.now();
    expect(stepsSpan(steps, null)?.startMs).toBe(at(0));
    expect(stepChildren(steps).get("t")).toHaveLength(200_000);
    expect(turnFacts(steps, null, undefined)[0]?.laneSteps).toHaveLength(200_000);
    // Copying a turn's list on each step took about a second at 20,000 steps, and minutes here.
    expect(performance.now() - startedMs).toBeLessThan(5_000);
  },
);

test.each([
  {
    name: "a shell command alone",
    tool: BASH,
    input: '{"command":"git status"}',
    label: "Command",
    text: "$ git status",
  },
  {
    name: "a shell command with other arguments",
    tool: BASH,
    input: '{"cmd":"pwd","workdir":"/work/demo","timeout_ms":1000}',
    label: "Command",
    text: '$ pwd\n\n{\n  "workdir": "/work/demo",\n  "timeout_ms": 1000\n}',
  },
  {
    name: "a shell call with no command",
    tool: BASH,
    input: '{"script":"ls"}',
    label: "Arguments",
    text: '{\n  "script": "ls"\n}',
  },
  {
    name: "a call of another category",
    tool: { ...BASH, category: "file_read" } satisfies ToolCall,
    input: '{"command":"x"}',
    label: "Arguments",
    text: '{\n  "command": "x"\n}',
  },
  {
    name: "arguments that aren't JSON",
    tool: null,
    input: "not json",
    label: "Arguments",
    text: "not json",
  },
])("an opened call shows $name in full", ({ tool, input, label: inputLabel, text: inputText }) => {
  expect(callInput(tool, input)).toEqual({ label: inputLabel, text: inputText });
});

test("groups steps by name with their counts and times, a wait inside a call counting as its waiting", () => {
  const context = { turnNumbers: new Map(), prompts: new Map(), toolArguments: new Map() };
  const steps: TimelineStep[] = [
    ...STEPS,
    step("bash-2", BASH, { turnId: "turn", startSecond: 8, durationSeconds: 2, status: "denied" }),
  ];
  const groups = stepGroups(steps, "name", context, null);
  // The groups come in no set order.
  expect(Object.fromEntries(groups.map((group) => [group.id, group.count]))).toEqual({
    "claude-opus-4": 1,
    Bash: 2,
  });
  const bash = groups.find((group) => group.id === "Bash");
  expect(bash).toMatchObject({
    errorCount: 1,
    deniedCount: 1,
    totalMs: 6000,
    waitingMs: 2000,
    selfMs: 4000,
    tokens: 0,
  });
  expect(groups.find((group) => group.id === "claude-opus-4")).toMatchObject({
    totalMs: 4000,
    selfMs: 4000,
    tokens: 15,
    cost: { included: 0, overflow: 0, metered: 1_000_000, unknown: 0 },
  });
});

test("model averages count measured zeros and elapsed calls but exclude untimed completions", () => {
  const context = { turnNumbers: new Map(), prompts: new Map(), toolArguments: new Map() };
  const steps = [
    step("rollout", LLM, { durationSeconds: 0 }),
    step("facet", { ...LLM, served_model: null }, { durationSeconds: 0 }),
    step("zero", { ...LLM, duration_ms: 0 }, { durationSeconds: 0 }),
    step("sampled", { ...LLM, duration_ms: 300 }, { durationSeconds: 0 }),
    step("both-ends", { ...LLM, duration_ms: 500 }, { durationSeconds: 2 }),
  ];
  const [group] = stepGroups(steps, "kind", context, START_MS + 10_000);
  expect(group).toMatchObject({ count: 5, timedCount: 3, totalMs: 2300, selfMs: 2300 });
});

test("the model grouping keeps only model calls, and the kind grouping names each kind", () => {
  const context = { turnNumbers: new Map(), prompts: new Map(), toolArguments: new Map() };
  // The groups come in no set order.
  const ids = (grouping: StepGrouping) =>
    new Set(stepGroups(STEPS, grouping, context, null).map((group) => group.id));
  expect(ids("model")).toEqual(new Set(["claude-opus-4"]));
  expect(ids("kind")).toEqual(new Set(["Model call", "Tool call"]));
  expect(ids("category")).toEqual(new Set(["Model call", "shell"]));
});

test("a subagent's call counts as self time only what the steps inside it didn't spend", () => {
  const context = { turnNumbers: new Map(), prompts: new Map(), toolArguments: new Map() };
  const task: StepDetail = { ...BASH, name: "Task", tool_kind: "subagent", shell_stages: [] };
  const steps: TimelineStep[] = [
    step("turn", TURN, { durationSeconds: 30 }),
    step("task", task, { turnId: "turn", startSecond: 0, durationSeconds: 30 }),
    step("bash", BASH, { turnId: "turn", parentId: "task", startSecond: 5, durationSeconds: 20 }),
  ];
  const groups = stepGroups(steps, "name", context, null);
  expect(groups.find((group) => group.id === "Task")).toMatchObject({
    totalMs: 30_000,
    selfMs: 10_000,
  });
  expect(groups.find((group) => group.id === "Bash")).toMatchObject({
    totalMs: 20_000,
    selfMs: 20_000,
  });
});

test("a wait no call holds counts as waiting, not as self time", () => {
  const context = { turnNumbers: new Map(), prompts: new Map(), toolArguments: new Map() };
  const steps: TimelineStep[] = [
    step("turn", TURN, { durationSeconds: 60 }),
    step("wait", WAIT, { turnId: "turn", startSecond: 0, durationSeconds: 30 }),
  ];
  const [wait] = stepGroups(steps, "kind", context, null);
  expect(wait).toMatchObject({ id: "Wait", totalMs: 30_000, selfMs: 0, waitingMs: 30_000 });
});

test("each model call holds its context until the next starts, the last until it ends", () => {
  const points = contextPoints(
    [
      step("one", llm(1000), { startSecond: 0, durationSeconds: 5 }),
      step("bash", BASH, { startSecond: 5, durationSeconds: 5 }),
      step("two", llm(3000), { startSecond: 10, durationSeconds: 4 }),
    ],
    null,
    "claude-code",
  );
  expect(points).toEqual([
    { startMs: START_MS, endMs: START_MS + 10_000, tokens: 1000 },
    { startMs: START_MS + 10_000, endMs: START_MS + 14_000, tokens: 3000 },
  ]);
});

// A side request no transcript records, such as a WebFetch summary, carries no served model.
const SIDE_REQUEST = { ...llm(3000), requested_model: "claude-haiku", served_model: null };

test.each([
  {
    name: "a side request between two calls is left out",
    calls: [llm(80_000), SIDE_REQUEST, llm(82_000)],
    points: [
      [0, 20, 80_000],
      [20, 25, 82_000],
    ],
  },
  {
    name: "a call on another served model is kept",
    calls: [llm(80_000), { ...llm(40_000), served_model: "claude-sonnet-4" }],
    points: [
      [0, 10, 80_000],
      [10, 15, 40_000],
    ],
  },
  {
    name: "calls that all lack a served model are all kept",
    calls: [
      { ...llm(80_000), served_model: null },
      { ...llm(3000), served_model: null },
    ],
    points: [
      [0, 10, 80_000],
      [10, 15, 3000],
    ],
  },
])("the context track: $name", ({ calls, points }) => {
  const steps = calls.map((detail, index) =>
    step(`call-${String(index)}`, detail, { startSecond: index * 10, durationSeconds: 5 }),
  );
  expect(contextPoints(steps, null, "claude-code")).toEqual(
    points.map(([startSecond = 0, endSecond = 0, tokens]) => ({
      startMs: START_MS + startSecond * 1000,
      endMs: START_MS + endSecond * 1000,
      tokens,
    })),
  );
});

test("a commit is a git commit that succeeded", () => {
  expect(isCommit(step("ok", COMMIT))).toBe(true);
  expect(isCommit(step("failed", COMMIT, { status: "error" }))).toBe(false);
  expect(isCommit(step("status", BASH))).toBe(false);
});

test("a request error is a model call that failed or retried, not a failed tool call", () => {
  const call = step("call", llm(1));
  expect(isRequestError(call)).toBe(false);
  expect(isRequestError(step("failed", llm(1), { status: "error" }))).toBe(true);
  expect(isRequestError(step("retried", { ...llm(1), failed_attempt_count: 2 }))).toBe(true);
  expect(isRequestError(step("tool", BASH, { status: "error" }))).toBe(false);
});

test("subagent tool calls format raw subagent_type and agent_type labels for display", () => {
  const agent: ToolCall = { ...BASH, name: "Agent", tool_kind: "subagent", shell_stages: [] };
  const spawn: ToolCall = { ...BASH, name: "spawn_agent", tool_kind: "subagent", shell_stages: [] };

  expect(toolName(agent, toolArguments('{"subagent_type":"general-purpose"}'))).toBe(
    "General purpose subagent",
  );
  expect(toolName(agent, toolArguments('{"subagent_type":"ci-investigator"}'))).toBe(
    "CI investigator subagent",
  );
  expect(toolName(agent, toolArguments('{"subagent_type":"Explore"}'))).toBe("Explore subagent");
  expect(toolName(agent, toolArguments('{"subagent_type":"MyCustomAgent"}'))).toBe(
    "MyCustomAgent subagent",
  );
  expect(toolName(spawn, toolArguments('{"agent_type":"explorer"}'))).toBe("Explorer subagent");
  expect(toolName(agent, toolArguments('{"subagent_type":"  "}'))).toBe("Agent");
  expect(toolName(agent, toolArguments("{}"))).toBe("Agent");
});
