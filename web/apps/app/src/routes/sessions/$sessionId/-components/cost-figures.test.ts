// @vitest-environment node
import type { StepDetail, TimelineStep, TurnCostGroupOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { COSTLIEST_CALL_LIMIT, contextChart, costliestCalls, turnCostChart } from "./cost-figures";
import { LLM_CALL, TURN, step } from "./session-fixtures";
import { contextPoints } from "./session-steps";

// The fixtures' steps start at 01:00:00 UTC on 2026-11-01.
const START_MS = Date.UTC(2026, 10, 1, 1, 0, 0);

function costGroup(overrides: Partial<TurnCostGroupOutput>): TurnCostGroupOutput {
  return {
    allocation: { kind: "turn", turn_id: "t1" },
    model: "claude-opus-4",
    origin: "own",
    cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 1_000_000_000, unknown: 0 },
    priced_line_count: 1,
    unpriced_line_count: 0,
    ...overrides,
  };
}

type LlmDetail = Extract<StepDetail, { kind: "llm_call" }>;

/** A model call of `model` that sent `cacheRead` tokens from the cache and cost `metered` nano-dollars. */
function call(model: string, cacheRead: number, metered: number): LlmDetail {
  return {
    ...LLM_CALL,
    requested_model: model,
    served_model: model,
    tokens: {
      input_uncached: 10,
      cache_read: cacheRead,
      cache_write_5m: 3,
      cache_write_1h: 2,
      cache_write_unspecified: 0,
      output: 7,
    },
    cost_estimated_nano_usd: { included: 0, overflow: 0, metered, unknown: 0 },
  };
}

const COMPACTION: StepDetail = {
  kind: "compaction",
  trigger: "auto",
  tokens_before: 72_000,
  tokens_after: 31_000,
  is_tokens_after_estimated: false,
};

test("context bars split each call's input into its buckets and mark a compaction before the next call", () => {
  const steps: TimelineStep[] = [
    step("turn", TURN, { durationSeconds: 30 }),
    step("a", call("claude-opus-4", 100, 0), { turnId: "turn", startSecond: 0 }),
    step("b", call("claude-opus-4", 300, 0), { turnId: "turn", startSecond: 10 }),
    step("compact", COMPACTION, { turnId: "turn", startSecond: 15 }),
    step("c", call("claude-opus-4", 50, 0), { turnId: "turn", startSecond: 20 }),
  ];
  const chart = contextChart(steps, START_MS, "claude-code");
  expect(chart.categories).toEqual(["+0 ms", "+10.0 s", "+20.0 s"]);
  expect(chart.series.map(({ name, values }) => [name, values])).toEqual([
    ["Cache read", [100, 300, 50]],
    ["Cache write", [5, 5, 5]],
    ["Uncached input", [10, 10, 10]],
  ]);
  expect(chart.models).toEqual(["claude-opus-4", "claude-opus-4", "claude-opus-4"]);
  expect(chart.marks).toEqual([{ index: 2, label: "compacted 72.0K → 31.0K tokens" }]);
  expect(chart.callsPerBar).toBe(1);
});

test("every compaction carries its label, for the chart to draw the first", () => {
  const steps: TimelineStep[] = [
    step("a", call("claude-opus-4", 100, 0), { startSecond: 0 }),
    step("compact-1", COMPACTION, { startSecond: 5 }),
    step("b", call("claude-opus-4", 100, 0), { startSecond: 10 }),
    step("compact-2", COMPACTION, { startSecond: 15 }),
    step("c", call("claude-opus-4", 100, 0), { startSecond: 20 }),
    step("d", call("claude-opus-4", 100, 0), { startSecond: 30 }),
    step("e", call("claude-opus-4", 100, 0), { startSecond: 40 }),
    step("f", call("claude-opus-4", 100, 0), { startSecond: 50 }),
  ];
  expect(contextChart(steps, START_MS, "claude-code").marks).toEqual([
    { index: 1, label: "compacted 72.0K → 31.0K tokens" },
    { index: 2, label: "compacted 72.0K → 31.0K tokens" },
  ]);
});

test("context bars leave out a call with no served model while another has one", () => {
  const sideRequest = { ...call("claude-haiku-4", 9, 0), served_model: null };
  const steps = [
    step("a", call("claude-opus-4", 100, 0), { startSecond: 0 }),
    step("side", sideRequest, { startSecond: 5 }),
  ];
  expect(contextChart(steps, START_MS, "claude-code").categories).toEqual(["+0 ms"]);
});

test("both Antigravity context charts keep a peak without generation metadata", () => {
  const inputs = [130, 135, 75];
  const requested = "gemini-helium-high";
  const steps = inputs.map((input, index) =>
    step(
      String(index),
      {
        ...LLM_CALL,
        requested_model: requested,
        served_model: index === 0 ? "gemini-4-helium" : null,
        duration_ms: index === 0 ? 1000 : null,
        ttft_ms: index === 0 ? 100 : null,
        tokens: { ...LLM_CALL.tokens, input_uncached: input, cache_read: 0 },
      },
      { startSecond: index * 2, durationSeconds: index === 0 ? 1 : null },
    ),
  );
  const points = contextPoints(steps, null, "antigravity");
  expect(points.map((point) => point.tokens)).toEqual(inputs);
  const chart = contextChart(steps, START_MS, "antigravity");
  expect(chart.models).toEqual(["gemini-4-helium", requested, requested]);
  expect(chart.series.find(({ id }) => id === "input_uncached")?.values).toEqual(inputs);
});

test("a session of more calls than bars folds neighbours into the bar of the largest call", () => {
  const steps = Array.from({ length: 401 }, (_, index) =>
    step(`call-${String(index)}`, call("claude-opus-4", index === 1 ? 900 : 100, 0), {
      startSecond: index,
    }),
  );
  const chart = contextChart(steps, START_MS, "claude-code");
  // 401 calls fold in runs of 4: 101 bars; the first run's largest call is the second.
  expect(chart.callsPerBar).toBe(4);
  expect(chart.categories).toHaveLength(101);
  expect(chart.categories[0]).toBe("+1.0 s");
  expect(chart.series.find(({ id }) => id === "cache_read")?.values[0]).toBe(900);
});

test("cost by turn stacks each turn's cost by model, costliest model first, and splits totals by billing kind", () => {
  const steps: TimelineStep[] = [
    step("t1", TURN, { startSecond: 0, durationSeconds: 5 }),
    step("t2", TURN, { startSecond: 10, durationSeconds: 5 }),
    step("a", call("claude-opus-4", 1, 3_000_000_000), { turnId: "t1", startSecond: 1 }),
    step("b", call("claude-sonnet-4", 1, 1_000_000_000), { turnId: "t1", startSecond: 2 }),
    step("c", call("claude-sonnet-4", 1, 2_000_000_000), { turnId: "t2", startSecond: 11 }),
    // The timeline's cost/model is not the iteration-line reader's contract.
    step("loose", call("claude-opus-4", 1, 9_000_000_000), { startSecond: 20 }),
  ];
  const chart = turnCostChart(
    [
      costGroup({
        model: "actual-opus-iteration",
        cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 3_000_000_000, unknown: 0 },
      }),
      costGroup({ model: "actual-sonnet-iteration" }),
      costGroup({
        allocation: { kind: "turn", turn_id: "t2" },
        model: "actual-sonnet-iteration",
        cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 2_000_000_000, unknown: 0 },
        origin: "descendant",
      }),
      costGroup({
        allocation: { kind: "unattributed", reason: "missing_turn" },
        model: "actual-opus-iteration",
        cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 9_000_000_000, unknown: 0 },
      }),
    ],
    steps,
    "spent",
  );
  expect(chart.categories).toEqual(["Turn 1", "Turn 2", "Unattributed"]);
  expect(chart.series.map(({ id, values, overall }) => [id, values, overall])).toEqual([
    ["actual-opus-iteration", [3, null, 9], 12],
    ["actual-sonnet-iteration", [1, 2, null], 3],
  ]);
  expect(chart.totalSplit.find(({ id }) => id === "metered")?.values).toEqual([4, 2, 9]);
  expect(chart.totalSplit.map(({ id }) => id)).toEqual(["metered", "overflow"]);
  expect(chart.unattributed[0]?.cost.metered).toBe(9_000_000_000);
});

test("cost by turn in plan value draws a plan-only session's bars and splits them by plan alone", () => {
  const plan = { included: 5_000_000_000, overflow: 0, metered: 0, unknown: 0 };
  const groups = [costGroup({ cost_estimated_nano_usd: plan })];
  const steps = [step("t1", TURN, { startSecond: 0, durationSeconds: 5 })];
  const spent = turnCostChart(groups, steps, "spent");
  const planValue = turnCostChart(groups, steps, "plan_value");
  expect(spent.series.map(({ values, overall }) => [values, overall])).toEqual([[[0], 0]]);
  expect(planValue.series.map(({ values, overall }) => [values, overall])).toEqual([[[5], 5]]);
  expect(planValue.totalSplit.map(({ id, values }) => [id, values])).toEqual([["included", [5]]]);
});

test("cost by turn in the total adds every billing kind, unknown included, each its kind of money", () => {
  const groups = [
    costGroup({
      cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 0, unknown: 5_000_000_000 },
    }),
    costGroup({
      allocation: { kind: "turn", turn_id: "t2" },
      cost_estimated_nano_usd: {
        included: 3_000_000_000,
        overflow: 2_000_000_000,
        metered: 1_000_000_000,
        unknown: 4_000_000_000,
      },
    }),
  ];
  const steps = [
    step("t1", TURN, { startSecond: 0, durationSeconds: 5 }),
    step("t2", TURN, { startSecond: 10, durationSeconds: 5 }),
  ];
  const chart = turnCostChart(groups, steps, "total");
  expect(chart.series.map(({ values, overall }) => [values, overall])).toEqual([[[5, 10], 15]]);
  expect(chart.totalSplit.map(({ id, values, moneyKind }) => [id, values, moneyKind])).toEqual([
    ["metered", [null, 1], "spent"],
    ["overflow", [null, 2], "spent"],
    ["included", [null, 3], "plan_value"],
    ["unknown", [5, 4], "unknown"],
  ]);
});

test("a session of more turns than bars folds neighbours, summing their cost, and names the runs", () => {
  const steps: TimelineStep[] = Array.from({ length: 241 }, (_, index) => [
    step(`t${String(index)}`, TURN, { startSecond: index * 10, durationSeconds: 5 }),
    step(`c${String(index)}`, call("claude-opus-4", 1, 1_000_000_000), {
      turnId: `t${String(index)}`,
      startSecond: index * 10 + 1,
    }),
  ]).flat();
  const chart = turnCostChart(
    Array.from({ length: 241 }, (_, index) =>
      costGroup({ allocation: { kind: "turn", turn_id: `t${String(index)}` } }),
    ),
    steps,
    "spent",
  );
  // 241 turns fold in runs of 3: 81 bars, the last holding one turn.
  expect(chart.turnsPerBar).toBe(3);
  expect(chart.categories).toHaveLength(81);
  expect(chart.categories[0]).toBe("Turns 1–3");
  expect(chart.categories.at(-1)).toBe("Turn 241");
  expect(chart.series[0]?.values[0]).toBe(3);
  expect(chart.series[0]?.values.at(-1)).toBe(1);
});

test("keeps unloaded captured turns, unknown prices and unattributed lines distinct from known zero", () => {
  const zero = { included: 0, overflow: 0, metered: 0, unknown: 0 };
  const chart = turnCostChart(
    [
      costGroup({
        allocation: { kind: "turn", turn_id: "unloaded-zero" },
        model: "zero",
        cost_estimated_nano_usd: zero,
      }),
      costGroup({
        allocation: { kind: "turn", turn_id: "unloaded-unpriced" },
        model: "no-price",
        cost_estimated_nano_usd: zero,
        priced_line_count: 0,
        unpriced_line_count: 3,
      }),
      costGroup({
        allocation: { kind: "unattributed", reason: "missing_launch_evidence" },
        model: null,
        origin: "descendant",
        cost_estimated_nano_usd: zero,
        priced_line_count: 0,
        unpriced_line_count: 2,
      }),
    ],
    [],
    "spent",
  );
  expect(chart.categories).toEqual([
    "Recorded unloaded-unp",
    "Recorded unloaded-zer",
    "Unattributed",
  ]);
  expect(chart.series.map(({ name, values, overall }) => [name, values, overall])).toEqual([
    ["zero", [null, 0, null], 0],
  ]);
  expect(chart.pricedLineCount).toBe(1);
  expect(chart.unpricedLineCount).toBe(5);
  expect(chart.unattributed).toEqual([
    { reason: "missing_launch_evidence", cost: zero, pricedLineCount: 0, unpricedLineCount: 2 },
  ]);
});

test("gives what a running total counts past the session's calls a bar of its own", () => {
  const cost = { included: 0, overflow: 0, metered: 1e9, unknown: 0 };
  const group = (reason: "unlisted" | "unexplained" | "missing_turn") => ({
    allocation: { kind: "unattributed" as const, reason },
    model: "claude-opus-4-1",
    origin: "own" as const,
    cost_estimated_nano_usd: cost,
    priced_line_count: 1,
    unpriced_line_count: 0,
  });
  const chart = turnCostChart(
    [group("missing_turn"), group("unexplained"), group("unlisted")],
    [],
    "total",
  );
  expect(chart.categories).toEqual(["Not listed", "Unknown turn", "Unattributed"]);
  expect(chart.series[0]?.values).toEqual([1, 1, 1]);
});

test("keeps an unattributed bar separate while bounding a large turn allocation", () => {
  const chart = turnCostChart(
    [
      ...Array.from({ length: 239 }, (_, index) =>
        costGroup({ allocation: { kind: "turn", turn_id: `captured-${String(index)}` } }),
      ),
      costGroup({
        allocation: { kind: "unattributed", reason: "ambiguous_path" },
        origin: "descendant",
      }),
    ],
    [],
    "spent",
  );
  expect(chart.categories.length).toBeLessThanOrEqual(120);
  expect(chart.categories.at(-1)).toBe("Unattributed");
  expect(chart.series[0]?.values.at(-1)).toBe(1);
  expect(chart.series[0]?.values.reduce<number>((sum, cost) => sum + (cost ?? 0), 0)).toBe(240);
});

test("a compaction in a folded chart marks the bar of its first call, and one after the last call marks none", () => {
  const calls = Array.from({ length: 241 }, (_, index) =>
    step(`call-${String(index)}`, call("claude-opus-4", 100, 0), { startSecond: index * 10 }),
  );
  // 241 calls fold in runs of 3; the compaction falls before call 100, in bar 33.
  const steps = [
    ...calls,
    step("compact", COMPACTION, { startSecond: 995 }),
    step("after-all", COMPACTION, { startSecond: 5000 }),
  ];
  const chart = contextChart(steps, START_MS, "claude-code");
  expect(chart.callsPerBar).toBe(3);
  expect(chart.marks.map(({ index }) => index)).toEqual([33]);
});

test("calls that cost the same rank by start, then by id", () => {
  const steps: TimelineStep[] = [
    step("b", call("claude-opus-4", 1, 1_000_000), { startSecond: 5 }),
    step("a", call("claude-opus-4", 1, 1_000_000), { startSecond: 5 }),
    step("early", call("claude-opus-4", 1, 1_000_000), { startSecond: 1 }),
  ];
  expect(costliestCalls(steps, START_MS, "spent").map((costly) => costly.step.id)).toEqual([
    "early",
    "a",
    "b",
  ]);
});

/** A model call that cost `cost`'s nano-dollars by billing kind, the rest as `call` makes it. */
function costCall(cost: Partial<LlmDetail["cost_estimated_nano_usd"]>): LlmDetail {
  return {
    ...call("claude-opus-4", 1, 0),
    cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 0, unknown: 0, ...cost },
  };
}

test("calls of equal plan value rank by money spent before their start", () => {
  const steps: TimelineStep[] = [
    step("cheap-first", costCall({ metered: 1_000_000 }), { startSecond: 1 }),
    step("dear-later", costCall({ metered: 3_000_000 }), { startSecond: 5 }),
  ];
  expect(costliestCalls(steps, START_MS, "plan_value").map((costly) => costly.step.id)).toEqual([
    "dear-later",
    "cheap-first",
  ]);
});

test("calls of equal total rank by money spent before plan value", () => {
  const steps: TimelineStep[] = [
    step("plan-first", costCall({ metered: 1_000_000, included: 2_000_000 }), { startSecond: 1 }),
    step("spent-later", costCall({ metered: 2_000_000, included: 1_000_000 }), { startSecond: 5 }),
  ];
  expect(costliestCalls(steps, START_MS, "total").map((costly) => costly.step.id)).toEqual([
    "spent-later",
    "plan-first",
  ]);
});

test("the most expensive calls rank by cost, skip a call that cost nothing and stop at the limit", () => {
  const steps: TimelineStep[] = [
    step("cheap", call("claude-opus-4", 1, 1_000_000), { startSecond: 1 }),
    step("dear", call("claude-opus-4", 1, 5_000_000), { startSecond: 5 }),
    step("free", call("claude-opus-4", 1, 0), { startSecond: 7 }),
    step("tie", call("claude-opus-4", 1, 5_000_000), { startSecond: 3 }),
  ];
  const ranked = costliestCalls(steps, START_MS, "spent");
  expect(ranked.map((costly) => costly.step.id)).toEqual(["tie", "dear", "cheap"]);
  expect(ranked[0]).toMatchObject({ offsetMs: 3000, dollars: 0.005, tokenTotal: 10 + 1 + 5 + 7 });

  const many = Array.from({ length: COSTLIEST_CALL_LIMIT + 5 }, (_, index) =>
    step(`call-${String(index)}`, call("claude-opus-4", 1, 1_000_000 + index), {
      startSecond: index,
    }),
  );
  expect(costliestCalls(many, START_MS, "spent")).toHaveLength(COSTLIEST_CALL_LIMIT);
});

test("calls whose billing is all unknown rank by that cost, so the costliest survives the limit", () => {
  const steps = Array.from({ length: 150 }, (_, index) =>
    step(
      `call-${String(index)}`,
      {
        ...call("claude-opus-4", 1, 0),
        cost_estimated_nano_usd: {
          metered: 0,
          overflow: 0,
          included: 0,
          unknown: index === 149 ? 9_000_000_000 : 1_000_000 + index,
        },
      },
      { startSecond: index },
    ),
  );
  const ranked = costliestCalls(steps, START_MS, "spent");
  expect(ranked).toHaveLength(COSTLIEST_CALL_LIMIT);
  expect(ranked.slice(0, 3).map((costly) => costly.step.id)).toEqual([
    "call-149",
    "call-148",
    "call-147",
  ]);
});
