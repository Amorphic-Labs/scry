// @vitest-environment node
import type { MetricResponseOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { figureTotal, summedValue } from "./metric-reads";

const FROM = "2026-11-01T00:00:00Z";

/** A totals answer of one count per harness, which its metric sums when `isAdditive`. */
function perHarness({
  isAdditive,
  counts,
}: {
  isAdditive: boolean;
  counts: readonly number[];
}): MetricResponseOutput {
  return {
    metric: "synthetic.calls",
    bucket: null,
    dimensions: ["harness"],
    from: FROM,
    to: "2026-11-02T00:00:00Z",
    next_page_token: null,
    values: [
      {
        name: "calls",
        description: "",
        unit: "count",
        is_additive: isAdditive,
        empty_bucket: "zero",
      },
    ],
    series: counts.map((count, index) => ({
      dimensions: [`harness-${index}`],
      points: [{ start: FROM, samples: 1, values: [count] }],
    })),
  };
}

const CALLS = { value: "calls", unit: "count" } as const;

test("a figure adds up the series of a value its metric sums", () => {
  expect(figureTotal(perHarness({ isAdditive: true, counts: [3, 4] }), CALLS)).toBe(7);
  expect(summedValue(perHarness({ isAdditive: true, counts: [3, 4] }), "calls")).toBe(7);
});

test("a figure never adds up the series of a count its metric doesn't sum", () => {
  // A distinct count per harness counts a session that used two harnesses in both.
  expect(figureTotal(perHarness({ isAdditive: false, counts: [3, 4] }), CALLS)).toBe(3);
  expect(() => summedValue(perHarness({ isAdditive: false, counts: [3, 4] }), "calls")).toThrow(
    "cannot add up value calls of metric synthetic.calls",
  );
});

test("a count over a range with no records reads 0, whether or not its metric sums it", () => {
  expect(figureTotal(perHarness({ isAdditive: true, counts: [] }), CALLS)).toBe(0);
  expect(figureTotal(perHarness({ isAdditive: false, counts: [] }), CALLS)).toBe(0);
  expect(
    figureTotal(perHarness({ isAdditive: false, counts: [] }), { value: "calls", unit: "ms" }),
  ).toBeNull();
});
