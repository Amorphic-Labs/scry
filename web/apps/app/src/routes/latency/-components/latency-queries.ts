import { metricParamsLimitMax } from "@scry/api/model";
import type { QueryClient } from "@tanstack/react-query";
import { isBelow } from "#/lib/breakpoints";
import { metricPagesQueryOptions } from "#/lib/metric-pages";
import { bucketsOptions, periodOptions, prefetchReads } from "#/lib/metric-reads";
import type { FigureReads, MetricOptions, ReadAt } from "#/lib/metric-reads";
import { LAST_HOUR, windowQueryOptions } from "#/lib/time-range";
import type { TimeWindow, WindowPeriod } from "#/lib/time-range";
import { z } from "zod";
import { HARNESSES } from "#/lib/harness";
import type { Harness } from "#/lib/harness";

/** What a model call's percentiles measure: the whole request, or its time to first token. */
export const MEASURES = ["request", "ttft"] as const;

/** One of the measures the page's percentiles read. */
export type Measure = (typeof MEASURES)[number];

/** The metric of each measure, whose values are its p50, p95 and p99. */
const MEASURE_METRIC_IDS = {
  request: "latency.request_ms",
  ttft: "latency.ttft_ms",
} as const satisfies Record<Measure, string>;

/** The metrics of the figures besides the measure's percentiles. */
const FIGURE_METRIC_IDS = {
  throughput: "latency.output_tokens_per_s",
  errors: "latency.errors",
  calls: "latency.coverage",
} as const;

/**
 * Which chart the percentiles panel draws: every call's percentiles as one band, or each harness's
 * p50 and p95.
 */
export const PERCENTILE_VIEWS = ["all", "harness"] as const;

/** One of the percentiles panel's charts. */
export type PercentileView = (typeof PERCENTILE_VIEWS)[number];

/** The chart the percentiles panel opens on, whose read the route's loader starts. */
export const OPENING_PERCENTILE_VIEW = "all" satisfies PercentileView;

/** The page's headline figures, in the order they show. */
export const FIGURE_IDS = ["p50", "p95", "p99", "throughput", "errors", "calls"] as const;

/** One of the page's headline figures. */
export type FigureId = (typeof FIGURE_IDS)[number];

/**
 * The page's URL search: the measure its percentiles read, the harness, and the picked figure and
 * percentile view, which are left out while they are the opening ones.
 */
export const latencySearchSchema = z.object({
  measure: z.enum(MEASURES).default("request").catch("request"),
  harness: z.enum(HARNESSES).optional().catch(undefined),
  figure: z.enum(FIGURE_IDS).optional().catch(undefined),
  view: z.enum(PERCENTILE_VIEWS).optional().catch(undefined),
});

/** A chart's read over the range per harness. */
const BY_HARNESS = { groupBy: ["harness"], filter: [], period: "current" } as const;

/** The dimensions a model's row is one combination of. */
export const MODEL_DIMENSIONS = ["model", "harness"] as const;

/** The dimensions a failure's row is one combination of. */
export const ERROR_DIMENSIONS = ["harness", "class", "http_status"] as const;

/**
 * `metricId` over the window's `period`, one total per combination of `groupBy`, or one for every
 * call with `[""]`. Up to 1,000 combinations come in one page, so a large table reads in one query
 * rather than one per 100.
 */
function totalOptions(
  timeWindow: TimeWindow,
  at: ReadAt,
  metricId: string,
  groupBy: readonly string[],
  period: WindowPeriod,
  filter: readonly string[],
): MetricOptions {
  return periodOptions(
    timeWindow,
    at,
    (span) =>
      metricPagesQueryOptions(metricId, {
        ...span,
        group_by: [...groupBy],
        filter: [...filter],
        limit: metricParamsLimitMax,
      }),
    period,
  );
}

/**
 * A figure's reads, with its chart over the compared period, which the hero draws dashed, and its
 * line over every call in each period, the whole of a figure whose harnesses don't add up.
 */
export interface ComparedFigureReads<TRead> extends FigureReads<TRead> {
  readonly previousBuckets: TRead;
  readonly allBuckets: TRead;
  readonly previousAllBuckets: TRead;
}

/** Each read of the Latency page, named for what it answers. */
export interface LatencyReads<TRead> {
  /** The measure's figure answers p50, p95 and p99 at once; the others one figure each. */
  readonly figures: Readonly<
    Record<"measure" | keyof typeof FIGURE_METRIC_IDS, ComparedFigureReads<TRead>>
  >;
  /** The measure's percentiles per harness over the range. */
  readonly harnesses: TRead;
  /** The baseline for the p95 change beside each harness. */
  readonly previousHarnesses: TRead;
  readonly models: {
    readonly request: TRead;
    readonly previousMeasure: TRead;
    readonly ttft: TRead;
    readonly throughput: TRead;
    readonly coverage: TRead;
    readonly slow: TRead;
  };
  readonly turns: { readonly buckets: TRead; readonly duration: TRead; readonly ttft: TRead };
  /** The errors' chart and table are the errors figure's; its totals are by class and status. */
  readonly errors: { readonly attempts: TRead };
}

/**
 * Every query the Latency page reads over `timeWindow` with its percentiles of `measure`, of which
 * its loader starts the first screen's (`firstScreenReads`). A compared period's query is skipped
 * (`skipToken`) while nothing is compared, and a bucketed or compared one until the zone is known.
 */
export function latencyPageOptions(
  timeWindow: TimeWindow,
  measure: Measure,
  at: ReadAt,
  { harness }: { harness?: Harness | undefined } = {},
): LatencyReads<MetricOptions> {
  const filter = harness === undefined ? [] : [`harness:${harness}`];
  const byHarness = { ...BY_HARNESS, filter };
  const total = (metricId: string, groupBy: readonly string[], period: WindowPeriod = "current") =>
    totalOptions(timeWindow, at, metricId, groupBy, period, filter);
  // The hero and the sparklines draw lines; Errors keeps bar buckets, which its panel's bars share.
  const figure = (
    metricId: string,
    {
      groupBy = [""],
      mark = "lines",
    }: { groupBy?: readonly string[]; mark?: "bars" | "lines" } = {},
  ): ComparedFigureReads<MetricOptions> => ({
    total: total(metricId, groupBy),
    previousTotal: total(metricId, groupBy, "previous"),
    buckets: bucketsOptions(timeWindow, at, metricId, { ...byHarness, mark }),
    previousBuckets: bucketsOptions(timeWindow, at, metricId, {
      ...byHarness,
      period: "previous",
      mark,
    }),
    allBuckets: bucketsOptions(timeWindow, at, metricId, {
      groupBy: [""],
      filter,
      period: "current",
      mark,
    }),
    previousAllBuckets: bucketsOptions(timeWindow, at, metricId, {
      groupBy: [""],
      filter,
      period: "previous",
      mark,
    }),
  });
  return {
    figures: {
      measure: figure(MEASURE_METRIC_IDS[measure]),
      throughput: figure(FIGURE_METRIC_IDS.throughput),
      // The failures' table, whose counts add up to the figure's.
      errors: figure(FIGURE_METRIC_IDS.errors, { groupBy: ERROR_DIMENSIONS, mark: "bars" }),
      calls: figure(FIGURE_METRIC_IDS.calls),
    },
    harnesses: total(MEASURE_METRIC_IDS[measure], ["harness"]),
    previousHarnesses: total(MEASURE_METRIC_IDS[measure], ["harness"], "previous"),
    models: {
      request: total(MEASURE_METRIC_IDS.request, MODEL_DIMENSIONS),
      previousMeasure: total(MEASURE_METRIC_IDS[measure], MODEL_DIMENSIONS, "previous"),
      ttft: total(MEASURE_METRIC_IDS.ttft, MODEL_DIMENSIONS),
      throughput: total(FIGURE_METRIC_IDS.throughput, MODEL_DIMENSIONS),
      coverage: total(FIGURE_METRIC_IDS.calls, MODEL_DIMENSIONS),
      slow: total("latency.slow_calls", MODEL_DIMENSIONS),
    },
    turns: {
      buckets: bucketsOptions(timeWindow, at, "latency.turn_ms", { ...byHarness, mark: "lines" }),
      duration: total("latency.turn_ms", ["harness"]),
      ttft: total("latency.turn_ttft_ms", ["harness"]),
    },
    errors: { attempts: total("latency.attempts_per_call", ["harness"]) },
  };
}

/** The page bar's context: the measure and the calls over the last hour. */
export interface LiveReads<TRead> {
  readonly measure: TRead;
  readonly calls: TRead;
}

/** The reads of the page bar's context (`LiveReads`) at `nowMs`, of `harness`'s calls when set. */
export function liveOptions(
  measure: Measure,
  nowMs: number,
  { harness }: { harness?: Harness | undefined } = {},
): LiveReads<MetricOptions> {
  const filter = harness === undefined ? [] : [`harness:${harness}`];
  const lastHour = (metricId: string) =>
    windowQueryOptions(LAST_HOUR, nowMs, (span) =>
      metricPagesQueryOptions(metricId, { ...span, filter }),
    );
  return {
    measure: lastHour(MEASURE_METRIC_IDS[measure]),
    calls: lastHour(FIGURE_METRIC_IDS.calls),
  };
}

/** The figure reads each of the page's headline figures takes. */
export const FIGURE_READS = {
  p50: "measure",
  p95: "measure",
  p99: "measure",
  throughput: "throughput",
  errors: "errors",
  calls: "calls",
} as const satisfies Record<FigureId, keyof LatencyReads<unknown>["figures"]>;

/** The figure selected when the URL names none. */
export const OPENING_FIGURE_ID = "p50" satisfies FigureId;

/** Each of `reads`' queries, in one list. */
export function readList<TRead>(reads: LatencyReads<TRead>): TRead[] {
  return [
    ...Object.values(reads.figures).flatMap(
      ({ total, previousTotal, buckets, previousBuckets, allBuckets, previousAllBuckets }) => [
        total,
        previousTotal,
        buckets,
        previousBuckets,
        allBuckets,
        previousAllBuckets,
      ],
    ),
    reads.harnesses,
    reads.previousHarnesses,
    ...Object.values(reads.models),
    ...Object.values(reads.turns),
    ...Object.values(reads.errors),
  ];
}

/** Calls and errors add up across harnesses. Percentiles and output speed need their own totals. */
export function addsUp(read: (typeof FIGURE_READS)[FigureId]): boolean {
  return read === "calls" || read === "errors";
}

interface FirstScreen {
  harness?: Harness | undefined;
  figure?: FigureId | undefined;
  isPreload?: boolean;
}

/**
 * Grok Build starts with turn durations and both periods' call coverage. Other harnesses
 * preload the selected chart on hover and add the tiles and percentile panel on navigation.
 */
export function firstScreenReads<TRead>(
  reads: LatencyReads<TRead>,
  { harness, figure = OPENING_FIGURE_ID, isPreload = false }: FirstScreen = {},
): TRead[] {
  if (harness === "grok-build") {
    return [
      reads.figures.calls.total,
      reads.figures.errors.total,
      reads.figures.calls.previousTotal,
      reads.figures.errors.previousTotal,
      reads.turns.duration,
      reads.turns.buckets,
    ];
  }
  const key = FIGURE_READS[figure];
  const selected = reads.figures[key];
  // A percentile's comparison is across all calls. The key lists harnesses for this period only.
  const opening = addsUp(key)
    ? [selected.buckets, selected.previousBuckets, selected.total, selected.previousTotal]
    : [
        selected.allBuckets,
        selected.previousAllBuckets,
        selected.total,
        selected.previousTotal,
        selected.buckets,
      ];
  if (isPreload) return opening;
  return [
    ...opening,
    ...Object.values(reads.figures).flatMap((other) => {
      if (other === selected) return [];
      // The other tiles need just the line their sparkline draws.
      const trend =
        other === reads.figures.measure || other === reads.figures.throughput
          ? other.allBuckets
          : other.buckets;
      return [other.total, other.previousTotal, trend];
    }),
    reads.harnesses,
    ...(isBelow("lg") ? [] : [reads.previousHarnesses]),
  ];
}

/**
 * Starts the first screen's reads on hover or navigation (web/STYLE.md Router 7), skipping
 * cached and in-flight queries. Grok Build opens the call charts when either period has
 * requests or the coverage read fails.
 */
export function prefetchLatency(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  measure: Measure,
  at: ReadAt,
  screen: FirstScreen = {},
): void {
  const reads = latencyPageOptions(timeWindow, measure, at, screen);
  prefetchReads(queryClient, firstScreenReads(reads, screen));
}
