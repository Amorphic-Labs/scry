// @vitest-environment node
import { exactDollars, ranked } from "../../../../dev-data/rankings.ts";
import type {
  CostliestSessionsOutput,
  MetricResponseOutput,
  MetricUnitOutput,
} from "@scry/api/model";
import { describe, expect, test } from "vite-plus/test";
import { OTHER_MODELS_ID } from "#/components/charts/palette";
import { BILLING_UNKNOWN_REASON } from "#/lib/billing";
import { bucketedTimes, metricTotal } from "#/lib/metric-reads";
import {
  abortedNote,
  billingAmounts,
  cacheWarmth,
  contextPeaks,
  coverage,
  modelRows,
  newTokensAnswer,
  rankedModelIds,
  reReadRatio,
  sessionRows,
  figureParts,
  splitSeries,
  tokenMix,
  unpricedLine,
  undatedLine,
  unpricedRestLine,
} from "./usage-data";

const HOUR_MS = 3_600_000;
const FROM = "2026-11-01T00:00:00Z";
const FROM_MS = Date.parse(FROM);
const BUCKET_HOURS = 4;

const SPEND_DIMENSIONS = [
  "model",
  "harness",
  "speed",
  "billing_kind",
  "account",
  "started_by",
  "person_id",
];
const SESSIONS_DIMENSIONS = ["model", "harness", "billing_kind", "account", "person_id"];

/**
 * One series of a synthetic answer: its dimensions' values, unknown when missing or null, and its
 * points by hour from `from`.
 */
interface SeriesInput {
  dims: Record<string, string | null>;
  points: Array<[hour: number, value: number]>;
}

/**
 * A synthetic answer of `metric`'s one value in `unit`, from `from` for `hours`, its series given
 * as dimensions and points. With `bucketHours`, it fills every bucket from the one that holds
 * `from`, as the API does: an empty bucket is zero, or null for a ratio.
 */
function answer(
  metric: string,
  unit: MetricUnitOutput,
  {
    dimensions,
    series,
    hours = 24,
    from = FROM,
    bucketHours = null,
  }: {
    dimensions: string[];
    series: SeriesInput[];
    hours?: number;
    from?: string;
    bucketHours?: number | null;
  },
): MetricResponseOutput {
  const fromMs = Date.parse(from);
  const toMs = fromMs + hours * HOUR_MS;
  // A total is one point over the whole range; buckets start on multiples of their span in UTC.
  const spanMs = bucketHours === null ? toMs - fromMs : bucketHours * HOUR_MS;
  const firstMs = bucketHours === null ? fromMs : fromMs - (fromMs % spanMs);
  const starts = Array.from(
    { length: Math.ceil((toMs - firstMs) / spanMs) },
    (_, index) => firstMs + index * spanMs,
  );
  const isRatio = unit === "ratio";
  return {
    metric,
    from,
    to: new Date(toMs).toISOString(),
    bucket: bucketHours === null ? null : { count: bucketHours, unit: "hour", time_zone: "UTC" },
    dimensions,
    values: [
      {
        name: "value",
        description: "",
        unit,
        is_additive: !isRatio,
        empty_bucket: isRatio ? "gap" : "zero",
      },
    ],
    series: series.map(({ dims, points }) => ({
      dimensions: dimensions.map((name) => dims[name] ?? null),
      points: starts.map((startMs) => {
        const inBucket = points.filter(([hour]) => {
          const ms = fromMs + hour * HOUR_MS;
          return ms >= startMs && ms < startMs + spanMs;
        });
        const value = inBucket.reduce((sum, [, pointValue]) => sum + pointValue, 0);
        return {
          start: new Date(startMs).toISOString(),
          samples: inBucket.length,
          values: [inBucket.length === 0 && isRatio ? null : value],
        };
      }),
    })),
    next_page_token: null,
  };
}

function spendSeries(
  model: string | null,
  harness: string,
  billingKind: string,
  dollars: number,
): SeriesInput {
  return {
    dims: { model, harness, billing_kind: billingKind },
    points: [[0, dollars * 1e9]],
  };
}

describe("a range with calls", () => {
  const spend = answer("usage.cost_estimated", "nano_usd", {
    dimensions: SPEND_DIMENSIONS,
    series: [
      spendSeries("claude-opus-4-1", "claude-code", "included", 210),
      spendSeries("claude-opus-4-1", "claude-code", "unknown", 41.2),
      spendSeries("gpt-5-codex", "codex", "metered", 12.4),
    ],
  });

  test("sums spend per billing kind in dollars, and the figure's total across them", () => {
    expect(billingAmounts(spend)).toEqual({
      metered: 12.4,
      overflow: 0,
      included: 210,
      unknown: 41.2,
    });
    expect(metricTotal(spend)).toBeCloseTo(263.6);
  });

  test("splits spend into the billing kinds present, in order, unknown saying why", () => {
    const series = splitSeries(spend, {
      split: "billing",
      combine: "sum",
      totals: spend,
      bucketCount: 1,
      modelIds: null,
    });
    expect(series.map((s) => [s.id, s.name])).toEqual([
      ["metered", "API"],
      ["included", "Plan value"],
      ["unknown", "Billing unknown"],
    ]);
    expect(series.at(-1)?.detail).toBe(BILLING_UNKNOWN_REASON);
  });

  test("names each harness's spend split by billing kind", () => {
    const series = splitSeries(spend, {
      split: "harness",
      combine: "sum",
      totals: spend,
      bucketCount: 1,
      modelIds: null,
    });
    expect(series.map((s) => [s.name, s.values, s.detail])).toEqual([
      ["Claude Code", [251.2], "Plan value ≈$210.00 · Billing unknown ?$41.20"],
      ["Codex", [12.4], "API $12.40"],
    ]);
  });

  test("names each harness's bucket split by billing kind for a line chart's tooltip", () => {
    const buckets = answer("usage.cost_estimated", "nano_usd", {
      dimensions: SPEND_DIMENSIONS,
      hours: 8,
      bucketHours: BUCKET_HOURS,
      series: [
        { dims: { harness: "claude-code", billing_kind: "included" }, points: [[0, 2e9]] },
        { dims: { harness: "claude-code", billing_kind: "metered" }, points: [[0, 1e9]] },
      ],
    });
    const lines = (hasBucketSplits: boolean) =>
      splitSeries(buckets, {
        split: "harness",
        combine: "sum",
        totals: buckets,
        bucketCount: 2,
        modelIds: null,
        hasBucketSplits,
      });

    expect(lines(true).map((s) => s.bucketDetails)).toEqual([
      ["API $1.00 · Plan value ≈$2.00", null],
    ]);
    expect(lines(false).map((s) => s.bucketDetails)).toEqual([undefined]);
  });

  test("a model's tooltip adds accounts within each bucket and stops at the plotted range", () => {
    const model = "gpt-5-codex";
    const buckets = answer("usage.cost_estimated", "nano_usd", {
      dimensions: SPEND_DIMENSIONS,
      hours: 12,
      bucketHours: BUCKET_HOURS,
      series: [
        {
          dims: { model, billing_kind: "metered", account: "first" },
          points: [
            [0, 1e9],
            [8, 7e9],
          ],
        },
        { dims: { model, billing_kind: "metered", account: "second" }, points: [[0, 2e9]] },
        { dims: { model, billing_kind: "included" }, points: [[4, 5e9]] },
      ],
    });
    const [line] = splitSeries(buckets, {
      split: "model",
      combine: "sum",
      totals: buckets,
      bucketCount: 2,
      modelIds: null,
      hasBucketSplits: true,
    });
    expect(line?.values).toEqual([3, 5]);
    expect(line?.bucketDetails).toEqual(["API $3.00", "Plan value ≈$5.00"]);
  });

  test("lines a compared period's buckets up with the range's by position", () => {
    const options = { bucketHours: BUCKET_HOURS, dimensions: SPEND_DIMENSIONS, hours: 24 } as const;
    const current = answer("usage.cost_estimated", "nano_usd", {
      ...options,
      series: [
        {
          dims: { billing_kind: "metered" },
          points: [
            [0, 1e9],
            [8, 2e9],
          ],
        },
      ],
    });
    const previous = answer("usage.cost_estimated", "nano_usd", {
      ...options,
      from: new Date(FROM_MS - 24 * HOUR_MS).toISOString(),
      series: [{ dims: { billing_kind: "metered" }, points: [[4, 3e9]] }],
    });
    const { times } = bucketedTimes(current);
    const split = (response: MetricResponseOutput) =>
      splitSeries(response, {
        split: "billing",
        combine: "sum",
        totals: response,
        bucketCount: times.length,
        modelIds: null,
      }).map((s) => s.values);

    expect(times).toEqual([0, 4, 8, 12, 16, 20].map((hour) => FROM_MS + hour * HOUR_MS));
    // A bucket with no calls is zero spend, not a gap.
    expect(split(current)).toEqual([[1, 0, 2, 0, 0, 0]]);
    expect(split(previous)).toEqual([[0, 3, 0, 0, 0, 0]]);
  });

  test("takes each bucket's start and span from the API, which cuts the first before the range", () => {
    const response = answer("usage.cost_estimated", "nano_usd", {
      dimensions: SPEND_DIMENSIONS,
      series: [{ dims: { billing_kind: "metered" }, points: [] }],
      from: "2026-11-01T01:30:00Z",
      hours: 8,
      bucketHours: BUCKET_HOURS,
    });
    expect(bucketedTimes(response)).toEqual({
      times: [0, 4, 8].map((hour) => FROM_MS + hour * HOUR_MS),
      bucket: { count: BUCKET_HOURS, unit: "hour", time_zone: "UTC" },
    });
  });
});

describe("a range with no calls", () => {
  const empty = (metric: string, unit: MetricUnitOutput) =>
    answer(metric, unit, { dimensions: SESSIONS_DIMENSIONS, series: [] });

  test("shows true zeros for sums and distinct counts", () => {
    expect(metricTotal(empty("usage.cost_estimated", "nano_usd"))).toBe(0);
    expect(metricTotal(empty("usage.sessions", "count"))).toBe(0);
  });

  test("splits into no series, so the chart names the empty range", () => {
    const spend = empty("usage.cost_estimated", "nano_usd");
    const series = splitSeries(spend, {
      split: "billing",
      combine: "sum",
      totals: spend,
      bucketCount: 6,
      modelIds: null,
    });
    expect(series).toEqual([]);
  });
});

describe("distinct counts", () => {
  const OPUS = { model: "claude-opus-5-5", harness: "claude-code" };
  // One session whose early calls were bracketed by quota samples and whose later ones weren't.
  const oneSessionTwoKinds = answer("usage.sessions", "count", {
    dimensions: SESSIONS_DIMENSIONS,
    series: [
      { dims: { ...OPUS, billing_kind: "included" }, points: [[0, 1]] },
      { dims: { ...OPUS, billing_kind: "unknown" }, points: [[0, 1]] },
    ],
  });

  test("draw no count for a model whose sessions span billing kinds", () => {
    const series = splitSeries(oneSessionTwoKinds, {
      split: "model",
      combine: "distinct",
      totals: oneSessionTwoKinds,
      bucketCount: 1,
      modelIds: null,
    });
    expect(series.map((s) => [s.id, s.values, s.overall ?? null])).toEqual([
      ["claude-opus-5-5", [null], null],
    ]);
  });
});

describe("a distinct count's harness parts", () => {
  // Claude Code's calls ran on two models, and one call on both, so its model series overlap; Opus's
  // were metered and included, so it has a series of each.
  const dimensions = SPEND_DIMENSIONS;
  const opus = { model: "claude-opus-5-5", harness: "claude-code" };
  const byModel = (hours: number | null) =>
    answer("usage.calls", "count", {
      dimensions,
      hours: 8,
      bucketHours: hours,
      series: [
        { dims: { ...opus, billing_kind: "metered" }, points: [[0, 2]] },
        { dims: { ...opus, billing_kind: "included" }, points: [[0, 1]] },
        { dims: { model: "claude-haiku-5-5", harness: "claude-code" }, points: [[4, 2]] },
        { dims: { model: "gpt-6-luna", harness: "codex" }, points: [[0, 2]] },
      ],
    });
  const harnessBuckets = answer("usage.calls", "count", {
    dimensions: ["harness"],
    hours: 8,
    bucketHours: BUCKET_HOURS,
    series: [
      {
        dims: { harness: "claude-code" },
        points: [
          [0, 3],
          [4, 2],
        ],
      },
      { dims: { harness: "codex" }, points: [[0, 2]] },
    ],
  });
  // One call ran on both models, so Claude Code made 4 calls, not the 3 and 2 its models count.
  const harnessTotals = answer("usage.calls", "count", {
    dimensions: ["harness"],
    hours: 8,
    series: [
      { dims: { harness: "claude-code" }, points: [[0, 4]] },
      { dims: { harness: "codex" }, points: [[0, 2]] },
    ],
  });
  // The groupings by model, whose parts each have one series.
  const modelGrouping = (hours: number | null) =>
    answer("usage.calls", "count", {
      dimensions: ["model"],
      hours: 8,
      bucketHours: hours,
      series: [
        { dims: { model: "claude-opus-5-5" }, points: [[0, 3]] },
        { dims: { model: "claude-haiku-5-5" }, points: [[4, 2]] },
        { dims: { model: "gpt-6-luna" }, points: [[0, 2]] },
      ],
    });
  const period = {
    total: byModel(null),
    buckets: byModel(BUCKET_HOURS),
    headline: harnessTotals,
    groupings: {
      overall: harnessBuckets,
      harness: { total: harnessTotals, buckets: harnessBuckets },
      model: { total: modelGrouping(null), buckets: modelGrouping(BUCKET_HOURS) },
    },
  };
  const options = { combine: "distinct", bucketCount: 2 } as const;

  test("take each harness's buckets and total from the answers grouped by harness", () => {
    const parts = figureParts(period, { ...options, split: "harness" });
    expect(parts.map((s) => [s.id, s.values, s.overall ?? null])).toEqual([
      ["claude-code", [3, 2], 4],
      ["codex", [2, 0], 2],
    ]);
  });

  test("take each model's from the answers grouped by model", () => {
    const parts = figureParts(period, { ...options, split: "model" });
    expect(parts.map((s) => [s.id, s.values, s.overall ?? null])).toEqual([
      ["claude-opus-5-5", [3, 0], 3],
      ["claude-haiku-5-5", [0, 2], 2],
      ["gpt-6-luna", [2, 0], 2],
    ]);
  });

  test("a figure whose value adds splits its own series, and has no groupings to read", () => {
    const sum = { ...period, groupings: null };
    const parts = figureParts(sum, { ...options, combine: "sum", split: "harness" });
    expect(parts.map((s) => [s.id, s.values])).toEqual([
      ["claude-code", [3, 2]],
      ["codex", [2, 0]],
    ]);
    expect(() => figureParts(sum, { ...options, split: "harness" })).toThrow(
      "cannot find the groupings of figure usage.calls",
    );
  });
});

// The calls were read on their own, a bucket later than the cold calls: their first bucket has no
// cold-call bucket to join, and the cold calls' first has no calls.
test("cache warmth joins cold calls to calls by bucket start, not position", () => {
  const cold = answer("usage.cache_misses_after_idle", "count", {
    dimensions: [],
    hours: 12,
    bucketHours: BUCKET_HOURS,
    series: [
      {
        dims: {},
        points: [
          [0, 1],
          [4, 2],
          [8, 3],
        ],
      },
    ],
  });
  const calls = answer("usage.calls", "count", {
    dimensions: [],
    hours: 12,
    from: new Date(FROM_MS + BUCKET_HOURS * HOUR_MS).toISOString(),
    bucketHours: BUCKET_HOURS,
    series: [
      {
        dims: {},
        points: [
          [0, 4],
          [4, 10],
        ],
      },
    ],
  });
  const warmth = cacheWarmth(cold, calls);
  expect(warmth.chart.series.map((series) => series.values)).toEqual([[null, 50, 30]]);
  expect([warmth.coldCalls, warmth.calls]).toEqual([6, 14]);
});

test("takes each series' total from the answer with no buckets, never the buckets' sum", () => {
  // One session ran in both buckets: the buckets count it twice, the total once.
  const sessionSeries = (points: Array<[number, number]>) => [
    { dims: { model: "claude-opus-4-1", harness: "claude-code" }, points },
  ];
  const buckets = answer("usage.sessions", "count", {
    dimensions: SESSIONS_DIMENSIONS,
    bucketHours: BUCKET_HOURS,
    hours: 8,
    series: sessionSeries([
      [0, 1],
      [4, 1],
    ]),
  });
  const totals = answer("usage.sessions", "count", {
    dimensions: SESSIONS_DIMENSIONS,
    hours: 8,
    series: sessionSeries([[0, 1]]),
  });
  const series = splitSeries(buckets, {
    split: "model",
    combine: "distinct",
    bucketCount: 2,
    totals,
    modelIds: null,
  });
  expect(series.map((s) => [s.values, s.overall ?? null])).toEqual([[[1, 1], 1]]);
});

test("a model named other stays separate from the subtotal and appears only once", () => {
  const totals = answer("usage.cost_estimated", "nano_usd", {
    dimensions: SPEND_DIMENSIONS,
    series: [
      spendSeries("other", "codex", "metered", 2),
      spendSeries("gpt-6", "codex", "metered", 1),
    ],
  });
  const lines = (modelIds: string[] | null) =>
    splitSeries(totals, { split: "model", combine: "sum", totals, bucketCount: 1, modelIds }).map(
      ({ id, name, values }) => [id, name, values],
    );
  expect(lines(null)).toEqual([
    ["other", "other", [2]],
    ["gpt-6", "gpt-6", [1]],
  ]);
  expect(lines(["other"])).toEqual([
    ["other", "other", [2]],
    [OTHER_MODELS_ID, "1 other model", [1]],
  ]);
});

describe("many models", () => {
  const models = ["m1", "m2", "m3", "m4", "m5", "m6", "m7"];
  const spend = answer("usage.cost_estimated", "nano_usd", {
    dimensions: SPEND_DIMENSIONS,
    series: models.map((model, index) => spendSeries(model, "codex", "metered", 70 - index * 10)),
  });
  const calls = answer("usage.calls", "count", {
    dimensions: SPEND_DIMENSIONS,
    series: models.map((model, index): SeriesInput => ({
      dims: { model, harness: "codex" },
      points: [[0, 70 - index * 10]],
    })),
  });

  test("a spend chart draws the five largest and sums the rest into Other", () => {
    const series = splitSeries(spend, {
      split: "model",
      combine: "sum",
      totals: spend,
      bucketCount: 1,
      modelIds: rankedModelIds(spend),
    });
    expect(series.map((s) => [s.id, s.values])).toEqual([
      ["m1", [70]],
      ["m2", [60]],
      ["m3", [50]],
      ["m4", [40]],
      ["m5", [30]],
      [OTHER_MODELS_ID, [30]],
    ]);
  });

  test("a distinct count draws the five largest and no Other, which would add across models", () => {
    const series = splitSeries(calls, {
      split: "model",
      combine: "distinct",
      totals: calls,
      bucketCount: 1,
      modelIds: rankedModelIds(calls),
    });
    expect(series.map((s) => s.id)).toEqual(["m1", "m2", "m3", "m4", "m5"]);
  });

  test("each key counts the models it grouped, once across harnesses and billing kinds", () => {
    const totals = answer("usage.cost_estimated", "nano_usd", {
      dimensions: SPEND_DIMENSIONS,
      series: [
        ...models.map((model) => spendSeries(model, "codex", "metered", 2)),
        spendSeries("m7", "claude-code", "included", 3),
      ],
    });
    const last = (keep: number) =>
      splitSeries(totals, {
        split: "model",
        combine: "sum",
        totals,
        bucketCount: 1,
        modelIds: models.slice(0, keep),
      }).at(-1);
    expect(last(5)).toMatchObject({ name: "2 other models", overall: 7 });
    expect(last(3)).toMatchObject({ name: "4 other models", overall: 11 });
    expect(last(6)).toMatchObject({ name: "1 other model", overall: 5 });
  });
});

describe("cache hit", () => {
  const dimensions = ["model", "harness"];

  test("shows a single series' rate as a percentage", () => {
    const hit = answer("usage.cache_read_share", "ratio", {
      dimensions,
      series: [
        { dims: { model: "claude-opus-4-1", harness: "claude-code" }, points: [[0, 0.912]] },
      ],
    });
    expect(metricTotal(hit)).toBeCloseTo(91.2);
  });

  test("leaves a model's rate empty when two series answer for it, and reads an idle bucket as 100% with no misses", () => {
    const hit = answer("usage.cache_read_share", "ratio", {
      dimensions,
      bucketHours: BUCKET_HOURS,
      hours: 8,
      series: [
        { dims: { model: "claude-opus-4-1", harness: "claude-code" }, points: [[0, 0.5]] },
        { dims: { model: "gpt-5", harness: "codex" }, points: [[0, 0.4]] },
        { dims: { model: "gpt-5", harness: "other-harness" }, points: [[0, 0.6]] },
      ],
    });
    const series = splitSeries(hit, {
      split: "model",
      combine: "ratio",
      totals: hit,
      bucketCount: 2,
      modelIds: null,
    });
    expect(series.map((s) => [s.id, s.values, s.overall ?? null])).toEqual([
      ["gpt-5", [null, null], null],
      ["claude-opus-4-1", [50, 100], 50],
    ]);
  });
});

describe("tokens", () => {
  const tokensTotal = answer("scry.tokens", "tokens", {
    dimensions: ["model", "kind", "harness"],
    series: [
      {
        dims: { model: "claude-opus-4-1", kind: "cache_read", harness: "claude-code" },
        points: [[0, 900]],
      },
      {
        dims: { model: "claude-opus-4-1", kind: "cache_write_5m", harness: "claude-code" },
        points: [[0, 30]],
      },
      {
        dims: { model: "claude-opus-4-1", kind: "cache_write_1h", harness: "claude-code" },
        points: [[0, 10]],
      },
      {
        dims: { model: "claude-opus-4-1", kind: "input_uncached", harness: "claude-code" },
        points: [[0, 20]],
      },
      {
        dims: { model: "claude-opus-4-1", kind: "output", harness: "claude-code" },
        points: [[0, 40]],
      },
    ],
  });

  test("counts new tokens as output, uncached input and cache writes, in the headline and the compared period", () => {
    const period = {
      total: tokensTotal,
      buckets: tokensTotal,
      headline: tokensTotal,
      groupings: null,
    };
    const newTokens = newTokensAnswer({ metric: "scry.tokens", current: period, compared: period });
    expect(metricTotal(newTokens.current.headline)).toBe(100);
    expect(metricTotal(newTokens.current.buckets)).toBe(100);
    expect(newTokens.compared === null ? null : metricTotal(newTokens.compared.headline)).toBe(100);
  });

  test("names undated readings separately for each period and counts cache reads once", () => {
    const period = {
      total: tokensTotal,
      headline: tokensTotal,
      buckets: tokensTotal,
      groupings: null,
    };
    const tokens = { metric: "scry.tokens", current: period, compared: null };
    expect(undatedLine(tokens)).toBeNull();
    const series = tokensTotal.series.map((row, i) => ({
      ...row,
      undated: { samples: 1, values: [i + 1] },
    }));
    const current = { ...period, buckets: { ...tokensTotal, series } };
    const compared = { ...period, buckets: { ...tokensTotal, series: series.slice(0, 2) } };
    expect(undatedLine({ ...tokens, current, compared })).toBe(
      "Charts over time leave out 15 tokens and 3 tokens of the comparison whose time isn’t known. The totals include them.",
    );
  });

  test("sums the token mix per kind, both cache writes together", () => {
    expect(tokenMix(tokensTotal)).toEqual({
      cacheRead: 900,
      cacheWrite: 40,
      inputUncached: 20,
      output: 40,
    });
  });
});

describe("coverage", () => {
  const dimensions = ["status", "model", "harness"];

  test("names the unpriced models once each, and counts aborted calls beside spend", () => {
    const covered = coverage(
      answer("usage.coverage", "count", {
        dimensions,
        series: [
          { dims: { status: "priced", model: "claude-opus-4-1" }, points: [[0, 400]] },
          {
            dims: { status: "unpriced", model: "gpt-reserve, codex-auto-review" },
            points: [[0, 9]],
          },
          { dims: { status: "unpriced", model: "gpt-reserve" }, points: [[0, 3]] },
          { dims: { status: "aborted", model: null }, points: [[0, 2]] },
        ],
      }),
    );
    expect(unpricedLine(covered)).toBe(
      "12 codex-auto-review, gpt-reserve calls have no price, so Spent leaves them out.",
    );
    expect(abortedNote(covered)).toBe("2 aborted calls of unknown cost aren't in spend.");
  });

  test("names calls with no model id as an unknown model", () => {
    const covered = coverage(
      answer("usage.coverage", "count", {
        dimensions,
        series: [
          { dims: { status: "unpriced", model: null, harness: "claude-code" }, points: [[0, 3]] },
        ],
      }),
    );
    expect(unpricedLine(covered)).toBe(
      "3 Unknown model calls have no price, so Spent leaves them out.",
    );
  });

  test("names a line with no model id in an unpriced call's list as an unknown model", () => {
    const covered = coverage(
      answer("usage.coverage", "count", {
        dimensions,
        series: [{ dims: { status: "unpriced", model: ", gpt-reserve" }, points: [[0, 4]] }],
      }),
    );
    expect(unpricedLine(covered)).toBe(
      "4 Unknown model, gpt-reserve calls have no price, so Spent leaves them out.",
    );
  });

  test("names the tokens of a model no listed call is on, which counts as no call", () => {
    const tokensOf = (model: string | null, count: number) => ({
      dims: { model, harness: "claude-code" },
      points: [[0, count]] as Array<[number, number]>,
    });
    const tokens = (series: Array<ReturnType<typeof tokensOf>>) =>
      answer("usage.unpriced_tokens", "count", { dimensions: ["model", "harness"], series });
    const covered = coverage(
      answer("usage.coverage", "count", {
        dimensions,
        series: [{ dims: { status: "unpriced", model: "gpt-reserve" }, points: [[0, 4]] }],
      }),
    );
    const listed = tokensOf("gpt-reserve", 9_000);
    expect(unpricedRestLine(tokens([listed]), covered)).toBeNull();
    expect(
      unpricedRestLine(tokens([listed, tokensOf("gpt-side", 1_200), tokensOf(null, 34)]), covered),
    ).toBe("1,234 tokens of Unknown model, gpt-side have no price, so Spent leaves them out.");
    expect(unpricedRestLine(tokens([tokensOf("gpt-side", 1)]), covered)).toBe(
      "1 token of gpt-side has no price, so Spent leaves it out.",
    );
  });

  test("says nothing when every call is priced and none aborted", () => {
    const covered = coverage(
      answer("usage.coverage", "count", {
        dimensions,
        series: [{ dims: { status: "priced", model: "claude-opus-4-1" }, points: [[0, 400]] }],
      }),
    );
    expect([unpricedLine(covered), abortedNote(covered)]).toEqual([null, null]);
  });
});

describe("model rows", () => {
  const spend = answer("usage.cost_estimated", "nano_usd", {
    dimensions: SPEND_DIMENSIONS,
    series: [
      spendSeries("claude-opus-4-1", "claude-code", "included", 20),
      spendSeries("claude-opus-4-1", "claude-code", "metered", 5),
    ],
  });
  const calls = answer("usage.calls", "count", {
    dimensions: SPEND_DIMENSIONS,
    series: [
      // One model's calls split by billing kind add up: a call has one kind.
      {
        dims: { model: "claude-opus-4-1", harness: "claude-code", billing_kind: "included" },
        points: [[0, 30]],
      },
      {
        dims: { model: "claude-opus-4-1", harness: "claude-code", billing_kind: "metered" },
        points: [[0, 12]],
      },
      // A model with calls but no price in force still gets a row.
      {
        dims: { model: "gpt-reserve", harness: "codex", billing_kind: "unknown" },
        points: [[0, 4]],
      },
    ],
  });
  const tokens = answer("scry.tokens", "tokens", {
    dimensions: ["model", "kind", "harness"],
    series: [{ dims: { model: "claude-opus-4-1", harness: "claude-code" }, points: [[0, 9000]] }],
  });
  const cacheHit = answer("usage.cache_read_share", "ratio", {
    dimensions: ["model", "harness"],
    series: [{ dims: { model: "claude-opus-4-1", harness: "claude-code" }, points: [[0, 0.8]] }],
  });

  test("give each model its calls, tokens, cache hit and spend by billing kind", () => {
    const rows = modelRows({ spend, calls, tokens, cacheHit });
    expect(rows).toEqual([
      {
        id: "claude-code\u0000claude-opus-4-1",
        model: "claude-opus-4-1",
        harness: "claude-code",
        calls: 42,
        tokens: 9000,
        cacheHit: 80,
        amounts: { metered: 5, overflow: 0, included: 20, unknown: 0 },
      },
      {
        id: "codex\u0000gpt-reserve",
        model: "gpt-reserve",
        harness: "codex",
        calls: 4,
        tokens: 0,
        cacheHit: null,
        amounts: null,
      },
    ]);
  });

  test("give a model id two harnesses ran a row under each", () => {
    // Calls that name no model, from both harnesses.
    const unnamed = (harness: string, dollars: number) =>
      spendSeries(null, harness, "metered", dollars);
    const unnamedSpend = answer("usage.cost_estimated", "nano_usd", {
      dimensions: SPEND_DIMENSIONS,
      series: [unnamed("claude-code", 3), unnamed("codex", 2)],
    });
    const none = (metric: string) =>
      answer(metric, "count", { dimensions: SPEND_DIMENSIONS, series: [] });
    const rows = modelRows({
      spend: unnamedSpend,
      calls: none("usage.calls"),
      tokens: none("scry.tokens"),
      cacheHit: none("usage.cache_read_share"),
    });
    expect(rows.map((row) => [row.model, row.harness, row.amounts?.metered])).toEqual([
      [null, "claude-code", 3],
      [null, "codex", 2],
    ]);
    // Each row's id is its own, so a table's sort breaks a tie between them.
    expect(new Set(rows.map((row) => row.id)).size).toBe(rows.length);
  });
});

describe("session rows", () => {
  const sessions: CostliestSessionsOutput = ranked([
    {
      session_id: "3f2a9c1e-77d0-4c1b-9a8e-0d5b2f6a4c11",
      is_deleted: false,
      harness: "codex",
      title: null,
      first_prompt: null,
      cwd: null,
      model: "gpt-5-codex",
      turn_count: 12,
      llm_call_count: 30,
      token_count: 120_000,
      new_token_count: 40_000,
      cost_estimated_nano_usd: {
        included: 3_000_000_000,
        overflow: 1_500_000_000,
        metered: 250_000_000,
        unknown: 500_000_000,
      },
      cost_usd: exactDollars({
        included: 3_000_000_000,
        overflow: 1_500_000_000,
        metered: 250_000_000,
        unknown: 500_000_000,
      }),
      unpriced_line_count: 2,
      tree: null,
    },
  ]);

  test("name an untitled session by its harness and the first 8 hex digits of its id", () => {
    expect(sessionRows(sessions, "spent")).toEqual([
      {
        id: "3f2a9c1e-77d0-4c1b-9a8e-0d5b2f6a4c11",
        title: "Codex 3f2a9c1e",
        isDeleted: false,
        isPrompt: false,
        harness: "codex",
        model: "gpt-5-codex",
        cwd: null,
        turns: 12,
        tokens: 40_000,
        amounts: { metered: 0.25, overflow: 1.5, included: 3, unknown: 0.5 },
        spend: 1.75,
        unpricedLines: 2,
      },
    ]);
  });

  test("rank a session by its plan value when the table ranks by plan value", () => {
    expect(sessionRows(sessions, "plan_value")[0]?.spend).toBe(3);
  });
});

describe("token views", () => {
  const tokenDimensions = ["model", "kind"];
  const tokens = (bucketHours: number | null) =>
    answer("scry.tokens", "tokens", {
      dimensions: tokenDimensions,
      bucketHours,
      series: [
        {
          dims: { model: "opus", kind: "cache_read" },
          points: [
            [1, 900],
            [5, 0],
          ],
        },
        { dims: { model: "opus", kind: "output" }, points: [[1, 10]] },
        { dims: { model: "opus", kind: "cache_write_5m" }, points: [[1, 20]] },
        {
          dims: { model: "haiku", kind: "output" },
          points: [
            [1, 5],
            [5, 5],
          ],
        },
      ],
    });

  test("the re-read ratio is cache reads over new tokens, per bucket and over the range", () => {
    const ratio = reReadRatio({ buckets: tokens(BUCKET_HOURS), total: tokens(null) });
    expect(ratio.overall).toBe(900 / 40);
    expect(ratio.chart.series[0]?.values.slice(0, 2)).toEqual([900 / 35, 0]);
    // A bucket without a new token has no ratio.
    expect(ratio.chart.series[0]?.values[2]).toBeNull();
  });

  test("context peaks count sessions past 90% and 75%, a floor when more pages follow", () => {
    const peaks = answer("usage.context_window_share", "ratio", {
      dimensions: ["session_id"],
      series: [0.97, 0.91, 0.8, 0.5].map((share, index) => ({
        dims: { session_id: `s${index}` },
        points: [[1, share]],
      })),
    });
    expect(contextPeaks(peaks)).toMatchObject({
      pastNinety: { count: 2, isAtLeast: false },
      pastThreeQuarters: { count: 3, isAtLeast: false },
    });
    expect(contextPeaks(peaks).sessions.map((session) => session.sharePercent)).toEqual([
      97, 91, 80, 50,
    ]);
    const firstPage = { ...peaks, series: peaks.series.slice(0, 2), next_page_token: "next" };
    expect(contextPeaks(firstPage).pastNinety).toEqual({ count: 2, isAtLeast: true });
  });
});
