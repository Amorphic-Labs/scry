import { getMetricQueryOptions } from "@scry/api/endpoints/metrics/metrics";
import type { MetricQueryResult } from "@scry/api/endpoints/metrics/metrics";
import { metricParamsLimitMax } from "@scry/api/model";
import { bucketsOptions } from "#/lib/metric-reads";
import type { MetricOptions, ReadAt } from "#/lib/metric-reads";
import { midnightDaysFromMs, windowQueryOptions } from "#/lib/time-range";
import type { BucketSpan, TimeRange, TimeWindow } from "#/lib/time-range";
import { ACTIVITY_DAYS, ACTIVITY_METRICS, CALENDAR_WEEKS, weekdayIndex } from "./activity-data";
import type { ActivityMeasure } from "./activity-data";

/**
 * The part of `range` the last `days` calendar days in `timeZone` cover as `nowMs` sees it: from
 * the midnight that starts the first of them, the last day up to the range's end, or the whole
 * range when it starts later. A range that ends after now is read up to now.
 */
export function lastDaysRange(
  range: TimeRange,
  nowMs: number,
  { days, timeZone }: { days: number; timeZone: string },
): TimeRange {
  // The midnight that starts the first of the days up to `endMs`, which it excludes.
  const firstDayMs = (endMs: number) => midnightDaysFromMs(endMs - 1, 1 - days, timeZone);
  switch (range.kind) {
    case "relative": {
      const startMs = firstDayMs(nowMs);
      return nowMs - range.durationMs < startMs ? { kind: "since", startMs } : range;
    }
    case "since": {
      const startMs = firstDayMs(nowMs);
      return range.startMs < startMs ? { kind: "since", startMs } : range;
    }
    case "absolute": {
      const rangeEndMs = range.startMs + range.durationMs;
      // A range that starts after now keeps its end, and its read finds nothing.
      const endMs = nowMs > range.startMs ? Math.min(rangeEndMs, nowMs) : rangeEndMs;
      const startMs = Math.max(range.startMs, firstDayMs(endMs));
      return { kind: "absolute", startMs, durationMs: endMs - startMs };
    }
    default: {
      const unknown: never = range;
      throw new Error(`cannot read time range ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * The token calendar's span: `CALENDAR_WEEKS` whole weeks from Monday in `timeZone`, up to the
 * range's end, or now for a range that reaches it, whatever the range's start, so a short range
 * still shows the weeks before it.
 */
export function calendarRange(range: TimeRange, nowMs: number, timeZone: string): TimeRange {
  const endMs =
    range.kind === "absolute" ? Math.min(range.startMs + range.durationMs, nowMs) : nowMs;
  const lastDayMs = midnightDaysFromMs(endMs - 1, 0, timeZone);
  const back = weekdayIndex(lastDayMs, timeZone) + 7 * (CALENDAR_WEEKS - 1);
  const startMs = midnightDaysFromMs(endMs - 1, -back, timeZone);
  return range.kind === "absolute"
    ? { kind: "absolute", startMs, durationMs: endMs - startMs }
    : { kind: "since", startMs };
}

/**
 * `measure` per hour over the range's last `ACTIVITY_DAYS` calendar days, which Activity by hour
 * draws; until the zone loads, when the read is skipped, its key names the whole range.
 */
export function activityOptions(
  timeWindow: TimeWindow,
  at: ReadAt,
  measure: ActivityMeasure,
): MetricOptions {
  const { metricId, groupBy } = ACTIVITY_METRICS[measure];
  const range =
    at.timeZone === null
      ? timeWindow.range
      : lastDaysRange(timeWindow.range, at.nowMs, { days: ACTIVITY_DAYS, timeZone: at.timeZone });
  // Always hourly: a week of hours stays within the API's bucket limit.
  return bucketsOptions({ ...timeWindow, range }, at, metricId, {
    groupBy,
    filter: [],
    period: "current",
    bucket: { count: 1, unit: "hour" },
  });
}

/** `scry.tokens` per day and kind over the calendar's weeks (`calendarRange`). */
export function calendarOptions(timeWindow: TimeWindow, at: ReadAt): MetricOptions {
  const range =
    at.timeZone === null
      ? timeWindow.range
      : calendarRange(timeWindow.range, at.nowMs, at.timeZone);
  return bucketsOptions({ range, compare: "off" }, at, "scry.tokens", {
    groupBy: ["kind"],
    filter: [],
    period: "current",
    bucket: { count: 1, unit: "day" },
  });
}

/** Calls that came after their session's cache went cold, per chart bucket over the range. */
export function coldCallsOptions(
  timeWindow: TimeWindow,
  at: ReadAt,
  bucket: BucketSpan | null,
): MetricOptions {
  return bucketsOptions(timeWindow, at, "usage.cache_misses_after_idle", {
    groupBy: [""],
    filter: [],
    period: "current",
    // A resize can leave the prior resolution on screen until the new figures arrive.
    ...(bucket === null ? { mark: "lines" } : { bucket }),
  });
}

type MetricPageOptions = ReturnType<typeof getMetricQueryOptions<MetricQueryResult>>;

/**
 * The range's sessions by the largest share of their context window one call filled, fullest
 * first: one page of the API's largest, enough to count the sessions that came near their window.
 */
export function contextPeaksOptions(timeWindow: TimeWindow, nowMs: number): MetricPageOptions {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    getMetricQueryOptions("usage.context_window_share", {
      ...span,
      group_by: ["session_id"],
      order: "window_share",
      direction: "descending",
      limit: metricParamsLimitMax,
    }),
  );
}
