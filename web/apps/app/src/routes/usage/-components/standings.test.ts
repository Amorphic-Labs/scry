// @vitest-environment node
import type { MetricResponseOutput, MetricUnitOutput, UsageFiguresOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { NO_BILLING_AMOUNTS } from "#/lib/billing";
import { standings } from "./standings";

/** One model's synthetic usage: its harness, new tokens, calls and metered spend in dollars. */
interface ModelUsage {
  readonly harness: string;
  readonly model: string;
  readonly tokens: number;
  readonly calls: number;
  readonly dollars: number | null;
}

function totalOf(
  metric: string,
  unit: MetricUnitOutput,
  dimensions: readonly string[],
  series: ReadonlyArray<{ dims: Record<string, string>; value: number }>,
): MetricResponseOutput {
  return {
    metric,
    from: "2026-11-01T00:00:00Z",
    to: "2026-11-08T00:00:00Z",
    bucket: null,
    dimensions: [...dimensions],
    values: [
      {
        name: "value",
        description: "",
        unit,
        is_additive: unit !== "ratio",
        empty_bucket: "zero",
      },
    ],
    series: series.map(({ dims, value }) => ({
      dimensions: dimensions.map((name) => dims[name] ?? null),
      points: [{ start: "2026-11-01T00:00:00Z", samples: 1, values: [value] }],
    })),
    next_page_token: null,
  };
}

function periodOf(usage: readonly ModelUsage[]) {
  const named = (row: ModelUsage) => ({ harness: row.harness, model: row.model });
  const answer = (response: MetricResponseOutput) => ({
    total: response,
    buckets: response,
    headline: response,
    groupings: null,
  });
  return {
    spend: answer(
      totalOf(
        "usage.cost_estimated",
        "nano_usd",
        ["model", "harness", "billing_kind"],
        usage.flatMap((row) =>
          row.dollars === null
            ? []
            : [{ dims: { ...named(row), billing_kind: "metered" }, value: row.dollars * 1e9 }],
        ),
      ),
    ),
    calls: answer(
      totalOf(
        "usage.calls",
        "count",
        ["model", "harness"],
        usage.map((row) => ({ dims: named(row), value: row.calls })),
      ),
    ),
    tokens: answer(
      totalOf(
        "scry.tokens",
        "tokens",
        ["model", "harness", "kind"],
        usage.map((row) => ({ dims: { ...named(row), kind: "output" }, value: row.tokens })),
      ),
    ),
    hit: answer(totalOf("usage.cache_read_share", "ratio", ["model", "harness"], [])),
  };
}

/** The figures answer for `current` and, when given, the compared period `before`. */
function figuresOf(
  current: readonly ModelUsage[],
  before: readonly ModelUsage[] | null,
): UsageFiguresOutput {
  const now = periodOf(current);
  const past = before === null ? null : periodOf(before);
  const figure = (metric: string, key: "spend" | "calls" | "tokens" | "hit") => ({
    metric,
    current: now[key],
    compared: past === null ? null : past[key],
  });
  return {
    figures: [
      figure("usage.cost_estimated", "spend"),
      figure("usage.calls", "calls"),
      figure("scry.tokens", "tokens"),
      figure("usage.cache_read_share", "hit"),
    ],
    table: "1",
    first_line_at: null,
  };
}

const OPUS = { harness: "claude-code", model: "opus", calls: 5, dollars: 10 };
const GPT = { harness: "codex", model: "gpt", calls: 5, dollars: 10 };

test("only a missing cost series makes a model or a whole harness unpriced", () => {
  const agent = { harness: "antigravity", model: "sample", calls: 1, tokens: 100 };
  const unknown = { ...agent, dollars: null };
  const free = { ...agent, dollars: 0 };
  const unpriced = standings(figuresOf([unknown], [free]));
  expect(unpriced.models[0]).toMatchObject({
    amounts: null,
    previous: { amounts: NO_BILLING_AMOUNTS },
  });
  expect(unpriced.harnesses[0]?.amounts).toBeNull();

  const priced = standings(figuresOf([free, { ...unknown, model: "other" }], [unknown]));
  expect(priced.models.find((row) => row.model === "sample")).toMatchObject({
    amounts: NO_BILLING_AMOUNTS,
    previous: { amounts: null },
  });
  expect(priced.harnesses[0]?.amounts).toEqual(NO_BILLING_AMOUNTS);
  expect(priced.models.find((row) => row.model === "other")?.previous?.amounts).toEqual(
    NO_BILLING_AMOUNTS,
  );
});

test("a harness keeps priced spend alongside unpriced models regardless of token rank", () => {
  const paid = { ...GPT, tokens: 100 };
  const unpriced = { ...GPT, model: "unpriced", dollars: null };
  for (const tokens of [10, 200]) {
    const result = standings(figuresOf([paid, { ...unpriced, tokens }], null));
    expect(result.harnesses[0]?.amounts).toEqual({ ...NO_BILLING_AMOUNTS, metered: paid.dollars });
  }
});

test.each([
  {
    name: "a harness only the compared period used",
    current: [{ ...OPUS, tokens: 100 }],
    before: [
      { ...OPUS, tokens: 50 },
      { ...GPT, tokens: 50 },
    ],
    harnesses: [
      ["claude-code", 100, 50],
      ["codex", 0, 50],
    ],
  },
  {
    name: "a model only the compared period used, under a harness this period also used",
    current: [{ ...OPUS, tokens: 100 }],
    before: [
      { ...OPUS, tokens: 50 },
      { ...OPUS, model: "sonnet", tokens: 30 },
    ],
    harnesses: [["claude-code", 100, 80]],
  },
  {
    name: "comparison off",
    current: [{ ...OPUS, tokens: 100 }],
    before: null,
    harnesses: [["claude-code", 100, null]],
  },
  // The panel then shows its empty state, not every past harness at 0%.
  {
    name: "no calls in the range, only in the compared period",
    current: [],
    before: [
      { ...OPUS, tokens: 60 },
      { ...GPT, tokens: 40 },
    ],
    harnesses: [],
  },
])("harness totals with $name", ({ current, before, harnesses }) => {
  const result = standings(figuresOf(current, before)).harnesses;
  expect(result.map((h) => [h.harness, h.newTokens, h.previous?.newTokens ?? null])).toEqual(
    harnesses,
  );
});

test.each([
  { name: "has spend", dollars: 12, price: 12e6 },
  { name: "has no priced spend", dollars: null, price: null },
])(
  "a model with tokens that $name has price $price per million new tokens",
  ({ dollars, price }) => {
    const { models, harnesses } = standings(figuresOf([{ ...OPUS, tokens: 1, dollars }], null));
    expect(models.map((model) => model.usdPerMillion)).toEqual([price]);
    expect(harnesses.map((harness) => harness.usdPerMillion)).toEqual([price]);
  },
);
