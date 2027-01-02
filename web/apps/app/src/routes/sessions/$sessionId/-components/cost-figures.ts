import type {
  CostByBillingKindOutput,
  TimelineStepOutput,
  TokenCountsOutput,
  TurnCostGroupOutput,
  TurnCostReasonOutput,
} from "@scry/api/model";
import { formatCompactDuration } from "#/components/charts/format";
import type { CategoryMark } from "#/components/charts/options";
import type { ChartSeries } from "#/components/charts/series";
import type { TokenKinds } from "#/components/viz/token-mix";
import {
  BILLING_KINDS,
  BILLING_NAMES,
  MONEY_KIND_OF,
  NANO_USD_PER_USD,
  basisAmount,
  billingSplit,
  dollarAmounts,
  isBasisKind,
  presentBillingKinds,
  spentOf,
} from "#/lib/billing";
import type { BillingAmounts, SpendBasis } from "#/lib/billing";
import { modelName } from "#/lib/model-name";
import {
  NO_COST,
  addedCost,
  agentCalls,
  callModel,
  compactionTokens,
  inputTokens,
  modelCalls,
  tokenKinds,
} from "./session-steps";
import type { ModelCall } from "./session-steps";

// The most bars a chart draws: the chart's width holds fewer, so a session with more calls or turns
// folds its neighbours into one bar, and a session of 100,000 steps draws as fast as a short one.
const MAX_BARS = 120;

/** The most calls "Most expensive calls" ranks; a session of 100,000 calls doesn't list them all. */
export const COSTLIEST_CALL_LIMIT = 100;

/** The token buckets in their stacking order, with each one's share of its model hue. */
export const TOKEN_BUCKETS = [
  { id: "input_uncached", name: "Uncached input", opacity: 0.9 },
  { id: "cache_read", name: "Cache read", opacity: 0.45 },
  { id: "cache_write", name: "Cache write", opacity: 0.65 },
  { id: "output", name: "Output", opacity: 1 },
] as const;

/** One of the buckets a call's tokens split into. */
type TokenBucketId = (typeof TOKEN_BUCKETS)[number]["id"];

// The buckets of a call's input, stacked from the base with cache read first.
const CONTEXT_BUCKETS = [TOKEN_BUCKETS[1], TOKEN_BUCKETS[2], TOKEN_BUCKETS[0]] as const;

/** A call's tokens by bucket; all cache writes count as one. */
function tokenMix(tokens: TokenCountsOutput): Record<TokenBucketId, number> {
  return {
    cache_read: tokens.cache_read,
    cache_write: tokens.cache_write_5m + tokens.cache_write_1h + tokens.cache_write_unspecified,
    input_uncached: tokens.input_uncached,
    output: tokens.output,
  };
}

/** Consecutive items in at most `MAX_BARS` runs. */
interface FoldedRuns<T> {
  readonly runs: T[][];
  /** The items in each run but the last, which may hold fewer. */
  readonly runSize: number;
}

function foldedRuns<T>(items: readonly T[], barsMax: number): FoldedRuns<T> {
  const runSize = Math.max(1, Math.ceil(items.length / barsMax));
  const runs = Array.from({ length: Math.ceil(items.length / runSize) }, (_, run) =>
    items.slice(run * runSize, (run + 1) * runSize),
  );
  return { runs, runSize };
}

/** What "Context per model call" draws. */
export interface ContextChartData {
  /** Each bar's call, as its start's offset from the session's start. */
  readonly categories: readonly string[];
  /** The recorded model of each category's chosen call, aligned with categories. */
  readonly models: readonly string[];
  /** The input's buckets, as series: uncached input, cache write and cache read. */
  readonly series: readonly ChartSeries[];
  /** Where each compaction fell, between the bars it split. */
  readonly marks: readonly CategoryMark[];
  /** The calls each bar stands for: 1, unless the session made more calls than the chart has bars. */
  readonly callsPerBar: number;
}

/** The index of the first of `startsMs`, in order, at or after `atMs`; -1 when none is. */
function firstStartAtOrAfter(startsMs: readonly number[], atMs: number): number {
  let low = 0;
  let high = startsMs.length;
  while (low < high) {
    const middle = Math.floor((low + high) / 2);
    if ((startsMs[middle] ?? Infinity) < atMs) low = middle + 1;
    else high = middle;
  }
  return low === startsMs.length ? -1 : low;
}

/**
 * The input the session's agent sent with each model call (`agentCalls`) as one bar per call, or,
 * past `MAX_BARS` calls, per run of neighbours, drawn as the one that sent most. A compaction is
 * marked at the bar of the first call after it. Offsets count from `startMs`.
 */
export function contextChart(
  steps: readonly TimelineStepOutput[],
  startMs: number,
  harness: string | null,
): ContextChartData {
  const calls = agentCalls(steps, harness);
  const { runs, runSize } = foldedRuns(calls, MAX_BARS);
  const bars = runs.flatMap((run) => {
    let peak: ModelCall | undefined;
    for (const call of run) {
      if (peak === undefined || inputTokens(call.detail.tokens) > inputTokens(peak.detail.tokens)) {
        peak = call;
      }
    }
    return peak === undefined ? [] : [peak];
  });

  // Every compaction carries its label; the chart draws only the first, so labels never overlap.
  const callStartsMs = calls.map(({ step }) => Date.parse(step.start));
  const marks = steps.flatMap((step): CategoryMark[] => {
    if (step.detail.kind !== "compaction") return [];
    const after = firstStartAtOrAfter(callStartsMs, Date.parse(step.start));
    if (after === -1) return [];
    return [
      {
        index: Math.floor(after / runSize),
        label: `compacted ${compactionTokens(step.detail)}`.trim(),
      },
    ];
  });

  const mixes = bars.map(({ detail }) => tokenMix(detail.tokens));
  return {
    categories: bars.map(
      ({ step }) => `+${formatCompactDuration(Date.parse(step.start) - startMs)}`,
    ),
    models: bars.map(modelOf),
    // Output isn't part of the context a call carried.
    series: CONTEXT_BUCKETS.map(({ id, name }) => ({
      id,
      name,
      values: mixes.map((mix) => mix[id]),
    })),
    marks,
    callsPerBar: runSize,
  };
}

const UNKNOWN_MODEL = "Unknown model";

/** The model that answered a call, else the one asked for. */
function modelOf(call: ModelCall): string {
  return callModel(call.detail) ?? UNKNOWN_MODEL;
}

/** What "Cost by turn" draws. */
export interface TurnCostData {
  /** Each bar's turn: "Turn 3", or "Turns 5–8" where a bar folds neighbours. */
  readonly categories: readonly string[];
  /**
   * One series per model, the costliest first, with its whole-session spend toward the chart's basis
   * as its overall value; billing kinds outside the basis never add to it.
   */
  readonly series: readonly ChartSeries[];
  /** Each bar's spend toward the basis by billing kind, which its tooltip prints under the total. */
  readonly totalSplit: readonly ChartSeries[];
  /** The turns each bar stands for: 1, unless the session has more turns than the chart has bars. */
  readonly turnsPerBar: number;
  /** Actual priced usage-line records, including known zero. */
  readonly pricedLineCount: number;
  /** Actual usage-line records whose price is unknown. */
  readonly unpricedLineCount: number;
  /** Known priced amounts over the selected own/descendant scope, without unknown prices. */
  readonly knownCost: CostByBillingKindOutput;
  /** Known usage kept separate by the reason it cannot receive a turn. */
  readonly unattributed: readonly UnattributedCost[];
}

/** A subtotal for one unresolved allocation reason, with actual line-price coverage. */
export interface UnattributedCost {
  readonly reason: TurnCostReasonOutput;
  readonly cost: CostByBillingKindOutput;
  readonly pricedLineCount: number;
  readonly unpricedLineCount: number;
}

/**
 * The bar of each cost a running total counts past the session's calls, under its reason, which no
 * turn's id is. It isn't missing from the bars, as the other costs without a turn are unresolved.
 */
const RUNNING_TOTAL_BARS: ReadonlyMap<string, string> = new Map<TurnCostReasonOutput, string>([
  ["unlisted", "Not listed"],
  ["unexplained", "Unknown turn"],
]);

/** Whether `reason` names a cost with a bar of its own, which a running total counts. */
export function hasOwnBar(reason: TurnCostReasonOutput): boolean {
  return RUNNING_TOTAL_BARS.has(reason);
}

function unattributedCosts(groups: readonly TurnCostGroupOutput[]): UnattributedCost[] {
  const subtotals = new Map<UnattributedCost["reason"], UnattributedCost>();
  for (const group of groups) {
    if (group.allocation.kind !== "unattributed") continue;
    const { reason } = group.allocation;
    const before = subtotals.get(reason);
    subtotals.set(reason, {
      reason,
      cost: addedCost(before?.cost ?? NO_COST, group.cost_estimated_nano_usd),
      pricedLineCount: (before?.pricedLineCount ?? 0) + group.priced_line_count,
      unpricedLineCount: (before?.unpricedLineCount ?? 0) + group.unpriced_line_count,
    });
  }
  const costs = [...subtotals.values()];
  costs.sort((a, b) => a.reason.localeCompare(b.reason));
  return costs;
}

/** The bar a cost stands in: its turn's, its own of a running total, or null for the unattributed. */
function barKey(allocation: TurnCostGroupOutput["allocation"]): string | null {
  if (allocation.kind === "turn") return allocation.turn_id;
  return hasOwnBar(allocation.reason) ? allocation.reason : null;
}

/**
 * Known priced iteration-line subtotals toward `basis`: every billing kind for the total, money
 * spent, or plan value. They include allocated descendant lifetime usage, a bar for what a running
 * total counts past the session's calls, and an unattributed bar.
 * Timeline turns supply labels only; unloaded captured turns keep their IDs. Null values have no
 * priced lines, while known zero remains zero. No time establishes a launch.
 */
export function turnCostChart(
  groups: readonly TurnCostGroupOutput[],
  steps: readonly TimelineStepOutput[],
  basis: SpendBasis,
): TurnCostData {
  const groupsByTurn = new Map<string | null, TurnCostGroupOutput[]>();
  for (const group of groups) {
    const turn = barKey(group.allocation);
    const inTurn = groupsByTurn.get(turn);
    if (inTurn === undefined) groupsByTurn.set(turn, [group]);
    else inTurn.push(group);
  }
  const turns = steps.filter((step) => step.detail.kind === "turn");
  const numbers = new Map(turns.map((turn, index) => [turn.id, index + 1]));
  const unloaded = [...groupsByTurn.keys()].filter(
    (id): id is string => id !== null && !numbers.has(id) && !RUNNING_TOTAL_BARS.has(id),
  );
  unloaded.sort();
  const ids = [...turns.map((turn) => turn.id), ...unloaded];
  const ownBars = [...RUNNING_TOTAL_BARS.keys(), null].filter((key) => groupsByTurn.has(key));
  const { runs, runSize } = foldedRuns(ids, MAX_BARS - ownBars.length);
  const barTurns: ReadonlyArray<ReadonlyArray<string | null>> = [
    ...runs,
    ...ownBars.map((key) => [key]),
  ];
  const bars = barTurns.map((run) => {
    const byModel = new Map<string | null, CostByBillingKindOutput>();
    const priced = new Map<string | null, number>();
    let byKind = NO_COST;
    for (const turn of run) {
      for (const group of groupsByTurn.get(turn) ?? []) {
        const cost = group.cost_estimated_nano_usd;
        const model = group.model;
        byModel.set(model, addedCost(byModel.get(model) ?? NO_COST, cost));
        priced.set(model, (priced.get(model) ?? 0) + group.priced_line_count);
        byKind = addedCost(byKind, cost);
      }
    }
    return { byModel, byKind, priced };
  });

  // The legend's overall value: each model's cost over every bar.
  const overall = new Map<string | null, CostByBillingKindOutput>();
  const priced = new Map<string | null, number>();
  for (const group of groups) {
    priced.set(group.model, (priced.get(group.model) ?? 0) + group.priced_line_count);
  }
  for (const { byModel } of bars) {
    for (const [model, cost] of byModel) {
      overall.set(model, addedCost(overall.get(model) ?? NO_COST, cost));
    }
  }
  const dollarsOf = (cost: CostByBillingKindOutput | undefined) =>
    basisAmount(dollarAmounts(cost ?? NO_COST), basis);
  const models = [...overall.keys()].filter((model) => (priced.get(model) ?? 0) > 0);
  models.sort(
    (a, b) =>
      dollarsOf(overall.get(b)) - dollarsOf(overall.get(a)) || (a ?? "").localeCompare(b ?? ""),
  );

  const label = (run: ReadonlyArray<string | null>): string => {
    const first = run[0];
    if (first === null) return "Unattributed";
    if (first === undefined) return "No stored turn";
    const ownBar = RUNNING_TOTAL_BARS.get(first);
    if (ownBar !== undefined) return ownBar;
    const number = numbers.get(first);
    if (run.length === 1)
      return number === undefined ? `Recorded ${first.slice(0, 12)}` : `Turn ${String(number)}`;
    const last = run.at(-1);
    const end = last == null ? undefined : numbers.get(last);
    return number === undefined || end === undefined
      ? `${String(run.length)} recorded turns`
      : `Turns ${String(number)}–${String(end)}`;
  };
  let knownCost = NO_COST;
  let pricedLineCount = 0;
  let unpricedLineCount = 0;
  for (const group of groups) {
    knownCost = addedCost(knownCost, group.cost_estimated_nano_usd);
    pricedLineCount += group.priced_line_count;
    unpricedLineCount += group.unpriced_line_count;
  }
  return {
    categories: barTurns.map(label),
    series: models.map((model) => ({
      id: model ?? "",
      name: modelName(model),
      values: bars.map(({ byModel, priced: prices }) =>
        (prices.get(model) ?? 0) > 0 ? dollarsOf(byModel.get(model)) : null,
      ),
      overall: dollarsOf(overall.get(model)),
      detail:
        (priced.get(model) ?? 0) > 0
          ? billingSplit(dollarAmounts(overall.get(model) ?? NO_COST))
          : "No price",
    })),
    totalSplit: BILLING_KINDS.filter((kind) => isBasisKind(kind, basis)).map((kind) => ({
      id: kind,
      name: BILLING_NAMES[kind],
      moneyKind: MONEY_KIND_OF[kind],
      // A kind with no spend in a bar reads as absent, so a total names only the kinds it spans.
      values: bars.map(({ byKind }) =>
        byKind[kind] === 0 ? null : byKind[kind] / NANO_USD_PER_USD,
      ),
    })),
    turnsPerBar: runSize,
    pricedLineCount,
    unpricedLineCount,
    knownCost,
    unattributed: unattributedCosts(groups),
  };
}

/** One of the session's most expensive model calls. */
export interface CostliestCall {
  readonly step: TimelineStepOutput;
  readonly model: string;
  /** When it started, from the session's start, in milliseconds. */
  readonly offsetMs: number;
  readonly tokens: TokenKinds;
  /** Every bucket's tokens, input and output. */
  readonly tokenTotal: number;
  readonly cost: CostByBillingKindOutput;
  /** Its money toward the ranking's basis in dollars, the ranking's key. */
  readonly dollars: number;
  readonly unpricedLineCount: number;
}

/**
 * What ranks calls equal toward each basis, as `GET /usage/sessions` ranks sessions: money spent,
 * plan value and billing unknown, in that order, skipping the basis's own kinds (for Total: money
 * spent, then plan value).
 */
const TIE_BREAKS = {
  total: [spentOf, (amounts) => amounts.included],
  spent: [(amounts) => amounts.included, (amounts) => amounts.unknown],
  plan_value: [spentOf, (amounts) => amounts.unknown],
} as const satisfies Record<
  SpendBasis,
  readonly [(amounts: BillingAmounts) => number, (amounts: BillingAmounts) => number]
>;

/**
 * The model calls that cost most, the costliest first and at most `COSTLIEST_CALL_LIMIT`, by their
 * money toward `basis`, then by money spent, plan value and billing unknown, in that order,
 * skipping the basis's own kinds (for Total: money spent, then plan value); ties by start, then
 * id, so rows keep their place between reads. A call whose cost is nothing, such as one with no
 * price in force, ranks nowhere. Offsets count from `startMs`.
 */
export function costliestCalls(
  steps: readonly TimelineStepOutput[],
  startMs: number,
  basis: SpendBasis,
): CostliestCall[] {
  const ranked = modelCalls(steps).flatMap((call) => {
    const { step, detail } = call;
    const amounts = dollarAmounts(detail.cost_estimated_nano_usd);
    if (presentBillingKinds(amounts).length === 0) return [];
    const tokens = tokenKinds(detail.tokens);
    const costly: CostliestCall = {
      step,
      model: modelOf(call),
      offsetMs: Date.parse(step.start) - startMs,
      tokens,
      tokenTotal: inputTokens(detail.tokens) + tokens.output,
      cost: detail.cost_estimated_nano_usd,
      dollars: basisAmount(amounts, basis),
      unpricedLineCount: detail.unpriced_line_count,
    };
    return [{ costly, amounts }];
  });
  const [first, second] = TIE_BREAKS[basis];
  ranked.sort(
    (a, b) =>
      b.costly.dollars - a.costly.dollars ||
      first(b.amounts) - first(a.amounts) ||
      second(b.amounts) - second(a.amounts) ||
      a.costly.offsetMs - b.costly.offsetMs ||
      a.costly.step.id.localeCompare(b.costly.step.id),
  );
  return ranked.slice(0, COSTLIEST_CALL_LIMIT).map(({ costly }) => costly);
}
