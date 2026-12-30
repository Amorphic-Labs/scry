import type { MetricResponseOutput } from "@scry/api/model";
import type { Figure } from "#/components/charts/figure-tabs";
import { formatDuration } from "#/components/charts/format";
import type { ChartUnit } from "#/components/charts/format";
import type { PercentileData, TimeSeriesData } from "#/components/charts/options";
import { bucketTotals } from "#/components/charts/series";
import { bucketedTimes, figureTotal, harnessLines, pointValue } from "#/lib/metric-reads";
import type { FigureReads, MetricQuery } from "#/lib/metric-reads";
import { FIGURE_VALUES } from "./tool-queries";
import type { FigureId } from "./tool-queries";

/** What a figure reads of its queries. */
type FigureQuery = Pick<MetricQuery, "status" | "data">;

/**
 * How each figure reads: its label, unit, which way is worse, the chart's title, and what a range
 * without a value lacks, which the figure or its empty chart says.
 */
export const FIGURES = {
  calls: {
    label: "Tool calls",
    unit: "count",
    worse: null,
    title: "Calls",
    gap: "No calls in this range",
  },
  failures: {
    label: "Failure rate",
    unit: "percent",
    worse: "up",
    title: "Failure rate",
    gap: "No call with a known outcome in this range",
  },
  p95: {
    label: "p95 duration",
    unit: "ms",
    worse: "up",
    title: "Duration",
    gap: "No finished calls in this range",
  },
  waits: {
    label: "Permission waits",
    unit: "count",
    worse: "up",
    title: "Waits",
    gap: "No permission waits in this range",
  },
  context: {
    label: "Context tokens",
    unit: "count",
    worse: null,
    title: "Context tokens",
    gap: "No measured tool results in this range",
  },
} as const satisfies Record<
  FigureId,
  { label: string; unit: ChartUnit; worse: "up" | null; title: string; gap: string }
>;

/** What a figure's info button explains; null for a figure whose label says it all. */
export const FIGURE_INFO = {
  calls: null,
  failures: null,
  p95: "A call's duration runs to its end, so it includes any wait for a permission decision.",
  waits: "The total time calls waited for a permission decision.",
  context: null,
} as const satisfies Record<FigureId, string | null>;

/**
 * Whether a figure of `unit` is additive, a count or an amount of money: its change reads as a
 * percent and its trend as an area, where a rate's or percentile's reads as a difference and a
 * line.
 */
export function isAdditiveUnit(unit: ChartUnit): boolean {
  return unit === "count" || unit === "usd";
}

/** The one total of a figure's answer, or null when it hasn't loaded or has nothing to show. */
function totalOf(id: FigureId, response: MetricResponseOutput | undefined): number | null {
  return figureTotal(response, { value: FIGURE_VALUES[id].value, unit: FIGURES[id].unit });
}

/**
 * A figure's trend lines: a count's harness lines, as `harnessLinesOf` reads them, else each
 * series' own, none until loaded.
 */
export function trendLines(
  answer: MetricResponseOutput | undefined,
  isAdditive: boolean,
  name: string,
  harnessLinesOf: (response: MetricResponseOutput, name: string) => TimeSeriesData = harnessLines,
): ReadonlyArray<ReadonlyArray<number | null>> {
  // Until the zone is known an every-call read shares the unbucketed total's cache entry, which
  // has no buckets to draw.
  if (answer === undefined || answer.bucket === null) return [];
  if (isAdditive) return harnessLinesOf(answer, name).series.map((line) => line.values);
  return answer.series.map((series) =>
    series.points.map((point) => pointValue(answer, point, name)),
  );
}

/** The tip sentence of a figure that sums permission waits: `waitMs` is the total time waited. */
export function waitsTip(waitMs: number): string {
  return `Calls waited ${formatDuration(waitMs)} in all for a permission decision.`;
}

/** A trend's one series, the buckets of `lines` added up; none until there are lines. */
export function totalTrend(
  lines: ReadonlyArray<ReadonlyArray<number | null>>,
): Array<{ id: string; values: Array<number | null> }> {
  return lines.length === 0
    ? []
    : [{ id: "total", values: bucketTotals(lines, lines[0]?.length ?? 0) }];
}

/**
 * One headline figure from its total, the compared period's total and its chart's answer. Its trend
 * is its whole alone, in cobalt (web/DESIGN.md "Colour"): a count's harness lines added, or a rate's
 * or percentile's line over every call from `whole` (every call's buckets), none until it loads.
 */
export function figureOf(
  id: FigureId,
  { total, previousTotal, buckets }: FigureReads<FigureQuery>,
  {
    isCompared,
    waitMs,
    whole,
  }: { isCompared: boolean; waitMs: number | null; whole: FigureQuery | undefined },
): Figure {
  const { label, unit, worse, gap } = FIGURES[id];
  const base = { id, label, unit };
  const response = total.data?.data;
  if (response === undefined) {
    return total.status === "error"
      ? { ...base, status: "uncovered", gap: "Couldn't load" }
      : { ...base, status: "pending" };
  }
  const value = totalOf(id, response);
  if (value === null) return { ...base, status: "uncovered", gap };
  const answer = (isAdditiveUnit(unit) ? buckets : whole)?.data?.data;
  const { value: name } = FIGURE_VALUES[id];
  const lines = trendLines(answer, isAdditiveUnit(unit), name);
  // The label row has no room for a note beside the trend, so a figure's note opens its tip.
  const waitsInfo = waitMs === null ? null : waitsTip(waitMs);
  const info = id === "waits" ? waitsInfo : FIGURE_INFO[id];
  return {
    ...base,
    status: "measured",
    value,
    previous: isCompared ? totalOf(id, previousTotal.data?.data) : null,
    worse,
    // A rate's or percentile's percent change means nothing; a count's reads as one.
    changeForm: isAdditiveUnit(unit) ? "percent" : "absolute",
    trend: {
      series: totalTrend(lines),
      colorBy: "accent",
      shape: isAdditiveUnit(unit) ? "area" : "line",
    },
    gaps: [],
    ...(info === null ? {} : { info }),
  };
}

/** The duration percentiles the p95 figure charts, as `tools.calls` names them. */
const DURATION_VALUES = {
  p50: "duration_ms_p50",
  p95: "duration_ms_p95",
  p99: "duration_ms_p99",
} as const;

/**
 * Every call's duration p50, p95 and p99 per bucket from `buckets`, read with no group, with the
 * range's own from `total` in the legend once it loads.
 */
export function durationPercentiles(
  buckets: MetricResponseOutput,
  total: MetricResponseOutput | undefined,
): PercentileData {
  const points = buckets.series[0]?.points ?? [];
  const values = (name: string) => points.map((point) => pointValue(buckets, point, name));
  const overall = (name: string) =>
    total === undefined ? null : pointValue(total, total.series[0]?.points[0], name);
  const p50 = overall(DURATION_VALUES.p50);
  const p95 = overall(DURATION_VALUES.p95);
  const p99 = overall(DURATION_VALUES.p99);
  return {
    ...bucketedTimes(buckets),
    groups: [
      {
        id: "all",
        name: "All calls",
        p50: values(DURATION_VALUES.p50),
        p95: values(DURATION_VALUES.p95),
        p99: values(DURATION_VALUES.p99),
        ...(p50 === null || p95 === null || p99 === null ? {} : { overall: { p50, p95, p99 } }),
      },
    ],
  };
}
