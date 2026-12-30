import { keepPreviousData, noop, skipToken, useQuery } from "@tanstack/react-query";
import type { QueryClient, UseQueryResult } from "@tanstack/react-query";
import type { MetricQueryError, MetricQueryResult } from "@scry/api/endpoints/metrics/metrics";
import type { MetricPointOutput, MetricResponseOutput, MetricValueOutput } from "@scry/api/model";
import type { Figure } from "#/components/charts/figure-tabs";
import type { ChartUnit } from "#/components/charts/format";
import type { BucketedTimes, TimeSeriesData } from "#/components/charts/options";
import { sumOf } from "#/components/charts/series";
import type { ChartState } from "#/components/charts/series";
import { harnessLabel } from "./harness";
import { dimensionOf, metricPagesQueryOptions, valuesOf } from "./metric-pages";
import { NO_VALUE } from "#/components/charts/format";
import { kitValue } from "./metric-units";
import { failureOf } from "./refresh-failure";
import { windowQueryOptions } from "./time-range";
import type { ApiSpan, BucketSpan, ChartMark, TimeWindow, WindowPeriod } from "./time-range";

/** The options of one metric read. */
export type MetricOptions = ReturnType<typeof metricPagesQueryOptions>;

/** One metric read's query, as `useQuery` returns it. */
export type MetricQuery = UseQueryResult<MetricQueryResult, MetricQueryError>;

/**
 * `options`' read over the range, keeping the last range's data while a new one loads; `enabled`
 * decides whether it fetches, and a read without it always does.
 */
export function useMetricRead(
  options: MetricOptions,
  { enabled }: { enabled?: boolean } = {},
): MetricQuery {
  return useQuery({
    ...options,
    placeholderData: keepPreviousData,
    ...(enabled === undefined ? {} : { enabled }),
  });
}

/** When a page reads: the instant its chart bucket is picked at, and the zone its buckets are cut in. */
export interface ReadAt {
  readonly nowMs: number;
  /** Null until the install's zones load (`useMetricTimeZone`). */
  readonly timeZone: string | null;
}

/** `options`, skipped while `timeZone` is null: a bucketed read waits for the zone. */
export function inZone(options: MetricOptions, timeZone: string | null): MetricOptions {
  return timeZone === null ? { ...options, queryFn: skipToken } : options;
}

/**
 * The read `optionsFor` builds over the window's `period`. A compared period is shifted on the clock
 * of the zone the charts are cut in (`windowQueryOptions`), so it waits for the zone too.
 */
export function periodOptions(
  timeWindow: TimeWindow,
  { nowMs, timeZone }: ReadAt,
  optionsFor: (span: ApiSpan, bucket: string) => MetricOptions,
  period: WindowPeriod,
  { mark = "bars" }: { mark?: ChartMark } = {},
): MetricOptions {
  const options = windowQueryOptions(timeWindow, nowMs, optionsFor, {
    period,
    mark,
    ...(timeZone === null ? {} : { timeZone }),
  });
  return period === "previous" ? inZone(options, timeZone) : options;
}

/**
 * `metricId` per bucket over the window's `period`, one series per combination of `groupBy` (one
 * for every record with `[""]`), keeping the records `filter` names; skipped until the zone the
 * buckets are cut in is known. The buckets are `bucket`, or the window's chart bucket when absent;
 * the key names whichever it reads.
 */
export function bucketsOptions(
  timeWindow: TimeWindow,
  { nowMs, timeZone }: ReadAt,
  metricId: string,
  {
    groupBy,
    filter,
    period,
    bucket,
    limit,
    mark = "bars",
  }: {
    groupBy: readonly string[];
    filter: readonly string[];
    period: WindowPeriod;
    bucket?: BucketSpan;
    /** Series per page. Each page repeats the aggregation over the whole time range. */
    limit?: number;
    /** What the read's chart draws (`ChartMark`), which sets its bucket when `bucket` is absent. */
    mark?: ChartMark;
  },
): MetricOptions {
  return inZone(
    windowQueryOptions(
      timeWindow,
      nowMs,
      (span, param) =>
        metricPagesQueryOptions(metricId, {
          ...span,
          group_by: [...groupBy],
          filter: [...filter],
          bucket: param,
          ...(limit === undefined ? {} : { limit }),
          ...(timeZone === null ? {} : { time_zone: timeZone }),
        }),
      { period, bucket, mark, ...(timeZone === null ? {} : { timeZone }) },
    ),
    timeZone,
  );
}

/** A figure's reads: its total over the range and the compared period, and its chart per harness. */
export interface FigureReads<TRead> {
  readonly total: TRead;
  readonly previousTotal: TRead;
  readonly buckets: TRead;
}

/**
 * Starts each of `reads` without awaiting it, so a route's fetches start on hover or navigation
 * (web/STYLE.md Router 7). A read already cached or in flight isn't fetched again.
 */
export function prefetchReads(queryClient: QueryClient, reads: readonly MetricOptions[]): void {
  for (const options of reads) {
    // A skipped query has nothing to fetch, and fetching it would fail.
    if (options.queryFn === skipToken) continue;
    // A failure shows in the page's own query; the prefetch only starts the fetch.
    void queryClient.query({ ...options, staleTime: "static" }).catch(noop);
  }
}

/**
 * `point`'s value `name` in `response`, scaled by `kitValue`; null when the point has none. A
 * response without the value breaks the metric's contract.
 */
export function pointValue(
  response: MetricResponseOutput,
  point: MetricPointOutput | undefined,
  name: string,
): number | null {
  const index = response.values.findIndex((value) => value.name === name);
  const value = response.values[index];
  if (value === undefined) {
    throw new Error(`cannot read value ${name} of metric ${response.metric}`);
  }
  const raw = point?.values[index] ?? null;
  return raw === null ? null : kitValue(raw, value.unit);
}

/** Whether the metric of `response` sums `name`, so its groups add up to the ungrouped total. */
function isAdditive(response: MetricResponseOutput, name: string): boolean {
  return response.values.some((value) => value.name === name && value.is_additive);
}

/**
 * `name` added up over every series of a totals answer, scaled by `kitValue`; null when
 * the answer has no series. Throws for a value its metric doesn't sum, such as a rate, percentile
 * or distinct count, whose groups don't add up.
 */
export function summedValue(response: MetricResponseOutput, name: string): number | null {
  if (!isAdditive(response, name)) {
    throw new Error(`cannot add up value ${name} of metric ${response.metric}`);
  }
  if (response.series.length === 0) return null;
  return response.series.reduce(
    (sum, series) => sum + (pointValue(response, series.points[0], name) ?? 0),
    0,
  );
}

/**
 * A figure's one total `value` in `unit`, or null when it hasn't loaded or the range has nothing to
 * take a rate or percentile over. A value its metric sums adds up the answer's series, so a figure
 * can read a table's grouped answer; any other value reads the answer's one series. A range with
 * no records answers no series, which a count reads as 0.
 */
export function figureTotal(
  response: MetricResponseOutput | undefined,
  { value, unit }: { value: string; unit: ChartUnit },
): number | null {
  if (response === undefined) return null;
  if (response.series.length === 0) return unit === "count" ? 0 : null;
  if (isAdditive(response, value)) return summedValue(response, value);
  return pointValue(response, response.series[0]?.points[0], value);
}

/** One series of a metric's answer. */
export type MetricSeries = MetricResponseOutput["series"][number];

/** `response`'s one value, for a metric that computes exactly one, as every usage metric does. */
export function metricValue(response: MetricResponseOutput): MetricValueOutput {
  const [value] = response.values;
  if (value === undefined) {
    throw new Error(`cannot read the value of metric ${response.metric}`);
  }
  return value;
}

/** `point`'s first value, unscaled; null for a ratio's bucket with no samples. */
export function firstPointValue(
  response: MetricResponseOutput,
  point: MetricPointOutput,
): number | null {
  const [value] = point.values;
  if (value === undefined) {
    throw new Error(`cannot read a point of metric ${response.metric}`);
  }
  return value;
}

/** `value` in the unit the kit formats `response`'s unit in. */
export function displayValue(response: MetricResponseOutput, value: number): number {
  return kitValue(value, metricValue(response).unit);
}

/** The sum of every point of `seriesList`, in display units. */
export function seriesTotal(
  response: MetricResponseOutput,
  seriesList: readonly MetricSeries[],
): number {
  return displayValue(
    response,
    sumOf(
      seriesList.flatMap((series) =>
        series.points.map((point) => firstPointValue(response, point)),
      ),
    ),
  );
}

/**
 * The sum of every point of `response`, in display units: a sum metric's total, or a distinct
 * count's or rate's one value when the answer holds one series, as a headline that keeps no
 * dimension does.
 */
export function metricTotal(response: MetricResponseOutput): number {
  return seriesTotal(response, response.series);
}

/** A chart's bucket width as its panel's sub line names it: "4-hour buckets". */
export function bucketsPhrase(response: MetricResponseOutput): string | undefined {
  const { bucket } = response;
  return bucket === null ? undefined : `${String(bucket.count)}-${bucket.unit} buckets`;
}

/**
 * Each bucket's start in `response`, in epoch milliseconds, as its points name them, with the span
 * and zone that cut them; no times when no series answers. An answer with no buckets breaks the
 * query that asked for them.
 */
export function bucketedTimes(response: MetricResponseOutput): BucketedTimes {
  const { bucket } = response;
  if (bucket === null) {
    throw new Error(`cannot chart metric ${response.metric} without buckets`);
  }
  // The API fills every bucket of the range, so each series has the same points.
  const times = (response.series[0]?.points ?? []).map((point) => Date.parse(point.start));
  return { times, bucket };
}

/** The metric's answer as lines, one per group, in the chart kit's unit. */
export function groupLines(
  response: MetricResponseOutput,
  valueName: string,
  toChart: (value: number) => number,
): TimeSeriesData {
  return {
    ...bucketedTimes(response),
    series: response.series.map((series) => ({
      id: JSON.stringify(series.dimensions),
      name:
        series.dimensions.length === 0
          ? "All"
          : series.dimensions.map((value) => value ?? NO_VALUE).join(", "),
      values: valuesOf(response, series, valueName).map((value) =>
        value === null ? null : toChart(value),
      ),
    })),
  };
}

/** `name` per chart bucket, one line per harness. */
export function harnessLines(response: MetricResponseOutput, name: string): TimeSeriesData {
  if (response.bucket === null) {
    throw new Error(`cannot chart metric ${response.metric} without buckets`);
  }
  // The API fills every bucket of the range, so each series has the same points.
  const times = (response.series[0]?.points ?? []).map((point) => Date.parse(point.start));
  return {
    times,
    bucket: response.bucket,
    series: response.series.map((series) => {
      const harness = dimensionOf(response, series, "harness");
      return {
        id: harness ?? "",
        name: harnessLabel(harness),
        values: series.points.map((point) => pointValue(response, point, name)),
      };
    }),
  };
}

/** Each harness's current line and its compared period, dashed in the same color. */
export function comparedHarnessLines(
  current: MetricResponseOutput,
  previous: MetricResponseOutput | undefined,
  { value, unit }: { value: string; unit: ChartUnit },
  comparedName: string | null,
): TimeSeriesData {
  const lines = harnessLines(current, value);
  if (comparedName === null || previous === undefined || current.series.length === 0) return lines;
  const previousLines = harnessLines(previous, value).series;
  // A dashed line takes its color from its harness's line, so each needs one.
  const currentIds = new Set(lines.series.map((line) => line.id));
  const missing = unit === "count" ? 0 : null;
  const addedLines = previousLines
    .filter((line) => !currentIds.has(line.id))
    .map((line) => ({ id: line.id, name: line.name, values: lines.times.map(() => missing) }));
  const dashedLines = previousLines.map((line) => ({
    id: `${line.id}-previous`,
    name: `${line.name}, ${comparedName.toLowerCase()}`,
    // The compared period's buckets line up with the range's, one for one.
    values: lines.times.map((_, index) => line.values[index] ?? null),
    reference: { seriesId: line.id },
  }));
  return { ...lines, series: [...lines.series, ...addedLines, ...dashedLines] };
}

/**
 * A chart's state: its last good answer drawn by `draw`, or its first load's failure saying what it
 * couldn't load, as a panel's error does.
 */
export function chartState<TData>(
  query: MetricQuery,
  draw: (response: MetricResponseOutput) => TData,
): ChartState<TData> {
  const response = query.data?.data;
  if (response !== undefined) return { status: "success", data: draw(response) };
  const failure = failureOf([query]);
  if (failure === null) return { status: "pending" };
  return {
    status: "error",
    message: failure.message,
    detail: failure.detail,
    onRetry: failure.onRetry,
  };
}

/** `figures` with `failure` as a gap of the figure `id`, whose chart lacks its compared period. */
export function withComparedGap(
  figures: readonly Figure[],
  id: string,
  failure: { message: string; onRetry: () => void } | null,
): Figure[] {
  if (failure === null) return [...figures];
  return figures.map((figure) =>
    figure.id === id && figure.status === "measured"
      ? {
          ...figure,
          gaps: [
            ...figure.gaps,
            {
              reason: `The compared period's chart couldn't load (${failure.message}), so the chart draws this period alone.`,
              onRetry: failure.onRetry,
            },
          ],
        }
      : figure,
  );
}
