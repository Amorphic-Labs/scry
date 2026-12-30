import type {
  CalendarBucketOutput,
  MetricResponseOutput,
  MetricSeriesOutput,
} from "@scry/api/model";
import type { Figure, FigureGap } from "#/components/charts/figure-tabs";
import { NO_VALUE, formatValue } from "#/components/charts/format";
import type { ChartUnit } from "#/components/charts/format";
import type { PercentileData, PercentileGroup } from "#/components/charts/options";
import { bucketTotals } from "#/components/charts/series";
import { harnessLabel } from "#/lib/harness";
import type { Harness } from "#/lib/harness";
import { dimensionOf, seriesKey } from "#/lib/metric-pages";
import { bucketedTimes, figureTotal, harnessLines, pointValue } from "#/lib/metric-reads";
import type { FigureReads, MetricQuery } from "#/lib/metric-reads";
import { failureOf, panelState } from "#/lib/refresh-failure";
import type { QueryRead } from "#/lib/refresh-failure";
import { HOUR_MS, MINUTE_MS, bucketPhrase } from "#/lib/time-range";
import type { PanelState } from "#/components/ui/panel";
import { ERROR_DIMENSIONS, FIGURE_IDS, FIGURE_READS, MODEL_DIMENSIONS } from "./latency-queries";
import type { FigureId, LatencyReads, Measure } from "./latency-queries";

/** The percentiles every latency metric answers, as its values name them. */
export const PERCENTILES = ["p50", "p95", "p99"] as const;

interface LatencyHints {
  readonly showOtel: boolean;
  readonly showCodexAttempts: boolean;
  readonly reportsTurnEnds: boolean;
}

/** Which explanations apply when a harness lacks timings, finished turns or attempt counts. */
export const LATENCY_HINTS = {
  "claude-code": { showOtel: true, showCodexAttempts: false, reportsTurnEnds: true },
  codex: { showOtel: true, showCodexAttempts: true, reportsTurnEnds: true },
  antigravity: { showOtel: false, showCodexAttempts: false, reportsTurnEnds: false },
  "grok-build": { showOtel: false, showCodexAttempts: false, reportsTurnEnds: true },
} as const satisfies Record<Harness, LatencyHints>;

/** One of the percentiles. */
type Percentile = (typeof PERCENTILES)[number];

/** Each percentile's value, null where no record gives one. */
export type Percentiles = Readonly<Record<Percentile, number | null>>;

/** Each measure's name, as the measure token and the panel titles show it. */
export const MEASURE_NAMES = {
  request: "Duration",
  ttft: "Time to first token",
} as const satisfies Record<Measure, string>;

/**
 * How each measure's text names calls: what one without it lacks, the calls that have it as a
 * column names them, and a range where none has it.
 */
export const MEASURE_WORDS = {
  request: { lacks: "duration", covered: "Timed calls", none: "No timed calls" },
  ttft: {
    lacks: "time to first token",
    covered: "Calls with TTFT",
    none: "No calls with a time to first token",
  },
} as const satisfies Record<Measure, { lacks: string; covered: string; none: string }>;

/** `value` in `unit`, or the kit's mark for a value no record gives. */
export function formattedValue(value: number | null, unit: ChartUnit): string {
  return value === null ? NO_VALUE : formatValue(value, unit);
}

/** `series`' value `name` over the range, from a totals answer's one point. */
function totalValue(
  response: MetricResponseOutput,
  series: MetricSeriesOutput | undefined,
  name: string,
): number | null {
  return pointValue(response, series?.points[0], name);
}

function percentilesOf(
  response: MetricResponseOutput,
  series: MetricSeriesOutput | undefined,
): Percentiles {
  return {
    p50: totalValue(response, series, "p50"),
    p95: totalValue(response, series, "p95"),
    p99: totalValue(response, series, "p99"),
  };
}

/** `response`'s series by their values of `names` (`seriesKey`). */
function seriesByKey(
  response: MetricResponseOutput,
  names: readonly string[],
): Map<string, MetricSeriesOutput> {
  return new Map(response.series.map((series) => [seriesKey(response, series, names), series]));
}

/**
 * How each figure reads: the figure reads it takes and the value, its label and unit, which way is
 * worse, and what a range without a value lacks, which the figure or its empty chart says; null
 * for a percentile, whose measure's words say it (`figureGap`). `yTitle` names what its chart's
 * ticks count where the label doesn't; null where it does. `note` names the value its info tip
 * reports the share of, such as the calls left untimed; null for a figure without one.
 */
export const FIGURES = {
  p50: {
    reads: FIGURE_READS.p50,
    value: "p50",
    label: "p50",
    unit: "ms",
    worse: "up",
    gap: null,
    yTitle: null,
    note: null,
  },
  p95: {
    reads: FIGURE_READS.p95,
    value: "p95",
    label: "p95",
    unit: "ms",
    worse: "up",
    gap: null,
    yTitle: null,
    note: null,
  },
  p99: {
    reads: FIGURE_READS.p99,
    value: "p99",
    label: "p99",
    unit: "ms",
    worse: "up",
    gap: null,
    yTitle: null,
    note: null,
  },
  // A slower stream is worse; tokens are counted from the first token, so a slow start isn't in it.
  throughput: {
    reads: FIGURE_READS.throughput,
    value: "tokens_per_s",
    label: "Output speed",
    unit: "tokens-per-second",
    worse: "down",
    gap: "No streamed calls",
    // The ticks read `40/s`, so the title names the tokens.
    yTitle: "Output tokens",
    note: null,
  },
  errors: {
    reads: FIGURE_READS.errors,
    value: "error_count",
    label: "Errors",
    unit: "count",
    worse: "up",
    gap: "No failed requests",
    yTitle: null,
    note: null,
  },
  calls: {
    reads: FIGURE_READS.calls,
    value: "call_count",
    label: "Calls",
    unit: "count",
    worse: null,
    gap: "No model calls",
    yTitle: null,
    // The share of calls its percentiles leave out.
    note: "untimed_share",
  },
} as const satisfies Record<
  FigureId,
  {
    reads: keyof LatencyReads<unknown>["figures"];
    value: string;
    label: string;
    unit: ChartUnit;
    worse: "up" | "down" | null;
    gap: string | null;
    yTitle: string | null;
    note: "untimed_share" | null;
  }
>;

/** What the Calls figure's info button says its untimed share is. */
const UNTIMED_INFO = "Untimed calls have no recorded duration, so the percentiles leave them out.";

/** Figure `id`'s title over its chart, a percentile's with the `measure` it reads. */
export function figureTitle(id: FigureId, measure: Measure): string {
  const { reads, label } = FIGURES[id];
  return reads === "measure" ? `${MEASURE_NAMES[measure]} ${label}` : label;
}

/** The y title of figure `id`'s chart, a count's with the width of its `bucket`. */
export function chartYTitle(
  id: FigureId,
  measure: Measure,
  bucket: CalendarBucketOutput | null,
): string {
  const { unit, yTitle } = FIGURES[id];
  const title = yTitle ?? figureTitle(id, measure);
  return unit === "count" && bucket !== null ? `${title} ${bucketPhrase(bucket)}` : title;
}

/** What a range without figure `id`'s value lacks, in the words of the percentiles' `measure`. */
export function figureGap(id: FigureId, measure: Measure): string {
  return FIGURES[id].gap ?? MEASURE_WORDS[measure].none;
}

/** What a figure reads of its queries. */
type FigureQuery = Pick<
  MetricQuery,
  "status" | "data" | "error" | "failureReason" | "dataUpdatedAt" | "refetch"
>;

/** One of the reads the figures take. */
export type FigureRead = (typeof FIGURES)[FigureId]["reads"];

/** The one total of a figure's answer, or null when it hasn't loaded or has nothing to show. */
export function totalOf(id: FigureId, response: MetricResponseOutput | undefined): number | null {
  return figureTotal(response, FIGURES[id]);
}

/**
 * The gap of each figure read whose compared total failed its first load; none while nothing is
 * compared. Reads that failed the same way share one gap, whose retry fetches each of them.
 */
export function comparedGaps(
  figures: LatencyReads<FigureQuery>["figures"],
  { isCompared }: { isCompared: boolean },
): ReadonlyMap<FigureRead, FigureGap> {
  if (!isCompared) return new Map();
  // A failed refresh keeps its data and joins the page's one line.
  const failed = [...new Set(FIGURE_IDS.map((id) => FIGURES[id].reads))].flatMap((read) => {
    const query = figures[read].previousTotal;
    const failure = query.data === undefined ? failureOf([query]) : null;
    return failure === null
      ? []
      : [{ read, query, reason: `Couldn't load the compared period: ${failure.message}` }];
  });
  // The figures name a reason once, so its one retry has to reach every read behind it.
  return new Map(
    failed.map(({ read, reason }) => [
      read,
      {
        reason,
        onRetry: () => {
          // A failed retry shows in each query's own state.
          for (const other of failed) {
            if (other.reason === reason) void other.query.refetch();
          }
        },
      },
    ]),
  );
}

/** A figure's trend lines: the harness lines of a count, else each series' own, none until loaded. */
function trendLines(
  answer: MetricResponseOutput | undefined,
  isCount: boolean,
  name: string,
): ReadonlyArray<ReadonlyArray<number | null>> {
  // Until the zone is known an every-call read shares the unbucketed total's cache entry, which
  // has no buckets to draw.
  if (answer === undefined || answer.bucket === null) return [];
  if (isCount) return harnessLines(answer, name).series.map((line) => line.values);
  return answer.series.map((series) =>
    series.points.map((point) => pointValue(answer, point, name)),
  );
}

/** A figure's reads with the line over every call its trend draws when its harnesses don't add up. */
interface TrendReads extends FigureReads<FigureQuery> {
  readonly allBuckets: FigureQuery;
}

/**
 * One headline figure from its total, the compared period's total and its chart's answers, with
 * `comparedGap` naming a compared total that failed to load (`comparedGaps`). Its trend is its
 * whole alone, in cobalt (web/DESIGN.md "Colour"): a count's harness lines added, or a percentile's
 * or a rate's line over every call from `allBuckets`, which draws nothing until it loads.
 */
export function figureOf(
  id: FigureId,
  { total, previousTotal, buckets, allBuckets }: TrendReads,
  {
    isCompared,
    measure,
    range,
    comparedGap,
  }: { isCompared: boolean; measure: Measure; range: string; comparedGap: FigureGap | null },
): Figure {
  const { label, unit, worse, value: name, note } = FIGURES[id];
  const base = { id, label, unit };
  const response = total.data?.data;
  if (response === undefined) {
    if (total.status === "error") {
      return { ...base, status: "uncovered", gap: "Couldn't load" };
    }
    return { ...base, status: "pending" };
  }
  const value = totalOf(id, response);
  if (value === null) {
    return { ...base, status: "uncovered", gap: `${figureGap(id, measure)} ${range}` };
  }
  const untimedShare = note === null ? null : totalValue(response, response.series[0], note);
  const answer = (unit === "count" ? buckets : allBuckets).data?.data;
  const lines = trendLines(answer, unit === "count", name);
  return {
    ...base,
    status: "measured",
    value,
    previous: isCompared ? totalOf(id, previousTotal.data?.data) : null,
    worse,
    changeForm: "change",
    trend: {
      series:
        lines.length === 0
          ? []
          : [{ id: "total", values: bucketTotals(lines, lines[0]?.length ?? 0) }],
      colorBy: "accent",
      shape: unit === "count" ? "area" : "line",
    },
    gaps: comparedGap === null ? [] : [comparedGap],
    ...(untimedShare === null
      ? {}
      : // In the tip, not a note: the label row has no room for it beside the trend.
        { info: `${formatValue(untimedShare, "percent")} of calls untimed. ${UNTIMED_INFO}` }),
  };
}

/** The coverage value of each measure: the calls that have one. */
const COVERED_VALUES = {
  request: "timed_count",
  ttft: "ttft_count",
} as const satisfies Record<Measure, string>;

/** How far a measure's percentiles cover the range's calls. */
export type Coverage =
  | { readonly status: "full" }
  /** No call, or none with the measure: `message` says which, in place of the percentiles. */
  | { readonly status: "none"; readonly message: string }
  /** Some calls lack the measure: `message` names how many. */
  | { readonly status: "partial"; readonly message: string };

/** The coverage of `measure` in `latency.coverage`'s one total over the range. */
export function coverageOf(
  response: MetricResponseOutput,
  measure: Measure,
  { range, harness }: { range: string; harness: Harness | null },
): Coverage {
  const [series] = response.series;
  const calls = totalValue(response, series, "call_count") ?? 0;
  const covered = totalValue(response, series, COVERED_VALUES[measure]) ?? 0;
  if (calls === 0) return { status: "none", message: `No model calls ${range}` };
  if (covered >= calls) return { status: "full" };
  const untimed = `${formatValue(calls - covered, "count")} of ${formatValue(calls, "count")}`;
  const hint = harness === null || LATENCY_HINTS[harness].showOtel ? ", as when OTel is off" : "";
  const message = `${untimed} ${calls === 1 ? "call has" : "calls have"} no ${MEASURE_WORDS[measure].lacks}${hint}`;
  return covered === 0 ? { status: "none", message } : { status: "partial", message };
}

/**
 * A panel's state: its queries' failure, the coverage's own read among them; else empty when its
 * measure covers none of the range's calls.
 */
export function coveredState(
  coverage: Coverage | null,
  queries: readonly QueryRead[],
  { isPageStale }: { isPageStale: boolean },
): PanelState {
  const state = panelState(failureOf(queries), { isPageStale });
  if (state.status !== "success" || coverage?.status !== "none") return state;
  return { status: "empty", message: coverage.message };
}

/**
 * A percentile group's percentiles per bucket of `buckets` from its `series`, and over the whole
 * range from `overall` once it loads and holds all three.
 */
function percentileGroup(
  buckets: MetricResponseOutput,
  series: MetricSeriesOutput | undefined,
  { id, name, overall }: { id: string; name: string; overall: Percentiles | null },
): PercentileGroup {
  const values = (percentile: Percentile) =>
    (series?.points ?? []).map((point) => pointValue(buckets, point, percentile));
  return {
    id,
    name,
    p50: values("p50"),
    p95: values("p95"),
    p99: values("p99"),
    ...(overall === null || overall.p50 === null || overall.p95 === null || overall.p99 === null
      ? {}
      : { overall: { p50: overall.p50, p95: overall.p95, p99: overall.p99 } }),
  };
}

/**
 * A bucketed percentile answer as the kit's percentile chart takes it, one group per harness, each
 * with its percentiles over the whole range from `totals`, the same metric by harness with no
 * bucket, once it loads.
 */
export function percentileData(
  buckets: MetricResponseOutput,
  totals: MetricResponseOutput | undefined,
): PercentileData {
  const overallByKey = totals === undefined ? null : seriesByKey(totals, ["harness"]);
  return {
    ...bucketedTimes(buckets),
    groups: buckets.series.map((series) => {
      const harness = dimensionOf(buckets, series, "harness");
      return percentileGroup(buckets, series, {
        id: harness ?? "",
        name: harnessLabel(harness),
        overall:
          totals === undefined || overallByKey === null
            ? null
            : percentilesOf(totals, overallByKey.get(seriesKey(buckets, series, ["harness"]))),
      });
    }),
  };
}

/**
 * A bucketed percentile answer over every call as the kit's percentile chart takes it: one group,
 * "All calls", with its percentiles over the whole range from `total`, the same metric with no
 * bucket, once it loads.
 */
export function allCallsData(
  buckets: MetricResponseOutput,
  total: MetricResponseOutput | undefined,
): PercentileData {
  return {
    ...bucketedTimes(buckets),
    groups: [
      percentileGroup(buckets, buckets.series[0], {
        id: "all",
        name: "All calls",
        overall: total === undefined ? null : percentilesOf(total, total.series[0]),
      }),
    ],
  };
}

/** A harness's percentiles over the range, and how many records they're over. */
export interface HarnessRow {
  readonly id: string;
  readonly harness: string | null;
  readonly samples: number;
  readonly percentiles: Percentiles;
  readonly previousP95Ms: number | null;
}

/** Each harness's p95 comes from the full period, never an average of bucket percentiles. */
export function harnessRows(
  totals: MetricResponseOutput,
  previous: MetricResponseOutput | undefined,
): HarnessRow[] {
  const before = previous === undefined ? null : seriesByKey(previous, ["harness"]);
  return totals.series.map((series) => {
    const id = seriesKey(totals, series, ["harness"]);
    return {
      id,
      harness: dimensionOf(totals, series, "harness"),
      samples: series.points[0]?.samples ?? 0,
      percentiles: percentilesOf(totals, series),
      previousP95Ms: previous === undefined ? null : totalValue(previous, before?.get(id), "p95"),
    };
  });
}

/** One model in one harness over the range. */
export interface ModelRow {
  readonly id: string;
  readonly model: string | null;
  readonly harness: string | null;
  /** Every call, timed or not. */
  readonly calls: number;
  readonly duration: Percentiles;
  /** The selected measure's p95 in the compared period, or null without a baseline. */
  readonly previousP95Ms: number | null;
  readonly ttft: Percentiles;
  readonly tokensPerSecond: number | null;
  /** Calls above their model's 7-day p95, the slow tag, and their share of the timed calls. */
  readonly slowCount: number | null;
  readonly slowShare: number | null;
}

/** The model table's answers, each by model and harness; `previousMeasure` null with nothing compared. */
export interface ModelAnswers {
  readonly request: MetricResponseOutput;
  readonly previousMeasure: MetricResponseOutput | null;
  readonly ttft: MetricResponseOutput;
  readonly throughput: MetricResponseOutput;
  readonly coverage: MetricResponseOutput;
  readonly slow: MetricResponseOutput;
}

/** One row per model and harness with a call in the range, each value from its own answer. */
export function modelRows(answers: ModelAnswers): ModelRow[] {
  const request = seriesByKey(answers.request, MODEL_DIMENSIONS);
  const ttft = seriesByKey(answers.ttft, MODEL_DIMENSIONS);
  const throughput = seriesByKey(answers.throughput, MODEL_DIMENSIONS);
  const slow = seriesByKey(answers.slow, MODEL_DIMENSIONS);
  const previousMeasure =
    answers.previousMeasure === null
      ? null
      : seriesByKey(answers.previousMeasure, MODEL_DIMENSIONS);
  // Coverage counts every call, so its series name every model the others can.
  return answers.coverage.series.map((series) => {
    const id = seriesKey(answers.coverage, series, MODEL_DIMENSIONS);
    return {
      id,
      model: dimensionOf(answers.coverage, series, "model"),
      harness: dimensionOf(answers.coverage, series, "harness"),
      calls: totalValue(answers.coverage, series, "call_count") ?? 0,
      duration: percentilesOf(answers.request, request.get(id)),
      previousP95Ms:
        answers.previousMeasure === null
          ? null
          : totalValue(answers.previousMeasure, previousMeasure?.get(id), "p95"),
      ttft: percentilesOf(answers.ttft, ttft.get(id)),
      tokensPerSecond: totalValue(answers.throughput, throughput.get(id), "tokens_per_s"),
      slowCount: totalValue(answers.slow, slow.get(id), "slow_count"),
      slowShare: totalValue(answers.slow, slow.get(id), "slow_share"),
    };
  });
}

/** The durations a spread's scale can end or tick at: 10 ms, 100 ms, 1 s, 10 s, 1 m, 10 m, 1 h. */
const SPREAD_TICKS_MS = [10, 100, 1_000, 10_000, MINUTE_MS, 10 * MINUTE_MS, HOUR_MS] as const;

/** A log scale of durations that a panel's spreads share, from one tick to a later one. */
export interface SpreadScale {
  readonly firstMs: number;
  readonly lastMs: number;
}

/**
 * The scale that holds every spread's p50 to p99: from the tick at or under the fastest p50 to the
 * tick at or over the slowest p99, within 10 ms to 1 h; null when no spread has its percentiles.
 */
export function spreadScale(spreads: readonly Percentiles[]): SpreadScale | null {
  const p50s = spreads.flatMap(({ p50 }) => (p50 === null ? [] : [p50]));
  const p99s = spreads.flatMap(({ p99 }) => (p99 === null ? [] : [p99]));
  if (p50s.length === 0 || p99s.length === 0) return null;
  const fastest = Math.min(...p50s);
  const slowest = Math.max(...p99s);
  // The first end stays under the last tick, 1 h, so the last end is a later tick.
  const firstMs = Math.max(
    SPREAD_TICKS_MS[0],
    ...SPREAD_TICKS_MS.filter((tick) => tick <= fastest && tick < HOUR_MS),
  );
  const lastMs = Math.min(
    HOUR_MS,
    ...SPREAD_TICKS_MS.filter((tick) => tick >= slowest && tick > firstMs),
  );
  return { firstMs, lastMs };
}

/** `scale`'s ticks, from its first to its last, both included. */
export function spreadTicksMs(scale: SpreadScale): number[] {
  return SPREAD_TICKS_MS.filter((tick) => tick >= scale.firstMs && tick <= scale.lastMs);
}

/** Where `ms` falls on `scale`'s log axis, from 0 at its first tick to 1 at its last. */
export function spreadPosition(scale: SpreadScale, ms: number): number {
  const position = Math.log(ms / scale.firstMs) / Math.log(scale.lastMs / scale.firstMs);
  return Math.min(1, Math.max(0, position));
}

/** A harness's turns: their duration's percentiles and their time to first token's. */
export interface TurnRow {
  readonly id: string;
  readonly harness: string | null;
  /** Turns with an end, which the duration's percentiles are over. */
  readonly turns: number;
  readonly duration: Percentiles;
  readonly ttft: Percentiles;
}

/** One row per harness with a turn in either answer. A null TTFT answer means the source has no such measure. */
export function turnRows(
  duration: MetricResponseOutput,
  ttft: MetricResponseOutput | null,
): TurnRow[] {
  const durations = seriesByKey(duration, ["harness"]);
  const ttfts = ttft === null ? null : seriesByKey(ttft, ["harness"]);
  const keys = new Map(
    (ttft === null ? [duration] : [duration, ttft]).flatMap((answer) =>
      answer.series.map((series) => [
        seriesKey(answer, series, ["harness"]),
        dimensionOf(answer, series, "harness"),
      ]),
    ),
  );
  return [...keys].map(([id, harness]) => ({
    id,
    harness,
    turns: durations.get(id)?.points[0]?.samples ?? 0,
    duration: percentilesOf(duration, durations.get(id)),
    ttft: ttft === null ? { p50: null, p95: null, p99: null } : percentilesOf(ttft, ttfts?.get(id)),
  }));
}

/** Failed requests of one harness, class and HTTP status. */
export interface ErrorRow {
  readonly id: string;
  readonly harness: string | null;
  /** Null where the harness recorded none, as Codex's failures don't. */
  readonly errorClass: string | null;
  readonly httpStatus: string | null;
  readonly count: number;
  /** The compared period's count, 0 when it had none; null with nothing compared. */
  readonly previous: number | null;
}

/** One row per harness, class and status that failed in the range. */
export function errorRows(
  current: MetricResponseOutput,
  previous: MetricResponseOutput | null,
): ErrorRow[] {
  const previousByKey = previous === null ? null : seriesByKey(previous, ERROR_DIMENSIONS);
  return current.series.map((series) => {
    const id = seriesKey(current, series, ERROR_DIMENSIONS);
    return {
      id,
      harness: dimensionOf(current, series, "harness"),
      errorClass: dimensionOf(current, series, "class"),
      httpStatus: dimensionOf(current, series, "http_status"),
      count: totalValue(current, series, "error_count") ?? 0,
      previous:
        previous === null
          ? null
          : (totalValue(previous, previousByKey?.get(id), "error_count") ?? 0),
    };
  });
}

/** A harness's tries per call: Claude Code's retried requests; Codex records none. */
export interface AttemptRow {
  readonly id: string;
  readonly harness: string | null;
  /** Calls that name their own attempt, which the values are over. */
  readonly calls: number;
  readonly attemptsPerCall: number | null;
  readonly failedAttempts: number | null;
}

/** One row per harness of `latency.attempts_per_call`'s totals by harness. */
export function attemptRows(attempts: MetricResponseOutput): AttemptRow[] {
  return attempts.series.map((series) => ({
    id: seriesKey(attempts, series, ["harness"]),
    harness: dimensionOf(attempts, series, "harness"),
    calls: series.points[0]?.samples ?? 0,
    attemptsPerCall: totalValue(attempts, series, "attempts_per_call"),
    failedAttempts: totalValue(attempts, series, "failed_attempt_count"),
  }));
}
