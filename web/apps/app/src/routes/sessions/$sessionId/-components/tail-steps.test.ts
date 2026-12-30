// @vitest-environment node
import type { StepDetail, TimelineStep } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { BASH, LLM_CALL, TURN, step } from "./session-fixtures";
import { activityBuckets, stepLine, stepKindName, tailSteps } from "./tail-steps";
import type { StepContext } from "./session-steps";

const START_MS = Date.UTC(2026, 10, 1, 1, 0, 0);

const NO_CONTEXT: StepContext = {
  turnNumbers: new Map(),
  prompts: new Map(),
  toolArguments: new Map(),
};

const SUBAGENT: StepDetail = { ...BASH, name: "Task", tool_kind: "subagent", category: null };

const STEPS: TimelineStep[] = [
  step("turn", TURN, { durationSeconds: 40 }),
  step("llm", LLM_CALL, { turnId: "turn", startSecond: 0 }),
  step("bash", BASH, { turnId: "turn", startSecond: 10 }),
  step("failed", BASH, { turnId: "turn", startSecond: 20, status: "error" }),
  step("agent", SUBAGENT, { turnId: "turn", startSecond: 30 }),
];

test("the tail lists every step but the turn, and each filter keeps what the timeline's keeps", () => {
  expect(tailSteps(STEPS, "all").map(({ id }) => id)).toEqual(["llm", "bash", "failed", "agent"]);
  expect(tailSteps(STEPS, "llm_calls").map(({ id }) => id)).toEqual(["llm"]);
  expect(tailSteps(STEPS, "tools").map(({ id }) => id)).toEqual(["bash", "failed", "agent"]);
  expect(tailSteps(STEPS, "errors").map(({ id }) => id)).toEqual(["failed"]);
});

test("a step's kind names what ran it", () => {
  expect(STEPS.slice(1).map(stepKindName)).toEqual(["model", "tool", "tool", "agent"]);
});

test("a model call's line gives its tokens in and out and its cost", () => {
  const llm = STEPS[1];
  expect(llm && stepLine(llm, NO_CONTEXT, "spent")).toBe("85.0K in, 500 out, $0.25");
});

test("a model call no price covers gives no cost", () => {
  const unpriced = step(
    "unpriced",
    {
      ...LLM_CALL,
      cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 0, unknown: 0 },
      unpriced_line_count: 1,
    },
    {},
  );
  expect(stepLine(unpriced, NO_CONTEXT, "spent")).toBe("85.0K in, 500 out");
});

test("a failed tool call's line leads with its exit code", () => {
  const failed = step("failed", { ...BASH, exit_code: 101 }, { status: "error" });
  expect(stepLine(failed, NO_CONTEXT, "spent")).toBe("exited 101: git status");
});

test("a step at the span's end counts in the last bucket and one before its start in the first", () => {
  const steps = [
    step("early", BASH, { startSecond: -5 }),
    step("late", BASH, { startSecond: 40 }),
    step("later", BASH, { startSecond: 90 }),
  ];
  const buckets = activityBuckets(steps, { startMs: START_MS, endMs: START_MS + 40_000 }, 4);
  expect(buckets.map(({ otherCount }) => otherCount)).toEqual([1, 0, 0, 2]);
});

test("steps count into buckets by start, a failure as failed rather than as its kind", () => {
  const steps = tailSteps(STEPS, "all");
  const buckets = activityBuckets(steps, { startMs: START_MS, endMs: START_MS + 40_000 }, 4);
  expect(buckets.map(({ startMs, ...counts }) => [startMs - START_MS, counts])).toEqual([
    [0, { modelCount: 1, otherCount: 0, failedCount: 0 }],
    [10_000, { modelCount: 0, otherCount: 1, failedCount: 0 }],
    [20_000, { modelCount: 0, otherCount: 0, failedCount: 1 }],
    [30_000, { modelCount: 0, otherCount: 1, failedCount: 0 }],
  ]);
});
