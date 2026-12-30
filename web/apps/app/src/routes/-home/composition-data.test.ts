// @vitest-environment node
import { compositionResult } from "./composition-fixture";
import { QueryResult } from "@scry/api/model";
import type { MetricResponseOutput, QueryResultOutput } from "@scry/api/model";
import { describe, expect, it } from "vite-plus/test";
import { answer, initialEdits } from "../../../dev-data/api.ts";
import { buildWorld } from "../../../dev-data/world.ts";
import {
  COMPOSITION_SQL,
  cacheReadSummary,
  segmentTotal,
  speedCosts,
  speedNewTokens,
  tokenTypeCosts,
  tokenTypeCounts,
} from "./composition-data";

const FROM = "2026-11-03T00:00:00Z";
const TO = "2026-11-10T00:00:00Z";
const NANO_USD = 1e9;

function tokenTypeAnswer(
  rows: ReadonlyArray<
    [
      string,
      number | null,
      number | null,
      number | null,
      number | null,
      number | null,
      number | null,
      number | null,
    ]
  >,
): QueryResultOutput {
  return compositionResult(rows.map((row) => [...row, "person", null]));
}

function spendMetric(
  dimensions: readonly string[],
  rows: ReadonlyArray<{ readonly values: ReadonlyArray<string | null>; readonly dollars: number }>,
): MetricResponseOutput {
  return {
    metric: "usage.cost_estimated",
    from: FROM,
    to: TO,
    bucket: null,
    dimensions: [...dimensions],
    values: [
      {
        name: "cost_estimated",
        description: "",
        unit: "nano_usd",
        is_additive: true,
        empty_bucket: "zero",
      },
    ],
    series: rows.map(({ values, dollars }) => ({
      dimensions: [...values],
      points: [{ start: FROM, samples: 1, values: [dollars * NANO_USD] }],
    })),
    next_page_token: null,
  };
}

function tokensMetric(
  dimensions: readonly string[],
  rows: ReadonlyArray<{ readonly values: ReadonlyArray<string | null>; readonly tokens: number }>,
): MetricResponseOutput {
  return {
    metric: "scry.tokens",
    from: FROM,
    to: TO,
    bucket: null,
    dimensions: [...dimensions],
    values: [
      {
        name: "tokens",
        description: "",
        unit: "tokens",
        is_additive: true,
        empty_bucket: "zero",
      },
    ],
    series: rows.map(({ values, tokens }) => ({
      dimensions: [...values],
      points: [{ start: FROM, samples: 1, values: [tokens] }],
    })),
    next_page_token: null,
  };
}

describe("tokenTypeCosts", () => {
  const MIXED = tokenTypeAnswer([
    ["metered", 4, 1, 2, 10, 9, 0.5, 0],
    ["overflow", 1, 0.5, 0.5, 3, 4.5, 0.25, 0],
    ["included", 20, 5, 10, 40, 45, 2.5, 0],
    ["unknown", 2, 0.5, 0, 5, 4.5, 0, 0],
  ]);

  it.each([
    {
      basis: "total" as const,
      amounts: [27, 7, 12.5, 58],
      total: 104.5,
      diff: 63 - 3.25,
    },
    {
      basis: "spent" as const,
      amounts: [5, 1.5, 2.5, 13],
      total: 22,
      diff: 13.5 - 0.75,
    },
    {
      basis: "plan_value" as const,
      amounts: [20, 5, 10, 40],
      total: 75,
      diff: 45 - 2.5,
    },
  ])(
    "sums only the billing kinds $basis counts and nets write premium",
    ({ basis, amounts, total, diff }) => {
      const parsed = tokenTypeCosts(MIXED, basis);
      expect(parsed.segments.map((segment) => segment.amount)).toEqual(amounts);
      expect(parsed.total).toBeCloseTo(total, 6);
      expect(parsed.cachePriceDifferenceUsd).toBeCloseTo(diff, 6);
    },
  );

  it("withholds the API-price difference when the selected basis has unpriced cache lines", () => {
    const partiallyUnpriced = tokenTypeAnswer([
      ["metered", 4, 1, 2, 10, 9, 0.5, 0],
      ["included", 20, 5, 10, 40, 45, 2.5, 3],
    ]);
    expect(tokenTypeCosts(partiallyUnpriced, "total").cachePriceDifferenceUsd).toBeNull();
    expect(tokenTypeCosts(partiallyUnpriced, "plan_value").cachePriceDifferenceUsd).toBeNull();
    // Spent excludes `included`, so its priced rows keep their estimate.
    expect(tokenTypeCosts(partiallyUnpriced, "spent").cachePriceDifferenceUsd).toBeCloseTo(8.5, 6);
  });

  it("withholds the API-price difference when write premium exceeds cache-read discount", () => {
    const coldCache = tokenTypeAnswer([["metered", 1, 0.1, 8, 2, 0.9, 1.6, 0]]);
    expect(tokenTypeCosts(coldCache, "spent").cachePriceDifferenceUsd).toBeNull();
  });

  it("treats null numeric cells as zero without failing", () => {
    const nullable = tokenTypeAnswer([["metered", null, 2, null, 3, null, null, null]]);
    const parsed = tokenTypeCosts(nullable, "spent");
    expect(parsed.segments.map((segment) => segment.amount)).toEqual([0, 2, 0, 3]);
    expect(parsed.total).toBe(5);
    expect(parsed.cachePriceDifferenceUsd).toBeNull();
  });
});

describe("tokenTypeCounts and cacheReadSummary", () => {
  it("combines 5m and 1h cache writes and computes cache reads out of all processed tokens", () => {
    const response = tokensMetric(
      ["kind"],
      [
        { values: ["input_uncached"], tokens: 1_000 },
        { values: ["cache_read"], tokens: 16_000 },
        { values: ["cache_write_5m"], tokens: 1_500 },
        { values: ["cache_write_1h"], tokens: 500 },
        { values: ["output"], tokens: 1_000 },
      ],
    );
    const segments = tokenTypeCounts(response);
    expect(segments.map((segment) => [segment.label, segment.amount])).toEqual([
      ["Uncached input", 1_000],
      ["Cache reads", 16_000],
      ["Cache writes", 2_000],
      ["Output", 1_000],
    ]);
    expect(segmentTotal(segments)).toBe(20_000);
    expect(cacheReadSummary(response)).toEqual({
      cacheReadTokens: 16_000,
      processedTokens: 20_000,
      share: 0.8,
    });
  });

  it("returns null share when no tokens were processed", () => {
    expect(cacheReadSummary(tokensMetric(["kind"], []))).toEqual({
      cacheReadTokens: 0,
      processedTokens: 0,
      share: null,
    });
  });
});

describe("speedCosts and speedNewTokens", () => {
  it("groups spend by speed toward the selected basis, ranked largest first with Unassigned last", () => {
    const response = spendMetric(
      ["speed", "billing_kind"],
      [
        { values: ["standard", "metered"], dollars: 5 },
        { values: ["standard", "included"], dollars: 50 },
        { values: ["fast", "metered"], dollars: 12 },
        { values: ["ultrafast", "overflow"], dollars: 2 },
        { values: [null, "metered"], dollars: 20 },
        { values: ["", "unknown"], dollars: 30 },
      ],
    );

    const spent = speedCosts(response, "spent");
    expect(spent.map((segment) => [segment.label, segment.amount])).toEqual([
      ["Fast", 12],
      ["Standard", 5],
      ["Ultrafast", 2],
      ["Unassigned", 20],
    ]);

    const total = speedCosts(response, "total");
    expect(total.map((segment) => [segment.label, segment.amount])).toEqual([
      ["Standard", 55],
      ["Fast", 12],
      ["Ultrafast", 2],
      ["Unassigned", 50],
    ]);
  });

  it("counts new tokens by speed while leaving out cache reads", () => {
    const response = tokensMetric(
      ["kind", "speed"],
      [
        { values: ["cache_read", "standard"], tokens: 900_000 },
        { values: ["cache_read", "fast"], tokens: 500_000 },
        { values: ["input_uncached", "standard"], tokens: 4_000 },
        { values: ["output", "standard"], tokens: 1_000 },
        { values: ["cache_write_5m", "fast"], tokens: 6_000 },
        { values: ["output", "fast"], tokens: 2_000 },
        { values: ["output", null], tokens: 9_000 },
      ],
    );
    const segments = speedNewTokens(response);
    expect(segments.map((segment) => [segment.label, segment.amount])).toEqual([
      ["Fast", 8_000],
      ["Standard", 5_000],
      ["Unassigned", 9_000],
    ]);
  });

  it("falls back to Unassigned when a response carries no speed dimension", () => {
    const response = spendMetric(["billing_kind"], [{ values: ["metered"], dollars: 15 }]);
    expect(speedCosts(response, "spent").map((segment) => [segment.label, segment.amount])).toEqual(
      [["Unassigned", 15]],
    );
  });
});

describe("synthetic dev query handler for COMPOSITION_SQL", () => {
  const NOW_MS = Date.parse("2026-11-12T09:30:00Z");

  function runDevQuery(dataset: "typical" | "rough" | "new-install") {
    const world = buildWorld(dataset, NOW_MS);
    const response = answer(
      world,
      initialEdits(world),
      "POST",
      new URL("/api/v0/query", "http://dev.invalid"),
      {
        query: { source: "sql", sql: COMPOSITION_SQL, parameters: [] },
        range_start: "2026-11-05T09:30:00Z",
        range_end: "2026-11-12T09:30:00Z",
      },
    );
    expect(response.status).toBe(200);
    return QueryResult.parse(response.body);
  }

  it("answers typical data with positive token-type costs and a trustworthy API-price difference", () => {
    const parsed = tokenTypeCosts(runDevQuery("typical"), "total");
    expect(parsed.total).toBeGreaterThan(0);
    expect(parsed.cachePriceDifferenceUsd).not.toBeNull();
    expect(parsed.cachePriceDifferenceUsd ?? 0).toBeGreaterThan(0);
  });

  it("answers rough data and withholds the API-price difference when unpriced cache lines exist", () => {
    const parsed = tokenTypeCosts(runDevQuery("rough"), "total");
    expect(parsed.total).toBeGreaterThan(0);
    expect(parsed.cachePriceDifferenceUsd).toBeNull();
  });

  it("answers new-install data under total while leaving spent at zero", () => {
    const result = runDevQuery("new-install");
    expect(tokenTypeCosts(result, "total").total).toBeGreaterThan(0);
    expect(tokenTypeCosts(result, "spent").total).toBe(0);
  });
});
