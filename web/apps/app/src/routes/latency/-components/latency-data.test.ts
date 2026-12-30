// @vitest-environment node
import type { MetricResponseOutput, MetricValueOutput } from "@scry/api/model";
import { expect, test, vi } from "vite-plus/test";
import { formatClockTime } from "#/components/charts/format";
import type { MetricQuery } from "#/lib/metric-reads";
import { comparedHarnessLines } from "#/lib/metric-reads";
import {
  allCallsData,
  attemptRows,
  chartYTitle,
  comparedGaps,
  coverageOf,
  coveredState,
  errorRows,
  figureOf,
  harnessRows,
  modelRows,
  percentileData,
  spreadPosition,
  spreadScale,
  spreadTicksMs,
  turnRows,
} from "./latency-data";

/** One series: its dimension values by name, and its values by name with its samples. */
interface SyntheticSeries {
  readonly dimensions: Readonly<Record<string, string | null>>;
  readonly values: Readonly<Record<string, number | null>>;
  readonly samples?: number;
}

const START = "2026-11-05T00:00:00Z";

/** A totals answer of `metric` keeping `dimensions`, with `values` in their units. */
function answer(
  metric: string,
  dimensions: readonly string[],
  values: Readonly<Record<string, MetricValueOutput["unit"]>>,
  series: readonly SyntheticSeries[],
): MetricResponseOutput {
  const names = Object.keys(values);
  return {
    metric,
    from: START,
    to: "2026-11-06T00:00:00Z",
    bucket: null,
    dimensions: [...dimensions],
    values: names.map((name) => ({
      name,
      description: "",
      unit: values[name] ?? "count",
      // Every count the latency metrics answer is a sum, whose groups add up.
      is_additive: values[name] === "count",
      empty_bucket: "gap",
    })),
    series: series.map((one) => ({
      dimensions: dimensions.map((name) => one.dimensions[name] ?? null),
      points: [
        {
          start: START,
          samples: one.samples ?? 1,
          values: names.map((name) => one.values[name] ?? null),
        },
      ],
    })),
    next_page_token: null,
  };
}

const PERCENTILE_UNITS = { p50: "milliseconds", p95: "milliseconds", p99: "milliseconds" } as const;

test("p95 changes match harnesses even when a harness appears or leaves", () => {
  const totals = (series: SyntheticSeries[]) =>
    answer("latency.request_ms", ["harness"], PERCENTILE_UNITS, series);
  const current = totals([
    { dimensions: { harness: "codex" }, values: { p95: 500 } },
    { dimensions: { harness: "claude-code" }, values: { p95: 200 } },
  ]);
  const previous = totals([
    { dimensions: { harness: "claude-code" }, values: { p95: 300 } },
    { dimensions: { harness: "other" }, values: { p95: 900 } },
  ]);
  expect(harnessRows(current, previous)).toMatchObject([
    { harness: "codex", previousP95Ms: null },
    { harness: "claude-code", previousP95Ms: 300 },
  ]);
  expect(harnessRows(current, undefined).map((row) => row.previousP95Ms)).toEqual([null, null]);
});
const COVERAGE_UNITS = {
  call_count: "count",
  timed_count: "count",
  ttft_count: "count",
  untimed_share: "ratio",
} as const;

/** A loaded query of `response`, as a figure reads it. */
function loaded(response: MetricResponseOutput) {
  return {
    status: "success",
    data: { data: response, status: 200, headers: new Headers() },
    error: null,
    failureReason: null,
    dataUpdatedAt: Date.parse(START),
    refetch: vi.fn<MetricQuery["refetch"]>(),
  } as const;
}

/** A query that hasn't loaded, or whose first load failed. */
function unloaded(status: "pending" | "error") {
  return {
    status,
    data: undefined,
    error: null,
    failureReason: null,
    dataUpdatedAt: 0,
    refetch: vi.fn<MetricQuery["refetch"]>(),
  } as const;
}

const PENDING = unloaded("pending");

test("a percentile figure compares its total with the compared period's, and names a range with none", () => {
  const total = (p95: number) =>
    answer("latency.request_ms", [], PERCENTILE_UNITS, [{ dimensions: {}, values: { p95 } }]);
  const figure = figureOf(
    "p95",
    {
      total: loaded(total(1200)),
      previousTotal: loaded(total(1000)),
      buckets: PENDING,
      allBuckets: PENDING,
    },
    { isCompared: true, measure: "request", range: "in the last 24 hours", comparedGap: null },
  );
  expect(figure).toMatchObject({ status: "measured", value: 1200, previous: 1000, worse: "up" });

  const empty = answer("latency.request_ms", [], PERCENTILE_UNITS, []);
  expect(
    figureOf(
      "p95",
      { total: loaded(empty), previousTotal: PENDING, buckets: PENDING, allBuckets: PENDING },
      { isCompared: false, measure: "request", range: "in the last 24 hours", comparedGap: null },
    ),
  ).toMatchObject({ status: "uncovered", gap: "No timed calls in the last 24 hours" });
});

test("a figure whose total failed to load names what it couldn't load", () => {
  expect(
    figureOf(
      "p95",
      {
        total: unloaded("error"),
        previousTotal: PENDING,
        buckets: PENDING,
        allBuckets: PENDING,
      },
      { isCompared: false, measure: "request", range: "in the last 24 hours", comparedGap: null },
    ),
  ).toMatchObject({ status: "uncovered", gap: "Couldn't load" });
});

test("a percentile figure names a range with none in its measure's words", () => {
  const empty = answer("latency.ttft_ms", [], PERCENTILE_UNITS, []);
  expect(
    figureOf(
      "p50",
      { total: loaded(empty), previousTotal: PENDING, buckets: PENDING, allBuckets: PENDING },
      { isCompared: false, measure: "ttft", range: "in the last 24 hours", comparedGap: null },
    ),
  ).toMatchObject({
    status: "uncovered",
    gap: "No calls with a time to first token in the last 24 hours",
  });
});

/** The p95 figure's reads, its compared total and chart as given, its total at 1.2 s. */
function p95Reads(
  previousTotal: ReturnType<typeof loaded> | ReturnType<typeof unloaded>,
  previousBuckets: ReturnType<typeof loaded> | ReturnType<typeof unloaded>,
) {
  const total = (p95: number) =>
    answer("latency.request_ms", [], PERCENTILE_UNITS, [{ dimensions: {}, values: { p95 } }]);
  return {
    total: loaded(total(1200)),
    previousTotal,
    buckets: PENDING,
    previousBuckets,
    allBuckets: PENDING,
    previousAllBuckets: PENDING,
  };
}

/** Every figure's reads, the measure's as given and the others' compared totals as `previousTotal`. */
function figureReads(
  measure: ReturnType<typeof p95Reads>,
  previousTotal: () => ReturnType<typeof loaded> | ReturnType<typeof unloaded>,
) {
  const other = () => p95Reads(previousTotal(), PENDING);
  return { measure, throughput: other(), errors: other(), calls: other() };
}

test("a figure whose compared total failed to load names the compared period, with a retry", () => {
  const reads = p95Reads(unloaded("error"), PENDING);
  const comparedGap =
    comparedGaps(
      figureReads(reads, () => PENDING),
      { isCompared: true },
    ).get("measure") ?? null;
  const figure = figureOf("p95", reads, {
    isCompared: true,
    measure: "request",
    range: "in the last 24 hours",
    comparedGap,
  });
  if (figure.status !== "measured") throw new Error(`cannot read a ${figure.status} figure`);
  expect(figure.previous).toBeNull();
  expect(figure.gaps.map((gap) => gap.reason)).toEqual([
    "Couldn't load the compared period: Something went wrong.",
  ]);
  figure.gaps[0]?.onRetry?.();
  expect(reads.previousTotal.refetch).toHaveBeenCalledOnce();

  expect(
    comparedGaps(
      figureReads(reads, () => PENDING),
      { isCompared: false },
    ).size,
  ).toBe(0);
});

test("a compared chart that failed to load leaves the figure its compared total and no gap", () => {
  const previous = answer("latency.request_ms", [], PERCENTILE_UNITS, [
    { dimensions: {}, values: { p95: 1000 } },
  ]);
  const reads = p95Reads(loaded(previous), unloaded("error"));
  const gaps = comparedGaps(
    figureReads(reads, () => loaded(previous)),
    { isCompared: true },
  );
  expect(gaps.size).toBe(0);
  expect(
    figureOf("p95", reads, {
      isCompared: true,
      measure: "request",
      range: "in the last 24 hours",
      comparedGap: gaps.get("measure") ?? null,
    }),
  ).toMatchObject({ status: "measured", previous: 1000, gaps: [] });
});

test("figures whose compared totals failed the same way share one retry, which fetches each", () => {
  const reads = figureReads(p95Reads(unloaded("error"), PENDING), () => unloaded("error"));
  const gaps = comparedGaps(reads, { isCompared: true });
  expect([...gaps.keys()]).toEqual(["measure", "throughput", "errors", "calls"]);

  gaps.get("measure")?.onRetry?.();
  for (const figure of Object.values(reads)) {
    expect(figure.previousTotal.refetch).toHaveBeenCalledOnce();
  }
});

test("the calls figure counts an empty range as 0 and names its untimed share", () => {
  const calls = answer("latency.coverage", [], COVERAGE_UNITS, [
    { dimensions: {}, values: { call_count: 200, timed_count: 150, untimed_share: 0.25 } },
  ]);
  const figure = figureOf(
    "calls",
    { total: loaded(calls), previousTotal: PENDING, buckets: PENDING, allBuckets: PENDING },
    { isCompared: false, measure: "request", range: "in the last 24 hours", comparedGap: null },
  );
  expect(figure).toMatchObject({ status: "measured", value: 200 });
  // The label row has no room for the untimed share, so the info button holds it with its definition.
  expect(figure.info).toContain("25.0% of calls untimed");
  expect(figure.info).toContain("no recorded duration");

  const none = answer("latency.coverage", [], COVERAGE_UNITS, []);
  expect(
    figureOf(
      "errors",
      {
        total: loaded(answer("latency.errors", [], { error_count: "count" }, [])),
        previousTotal: loaded(none),
        buckets: PENDING,
        allBuckets: PENDING,
      },
      { isCompared: false, measure: "request", range: "in the last 24 hours", comparedGap: null },
    ),
  ).toMatchObject({ status: "measured", value: 0 });
});

test("a chart's y title names what its ticks count: the tokens of a rate, a count's bucket", () => {
  const bucket = { count: 4, unit: "hour", time_zone: "UTC" } as const;
  expect(chartYTitle("throughput", "request", bucket)).toBe("Output tokens");
  expect(chartYTitle("p95", "ttft", bucket)).toBe("Time to first token p95");
  expect(chartYTitle("errors", "request", bucket)).toBe("Errors per 4 hours");
});

/** An hourly answer of `metric` from `start`: each harness's values of `name`, one per hour. */
function hourly(
  metric: string,
  units: Readonly<Record<string, MetricValueOutput["unit"]>>,
  start: string,
  name: string,
  byHarness: ReadonlyMap<string, ReadonlyArray<number | null>>,
): MetricResponseOutput {
  return {
    ...answer(metric, ["harness"], units, []),
    bucket: { count: 1, unit: "hour", time_zone: "UTC" },
    series: [...byHarness].map(([harness, values]) => ({
      dimensions: [harness],
      points: values.map((value, index) => ({
        start: new Date(Date.parse(start) + index * 3_600_000).toISOString(),
        samples: 1,
        values: Object.keys(units).map((unitName) => (unitName === name ? value : null)),
      })),
    })),
  };
}

test("the hero draws each harness's compared period dashed in its color, bucket for bucket", () => {
  const p95 = (start: string, values: ReadonlyArray<number | null>) =>
    hourly(
      "latency.request_ms",
      PERCENTILE_UNITS,
      start,
      "p95",
      new Map([["claude-code", values]]),
    );
  const current = p95("2026-11-05T00:00:00Z", [200, 300]);
  const previous = p95("2026-11-04T00:00:00Z", [150, null]);
  const figure = { value: "p95", unit: "ms" } as const;

  const lines = comparedHarnessLines(current, previous, figure, "Previous period");
  expect(lines.series).toEqual([
    { id: "claude-code", name: "Claude Code", values: [200, 300] },
    {
      id: "claude-code-previous",
      name: "Claude Code, previous period",
      values: [150, null],
      reference: { seriesId: "claude-code" },
    },
  ]);
  expect(comparedHarnessLines(current, previous, figure, null).series).toHaveLength(1);
});

test("a harness only the compared period has gets a line now for its dashed line's color", () => {
  const errors = (start: string, byHarness: ReadonlyMap<string, ReadonlyArray<number | null>>) =>
    hourly("latency.errors", { error_count: "count" }, start, "error_count", byHarness);
  const current = errors("2026-11-05T00:00:00Z", new Map([["claude-code", [2, 3]]]));
  const previous = errors(
    "2026-11-04T00:00:00Z",
    new Map([
      ["claude-code", [1, 1]],
      ["codex", [4, 5]],
    ]),
  );

  const lines = comparedHarnessLines(
    current,
    previous,
    { value: "error_count", unit: "count" },
    "Previous period",
  );
  expect(lines.series.map(({ id, values }) => ({ id, values }))).toEqual([
    { id: "claude-code", values: [2, 3] },
    { id: "codex", values: [0, 0] },
    { id: "claude-code-previous", values: [1, 1] },
    { id: "codex-previous", values: [4, 5] },
  ]);
  expect(lines.series.find((line) => line.id === "codex-previous")?.reference).toEqual({
    seriesId: "codex",
  });

  // A percentile has no value for a harness with no calls, rather than a zero.
  const p95 = (start: string, byHarness: ReadonlyMap<string, ReadonlyArray<number | null>>) =>
    hourly("latency.request_ms", PERCENTILE_UNITS, start, "p95", byHarness);
  const percentileLines = comparedHarnessLines(
    p95("2026-11-05T00:00:00Z", new Map([["claude-code", [200, 300]]])),
    p95("2026-11-04T00:00:00Z", new Map([["codex", [400, 500]]])),
    { value: "p95", unit: "ms" },
    "Previous period",
  );
  expect(percentileLines.series.find((line) => line.id === "codex")?.values).toEqual([null, null]);
});

test("coverage names the calls a measure leaves out, and stands in for the percentiles when it covers none", () => {
  const coverage = (calls: number, timed: number, ttft: number) =>
    answer(
      "latency.coverage",
      [],
      COVERAGE_UNITS,
      calls === 0
        ? []
        : [{ dimensions: {}, values: { call_count: calls, timed_count: timed, ttft_count: ttft } }],
    );
  const range = "in the last 7 days";
  const scope = { range, harness: null };
  expect(coverageOf(coverage(1310, 1310, 1000), "request", scope)).toEqual({ status: "full" });
  expect(coverageOf(coverage(1310, 1310, 1000), "ttft", scope)).toEqual({
    status: "partial",
    message: "310 of 1,310 calls have no time to first token, as when OTel is off",
  });
  expect(coverageOf(coverage(1310, 0, 0), "request", scope)).toEqual({
    status: "none",
    message: "1,310 of 1,310 calls have no duration, as when OTel is off",
  });
  expect(coverageOf(coverage(1, 0, 0), "request", { range, harness: "antigravity" })).toEqual({
    status: "none",
    message: "1 of 1 call has no duration",
  });
  expect(coverageOf(coverage(0, 0, 0), "request", scope)).toEqual({
    status: "none",
    message: "No model calls in the last 7 days",
  });
});

test("a panel keeps its last data under a failed refresh of the coverage, rather than the stale coverage's empty state", () => {
  const range = "in the last 7 days";
  const noCalls = answer("latency.coverage", [], COVERAGE_UNITS, []);
  const coverage = coverageOf(noCalls, "request", { range, harness: null });
  const buckets = loaded(answer("latency.request_ms", ["harness"], PERCENTILE_UNITS, []));
  expect(coveredState(coverage, [buckets, loaded(noCalls)], { isPageStale: false })).toEqual({
    status: "empty",
    message: "No model calls in the last 7 days",
  });
  const failedRefresh = { ...loaded(noCalls), status: "error" } as const;
  expect(coveredState(coverage, [buckets, failedRefresh], { isPageStale: true })).toEqual({
    status: "stale",
    lastGoodTime: formatClockTime(Date.parse(START)),
  });
});

test("a harness's band takes its overall percentiles from the totals, never from its buckets", () => {
  const buckets: MetricResponseOutput = {
    ...answer("latency.request_ms", ["harness"], PERCENTILE_UNITS, []),
    bucket: { count: 1, unit: "hour", time_zone: "UTC" },
    series: [
      {
        dimensions: ["claude-code"],
        points: [
          { start: "2026-11-05T00:00:00Z", samples: 2, values: [100, 200, 300] },
          { start: "2026-11-05T01:00:00Z", samples: 0, values: [null, null, null] },
        ],
      },
      {
        dimensions: ["codex"],
        points: [
          { start: "2026-11-05T00:00:00Z", samples: 1, values: [700, 800, 900] },
          { start: "2026-11-05T01:00:00Z", samples: 1, values: [600, 650, 660] },
        ],
      },
    ],
  };
  // The totals list the harnesses in another order than the buckets do.
  const totals = answer("latency.request_ms", ["harness"], PERCENTILE_UNITS, [
    { dimensions: { harness: "codex" }, values: { p50: 640, p95: 790, p99: 880 } },
    { dimensions: { harness: "claude-code" }, values: { p50: 110, p95: 250, p99: 390 } },
  ]);
  const data = percentileData(buckets, totals);
  expect(data.times).toEqual([
    Date.parse("2026-11-05T00:00:00Z"),
    Date.parse("2026-11-05T01:00:00Z"),
  ]);
  expect(data.groups).toEqual([
    {
      id: "claude-code",
      name: "Claude Code",
      p50: [100, null],
      p95: [200, null],
      p99: [300, null],
      overall: { p50: 110, p95: 250, p99: 390 },
    },
    {
      id: "codex",
      name: "Codex",
      p50: [700, 600],
      p95: [800, 650],
      p99: [900, 660],
      overall: { p50: 640, p95: 790, p99: 880 },
    },
  ]);
  expect(percentileData(buckets, undefined).groups[0]).not.toHaveProperty("overall");
});

test("the all-calls band is one group over every call, its overall percentiles from the total", () => {
  const buckets: MetricResponseOutput = {
    ...answer("latency.request_ms", [""], PERCENTILE_UNITS, []),
    dimensions: [],
    bucket: { count: 1, unit: "hour", time_zone: "UTC" },
    series: [
      {
        dimensions: [],
        points: [
          { start: "2026-11-05T00:00:00Z", samples: 3, values: [100, 700, 900] },
          { start: "2026-11-05T01:00:00Z", samples: 0, values: [null, null, null] },
        ],
      },
    ],
  };
  const total = {
    ...answer("latency.request_ms", [], PERCENTILE_UNITS, [
      { dimensions: {}, values: { p50: 120, p95: 650, p99: 880 } },
    ]),
  };
  expect(allCallsData(buckets, total).groups).toEqual([
    {
      id: "all",
      name: "All calls",
      p50: [100, null],
      p95: [700, null],
      p99: [900, null],
      overall: { p50: 120, p95: 650, p99: 880 },
    },
  ]);
  // A range with no call answers no series, which draws an empty band.
  expect(allCallsData({ ...buckets, series: [] }, undefined)).toMatchObject({
    times: [],
    groups: [{ id: "all", p50: [], p95: [], p99: [] }],
  });
});

test("the spreads share a log scale from the tick under the fastest p50 to the one over the slowest p99", () => {
  const row = (p50: number | null, p99: number | null) => ({ p50, p95: null, p99 });
  const scale = spreadScale([row(3_200, 45_000), row(9_000, 150_000), row(null, null)]);
  expect(scale).toEqual({ firstMs: 1_000, lastMs: 600_000 });
  if (scale === null) throw new Error("cannot build the scale");
  expect(spreadTicksMs(scale)).toEqual([1_000, 10_000, 60_000, 600_000]);
  // A decade takes the same width wherever it falls.
  expect(spreadPosition(scale, 1_000)).toBe(0);
  expect(spreadPosition(scale, 600_000)).toBe(1);
  expect(spreadPosition(scale, 10_000)).toBeCloseTo(1 / Math.log10(600));
  expect(spreadPosition(scale, 100)).toBe(0);
  // One duration on a tick still spans two ticks; no percentiles, no scale.
  expect(spreadScale([row(1_000, 1_000)])).toEqual({ firstMs: 1_000, lastMs: 10_000 });
  // Past either end, the scale stops at 10 ms and 1 h.
  expect(spreadScale([row(5, 2 * 3_600_000)])).toEqual({ firstMs: 10, lastMs: 3_600_000 });
  expect(spreadScale([row(4_000_000, 5_000_000)])).toEqual({
    firstMs: 600_000,
    lastMs: 3_600_000,
  });
  expect(spreadScale([row(null, null)])).toBeNull();
});

test("a model's row joins every answer by model and harness, untimed models included", () => {
  const dimensions = ["model", "harness"];
  const opus = { model: "claude-opus-5-5", harness: "claude-code" };
  // A second model in the same harness, so a row keyed by harness alone takes the wrong values.
  const sonnet = { model: "claude-sonnet-5", harness: "claude-code" };
  const luna = { model: "gpt-5.6-luna", harness: "codex" };
  const [row, sonnetRow, untimed] = modelRows({
    coverage: answer("latency.coverage", dimensions, COVERAGE_UNITS, [
      { dimensions: opus, values: { call_count: 40 } },
      { dimensions: sonnet, values: { call_count: 25 } },
      { dimensions: luna, values: { call_count: 3 } },
    ]),
    request: answer("latency.request_ms", dimensions, PERCENTILE_UNITS, [
      { dimensions: opus, values: { p50: 4000, p95: 24_000, p99: 57_000 } },
      { dimensions: sonnet, values: { p50: 2000, p95: 9000, p99: 15_000 } },
    ]),
    previousMeasure: answer("latency.request_ms", dimensions, PERCENTILE_UNITS, [
      { dimensions: sonnet, values: { p95: 11_000 } },
      { dimensions: opus, values: { p95: 20_000 } },
    ]),
    ttft: answer("latency.ttft_ms", dimensions, PERCENTILE_UNITS, [
      { dimensions: opus, values: { p95: 2500 } },
      { dimensions: sonnet, values: { p95: 1100 } },
    ]),
    throughput: answer(
      "latency.output_tokens_per_s",
      dimensions,
      { tokens_per_s: "tokens_per_second" },
      [
        { dimensions: opus, values: { tokens_per_s: 42.3 } },
        { dimensions: sonnet, values: { tokens_per_s: 88.1 } },
      ],
    ),
    slow: answer("latency.slow_calls", dimensions, { slow_count: "count", slow_share: "ratio" }, [
      { dimensions: opus, values: { slow_count: 2, slow_share: 0.05 } },
      { dimensions: sonnet, values: { slow_count: 1, slow_share: 0.04 } },
    ]),
  });
  expect(row).toMatchObject({
    model: "claude-opus-5-5",
    harness: "claude-code",
    calls: 40,
    duration: { p50: 4000, p95: 24_000, p99: 57_000 },
    previousP95Ms: 20_000,
    ttft: { p50: null, p95: 2500, p99: null },
    tokensPerSecond: 42.3,
    slowCount: 2,
    slowShare: 5,
  });
  expect(sonnetRow).toMatchObject({
    model: "claude-sonnet-5",
    harness: "claude-code",
    calls: 25,
    duration: { p50: 2000, p95: 9000, p99: 15_000 },
    previousP95Ms: 11_000,
    ttft: { p50: null, p95: 1100, p99: null },
    tokensPerSecond: 88.1,
    slowCount: 1,
    slowShare: 4,
  });
  expect(untimed).toMatchObject({
    model: "gpt-5.6-luna",
    calls: 3,
    duration: { p50: null, p95: null, p99: null },
    previousP95Ms: null,
    slowCount: null,
  });
});

test("a harness's turns row takes its turns from the duration, and a harness with only one answer still shows", () => {
  const duration = answer("latency.turn_ms", ["harness"], PERCENTILE_UNITS, [
    { dimensions: { harness: "claude-code" }, values: { p50: 34_000, p95: 720_000 }, samples: 90 },
  ]);
  const ttft = answer("latency.turn_ttft_ms", ["harness"], PERCENTILE_UNITS, [
    { dimensions: { harness: "codex" }, values: { p50: 9800 }, samples: 12 },
  ]);
  expect(
    turnRows(duration, ttft).map((row) => [row.harness, row.turns, row.duration.p95, row.ttft.p50]),
  ).toEqual([
    ["claude-code", 90, 720_000, null],
    ["codex", 0, null, 9800],
  ]);
});

test("a failure with none in the compared period counts from 0, and none is compared with comparison off", () => {
  const dimensions = ["harness", "class", "http_status"];
  const rateLimit = { harness: "claude-code", class: "rate_limit", http_status: "429" };
  // The same class under another status, so a row keyed without the status takes the wrong count.
  const overloaded = { harness: "claude-code", class: "rate_limit", http_status: "529" };
  const codex = { harness: "codex", class: null, http_status: null };
  const current = answer("latency.errors", dimensions, { error_count: "count" }, [
    { dimensions: rateLimit, values: { error_count: 60 } },
    { dimensions: overloaded, values: { error_count: 7 } },
    { dimensions: codex, values: { error_count: 19 } },
  ]);
  const previous = answer("latency.errors", dimensions, { error_count: "count" }, [
    { dimensions: overloaded, values: { error_count: 12 } },
    { dimensions: rateLimit, values: { error_count: 40 } },
  ]);
  expect(
    errorRows(current, previous).map((row) => [
      row.errorClass,
      row.httpStatus,
      row.count,
      row.previous,
    ]),
  ).toEqual([
    ["rate_limit", "429", 60, 40],
    ["rate_limit", "529", 7, 12],
    [null, null, 19, 0],
  ]);
  expect(errorRows(current, null).map((row) => row.previous)).toEqual([null, null, null]);
  // The errors figure reads the same answers, its total and the compared one their rows added up.
  expect(
    figureOf(
      "errors",
      {
        total: loaded(current),
        previousTotal: loaded(previous),
        buckets: PENDING,
        allBuckets: PENDING,
      },
      { isCompared: true, measure: "request", range: "in the last 24 hours", comparedGap: null },
    ),
  ).toMatchObject({ status: "measured", value: 86, previous: 52 });
});

test("a harness's attempts per call keep their multiple and count the calls behind them", () => {
  const rows = attemptRows(
    answer(
      "latency.attempts_per_call",
      ["harness"],
      { attempts_per_call: "multiple", failed_attempt_count: "count" },
      [
        {
          dimensions: { harness: "claude-code" },
          values: { attempts_per_call: 1.08, failed_attempt_count: 412 },
          samples: 5150,
        },
      ],
    ),
  );
  expect(rows).toMatchObject([
    { harness: "claude-code", calls: 5150, attemptsPerCall: 1.08, failedAttempts: 412 },
  ]);
});
