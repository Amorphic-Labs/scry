import { metricParamsLimitMax } from "@scry/api/model";
import { getListMonitorsQueryOptions } from "@scry/api/endpoints/monitors/monitors";
import { getLagQueryOptions, getReplaysQueryOptions } from "@scry/api/endpoints/pipeline/pipeline";
import type { ReplaysParams } from "@scry/api/model";
import { noop, skipToken } from "@tanstack/react-query";
import type { QueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { metricPagesQueryOptions } from "#/lib/metric-pages";
import { DAY_MS, windowQueryOptions } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";

type MetricOptions = ReturnType<typeof metricPagesQueryOptions>;

/** The Pipeline health page's tabs, in the order the tab bar shows them. */
export const PIPELINE_TABS = ["sources", "records", "replays", "self"] as const;

/** One of the Pipeline health page's tabs. */
export type PipelineTab = (typeof PIPELINE_TABS)[number];

/**
 * The page's URL search: the open tab, absent until the reader picks one, when the page opens the
 * first tab with a problem; and the stream whose panel the Sources tab has open, absent for none.
 * A malformed one is dropped.
 */
export const pipelineSearchSchema = z.object({
  tab: z.enum(PIPELINE_TABS).optional().catch(undefined),
  source: z.string().optional().catch(undefined),
});

/** The replay runs the Replays tab lists: the newest 20, ended or not. */
export const REPLAYS_PARAMS = { limit: 20 } as const satisfies ReplaysParams;

/** The dimensions the records table groups `pipeline.record_outcomes` by. */
const OUTCOME_GROUP_BY = [
  "harness",
  "stream",
  "harness_version",
  "record_kind",
  "outcome",
] as const;

/** The dimensions the records over time group `pipeline.record_outcomes` by. */
const OUTCOME_HISTORY_GROUP_BY = ["harness", "stream", "harness_version", "outcome"] as const;

/** The dimensions the calls without an OTel facet are grouped by. */
const CALL_GROUP_BY = ["harness", "harness_version"] as const;

/**
 * Every record's outcome per chart bucket over the window's range, per harness, stream and harness
 * version, cut in `timeZone` and skipped while it is undefined, until the install's zones load.
 */
export function outcomeHistoryOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  timeZone: string | undefined,
): MetricOptions {
  const options = windowQueryOptions(timeWindow, nowMs, (span, bucket) =>
    metricPagesQueryOptions("pipeline.record_outcomes", {
      ...span,
      group_by: [...OUTCOME_HISTORY_GROUP_BY],
      bucket,
      time_zone: timeZone,
    }),
  );
  return timeZone === undefined ? { ...options, queryFn: skipToken } : options;
}

/** How many days the Sources tab judges each source over. */
export const SOURCES_RANGE_DAYS = 7;

/**
 * The window the Sources tab judges each source over: the last 7 days. It keeps the page's
 * comparison, which a read of the current period ignores, so under the default range it shares the
 * Records chart's read.
 */
export function sourcesWindow(timeWindow: TimeWindow): TimeWindow {
  return {
    range: { kind: "relative", durationMs: SOURCES_RANGE_DAYS * DAY_MS },
    compare: timeWindow.compare,
  };
}

/** Every record's outcome over the window's range, per record kind. */
export function recordOutcomesOptions(timeWindow: TimeWindow, nowMs: number): MetricOptions {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    metricPagesQueryOptions("pipeline.record_outcomes", {
      ...span,
      group_by: [...OUTCOME_GROUP_BY],
      // A page of the default 100 groups runs the query once per page, one after another.
      limit: metricParamsLimitMax,
    }),
  );
}

/**
 * The selected stream's kind/version/outcome/skip totals over the Sources seven-day window.
 * A null stream disables the read.
 */
export function sourceOutcomesOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  stream: string | null,
): MetricOptions {
  const options = windowQueryOptions(sourcesWindow(timeWindow), nowMs, (span) =>
    metricPagesQueryOptions("pipeline.record_outcomes", {
      ...span,
      group_by: [...OUTCOME_GROUP_BY, "skip_rule"],
      filter: stream === null ? [] : [`stream:${stream}`],
      limit: metricParamsLimitMax,
    }),
  );
  return stream === null ? { ...options, queryFn: skipToken } : options;
}

/** The forks with no original over the window's range, per harness. */
export function orphanForksOptions(timeWindow: TimeWindow, nowMs: number): MetricOptions {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    metricPagesQueryOptions("pipeline.orphan_forks", span),
  );
}

/** The calls no OTel record reached over the window's range, per harness and version. */
export function callsWithoutOtelFacetOptions(timeWindow: TimeWindow, nowMs: number): MetricOptions {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    metricPagesQueryOptions("pipeline.calls_without_otel_facet", {
      ...span,
      group_by: [...CALL_GROUP_BY],
    }),
  );
}

/** The rows with no current link to a parent row over the window's range, per link kind. */
export function unlinkedRowsOptions(timeWindow: TimeWindow, nowMs: number): MetricOptions {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    metricPagesQueryOptions("pipeline.unlinked_rows", span),
  );
}

/**
 * Starts every query the Pipeline health page reads over `timeWindow` at `nowMs`, without
 * awaiting them, so the fetches start on hover or navigation (web/STYLE.md Router 7).
 */
export function prefetchPipelineHealth(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  nowMs: number,
): void {
  const options = [
    recordOutcomesOptions(timeWindow, nowMs),
    orphanForksOptions(timeWindow, nowMs),
    callsWithoutOtelFacetOptions(timeWindow, nowMs),
    unlinkedRowsOptions(timeWindow, nowMs),
  ];
  // A failure shows in the page's own query; the prefetch only starts the fetch.
  for (const option of options) {
    void queryClient.query({ ...option, staleTime: "static" }).catch(noop);
  }
  void queryClient.query({ ...getLagQueryOptions(), staleTime: "static" }).catch(noop);
  void queryClient
    .query({ ...getReplaysQueryOptions(REPLAYS_PARAMS), staleTime: "static" })
    .catch(noop);
  void queryClient.query({ ...getListMonitorsQueryOptions(), staleTime: "static" }).catch(noop);
}

/**
 * Starts the records over time that the Records chart and the Sources tab read, cut in `timeZone`,
 * without awaiting them (web/STYLE.md Router 7).
 */
export function prefetchOutcomeHistory(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  nowMs: number,
  timeZone: string,
): void {
  for (const window of [timeWindow, sourcesWindow(timeWindow)]) {
    // A failure shows in the page's own query; the prefetch only starts the fetch.
    void queryClient
      .query({ ...outcomeHistoryOptions(window, nowMs, timeZone), staleTime: "static" })
      .catch(noop);
  }
}
