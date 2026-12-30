// @vitest-environment node
import type { MetricResponseOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { durationPercentiles, figureOf, trendLines } from "./tool-figures";
import { FIGURE_VALUES } from "./tool-queries";
import type { FigureId } from "./tool-queries";

const FROM = "2026-11-01T00:00:00Z";

/** A figure's total over a range: one series holding `value`, or none for a range without records. */
function totalAnswer(id: FigureId, value: number | null): MetricResponseOutput {
  const { metricId, value: name } = FIGURE_VALUES[id];
  return {
    metric: metricId,
    bucket: null,
    dimensions: [""],
    from: FROM,
    to: "2026-11-02T00:00:00Z",
    next_page_token: null,
    values: [
      {
        name,
        description: name,
        unit: id === "failures" ? "ratio" : "count",
        empty_bucket: "zero",
        is_additive: true,
      },
    ],
    series:
      value === null
        ? []
        : [{ dimensions: [""], points: [{ start: FROM, samples: 1, values: [value] }] }],
  };
}

/** A loaded query of `response`. */
function loaded(response: MetricResponseOutput) {
  return {
    status: "success",
    data: { data: response, status: 200, headers: new Headers() },
  } as const;
}

const NOT_LOADED = { status: "pending", data: undefined } as const;

/** The figure `id` shows from its total over the range and the compared period, with no chart. */
function figure(id: FigureId, value: number | null, previous: number | null) {
  return figureOf(
    id,
    {
      total: loaded(totalAnswer(id, value)),
      previousTotal: loaded(totalAnswer(id, previous)),
      buckets: NOT_LOADED,
    },
    { isCompared: true, waitMs: null, whole: undefined },
  );
}

test("a count over a range without records is a true zero, as is its compared period's", () => {
  expect(figure("waits", null, null)).toMatchObject({ status: "measured", value: 0, previous: 0 });
  expect(figure("calls", 12, null)).toMatchObject({ status: "measured", value: 12, previous: 0 });
});

test("a rate or percentile over a range without calls names what it lacks", () => {
  expect(figure("failures", null, null)).toMatchObject({
    status: "uncovered",
    gap: "No call with a known outcome in this range",
  });
  expect(figure("p95", null, 300)).toMatchObject({
    status: "uncovered",
    gap: "No finished calls in this range",
  });
});

test("p95 has no line under it and says behind its info button that it includes permission waits", () => {
  const p95 = figure("p95", 1200, 1000);
  expect(p95).not.toHaveProperty("note");
  expect(p95.info).toContain("permission decision");
});

test("permission waits keep their total time behind the info button, with no line under the value", () => {
  const waits = figureOf(
    "waits",
    { total: loaded(totalAnswer("waits", 4)), previousTotal: NOT_LOADED, buckets: NOT_LOADED },
    { isCompared: false, waitMs: 185_000, whole: undefined },
  );
  expect(waits).toMatchObject({ status: "measured" });
  expect(waits).not.toHaveProperty("note");
  expect(waits.info).toBe("Calls waited 3 m 05 s in all for a permission decision.");
});

test("permission waits without a total time have no line and no info about one", () => {
  const waits = figure("waits", null, null);
  expect(waits).not.toHaveProperty("note");
  expect(waits).not.toHaveProperty("info");
});

/** A bucketed answer of one harness series per entry of `byHarness`, each value named in `names`. */
function bucketed(
  names: readonly string[],
  byHarness: Record<string, ReadonlyArray<readonly number[]>>,
): MetricResponseOutput {
  return {
    metric: "tools.calls",
    bucket: { count: 4, unit: "hour", time_zone: "UTC" },
    dimensions: ["harness"],
    from: FROM,
    to: "2026-11-02T00:00:00Z",
    next_page_token: null,
    values: names.map((name) => ({
      name,
      description: name,
      unit: "count",
      empty_bucket: "zero",
      is_additive: true,
    })),
    series: Object.entries(byHarness).map(([harness, points]) => ({
      dimensions: [harness],
      points: points.map((values, index) => ({
        start: `2026-11-01T0${index * 4}:00:00Z`,
        samples: 1,
        values: [...values],
      })),
    })),
  };
}

test("p50, p95 and p99 are each charted from their own value, and the legend's from the total", () => {
  const names = ["duration_ms_p50", "duration_ms_p95", "duration_ms_p99"];
  const data = durationPercentiles(
    bucketed(names, {
      "claude-code": [
        [10, 20, 30],
        [11, 21, 31],
      ],
    }),
    { ...bucketed(names, { "claude-code": [[12, 22, 32]] }), bucket: null },
  );
  expect(data.groups).toEqual([
    {
      id: "all",
      name: "All calls",
      p50: [10, 11],
      p95: [20, 21],
      p99: [30, 31],
      overall: { p50: 12, p95: 22, p99: 32 },
    },
  ]);
  expect(
    durationPercentiles(bucketed(names, { "claude-code": [[10, 20, 30]] }), undefined).groups[0],
  ).not.toHaveProperty("overall");
});

test.each([
  {
    case: "a count's harness lines, one per harness",
    isAdditive: true,
    answer: bucketed(["call_count"], { "claude-code": [[1], [2]], codex: [[3], [4]] }),
    expected: [
      [1, 2],
      [3, 4],
    ],
  },
  {
    case: "a rate's series, each its own",
    isAdditive: false,
    answer: bucketed(["call_count"], { "claude-code": [[5], [6]] }),
    expected: [[5, 6]],
  },
  {
    case: "no lines before the answer loads",
    isAdditive: true,
    answer: undefined,
    expected: [],
  },
  {
    case: "no lines for an answer without buckets",
    isAdditive: true,
    answer: { ...bucketed(["call_count"], { codex: [[1]] }), bucket: null },
    expected: [],
  },
])("trend lines: $case", ({ answer, isAdditive, expected }) => {
  expect(trendLines(answer, isAdditive, "call_count")).toEqual(expected);
});
