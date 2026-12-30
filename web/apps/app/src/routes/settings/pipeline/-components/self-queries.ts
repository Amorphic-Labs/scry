import { noop, skipToken } from "@tanstack/react-query";
import type { QueryClient } from "@tanstack/react-query";
import { metricPagesQueryOptions } from "#/lib/metric-pages";
import { windowQueryOptions } from "#/lib/time-range";
import type { ChartMark, TimeWindow } from "#/lib/time-range";

type MetricOptions = ReturnType<typeof metricPagesQueryOptions>;

/**
 * The scry-itself tab's reads, which it starts when it mounts; the loader starts only those the
 * tab bar's state needs (`SELF_SUMMARY_READS`).
 */
export const SELF_READS = [
  "cpu",
  "memory",
  "queue",
  "ingestLag",
  "disk",
  "clickhouseMemory",
  "clickhousePatches",
  "dataDisk",
  "loops",
  "clickhouseParts",
  "pool",
  "unread",
  "refusals",
  "exportFailures",
] as const;

/** One of the scry-itself tab's reads. */
export type SelfRead = (typeof SELF_READS)[number];

/**
 * Each read's metric and the dimensions it keeps, `[""]` for one series over all; a read over chart
 * buckets gives each figure its history and latest reading, the others one total over the range.
 */
export const SELF_METRICS = {
  cpu: { metricId: "pipeline.part_cpu", groupBy: ["part"], isBucketed: true, mark: "lines" },
  memory: { metricId: "pipeline.part_memory", groupBy: ["part"], isBucketed: true, mark: "lines" },
  queue: {
    metricId: "pipeline.collector_queue_size",
    groupBy: [""],
    isBucketed: true,
    mark: "lines",
  },
  // Grouped by nothing, a bucket holds the worst report of any stream and table.
  ingestLag: { metricId: "pipeline.ingest_lag", groupBy: [""], isBucketed: true, mark: "lines" },
  disk: { metricId: "pipeline.store_disk", groupBy: ["store", "layer"], isBucketed: true },
  clickhouseMemory: {
    metricId: "pipeline.clickhouse_memory_share",
    groupBy: [""],
    isBucketed: true,
  },
  clickhousePatches: {
    metricId: "pipeline.clickhouse_patch_share",
    groupBy: [""],
    isBucketed: true,
  },
  dataDisk: { metricId: "pipeline.data_disk_free_bytes", groupBy: [""], isBucketed: true },
  loops: { metricId: "pipeline.loop_failures", groupBy: ["loop"], isBucketed: true },
  clickhouseParts: { metricId: "pipeline.clickhouse_parts", groupBy: [""], isBucketed: true },
  pool: { metricId: "pipeline.postgres_pool", groupBy: [""], isBucketed: true },
  unread: { metricId: "pipeline.part_unread", groupBy: ["part", "reason"], isBucketed: true },
  refusals: { metricId: "pipeline.agent_refusals", groupBy: [""], isBucketed: false },
  exportFailures: {
    metricId: "pipeline.collector_export_failures",
    groupBy: [""],
    isBucketed: false,
  },
} as const satisfies Record<
  SelfRead,
  {
    metricId: string;
    groupBy: readonly string[];
    isBucketed: boolean;
    /** What its chart and sparkline draw, which sets the bucket; bars when absent. */
    mark?: ChartMark;
  }
>;

/**
 * The query options of `read` over the window's range, picked at `nowMs`; a read over chart buckets
 * is cut in `timeZone` and skipped while it is undefined, until the install's zones load.
 */
export function selfReadOptions(
  read: SelfRead,
  timeWindow: TimeWindow,
  nowMs: number,
  timeZone: string | undefined,
): MetricOptions {
  const metric: {
    metricId: string;
    groupBy: readonly string[];
    isBucketed: boolean;
    mark?: ChartMark;
  } = SELF_METRICS[read];
  const { metricId, groupBy, isBucketed, mark = "bars" } = metric;
  if (!isBucketed) {
    return windowQueryOptions(timeWindow, nowMs, (span) =>
      metricPagesQueryOptions(metricId, { ...span, group_by: [...groupBy] }),
    );
  }
  const options = windowQueryOptions(
    timeWindow,
    nowMs,
    (span, bucket) =>
      metricPagesQueryOptions(metricId, {
        ...span,
        group_by: [...groupBy],
        bucket,
        time_zone: timeZone,
      }),
    { mark },
  );
  return timeZone === undefined ? { ...options, queryFn: skipToken } : options;
}

/** The scry-itself tab's reads that the tab bar's state needs, whichever tab is open. */
const SELF_SUMMARY_READS = [
  "clickhouseMemory",
  "clickhousePatches",
  "dataDisk",
] as const satisfies SelfRead[];

/** One of the reads the tab bar's state needs, which `selfSummary` takes. */
export type SelfSummaryRead = (typeof SELF_SUMMARY_READS)[number];

/**
 * Starts the scry-itself tab's reads that the tab bar's state needs over `timeWindow` at `nowMs`,
 * cut in `timeZone`, without awaiting them (web/STYLE.md Router 7). The tab's other reads start
 * when it opens.
 */
export function prefetchSelfSummary(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  nowMs: number,
  timeZone: string,
): void {
  for (const read of SELF_SUMMARY_READS) {
    // A failure shows in the tab's own query; the prefetch only starts the fetch.
    void queryClient
      .query({ ...selfReadOptions(read, timeWindow, nowMs, timeZone), staleTime: "static" })
      .catch(noop);
  }
}
