import type { MetricResponseOutput, MetricSeriesOutput } from "@scry/api/model";
import type { MetricQueryError, MetricQueryResult } from "@scry/api/endpoints/metrics/metrics";
import type {
  ListMonitorsQueryError,
  ListMonitorsQueryResult,
} from "@scry/api/endpoints/monitors/monitors";
import type { UseQueryResult } from "@tanstack/react-query";
import { formatBytes, formatValue } from "#/components/charts/format";
import type { StackedTimeData, TimeSeriesData } from "#/components/charts/options";
import { foldedSeries } from "#/components/charts/series";
import type { ChartSeries } from "#/components/charts/series";
import { dimensionOf, valuesOf } from "#/lib/metric-pages";
import { bucketedTimes } from "#/lib/metric-reads";
import type { TabSummary } from "./pipeline-tab-bar";
import { firingSeverity } from "./self-monitors";
import type { SelfSummaryRead } from "./self-queries";

/** What a reading reads of its query. */
type ReadingQuery = Pick<UseQueryResult<MetricQueryResult, MetricQueryError>, "status" | "data">;

/** What the tab's state reads of the monitors' list. */
type MonitorsQuery = Pick<
  UseQueryResult<ListMonitorsQueryResult, ListMonitorsQueryError>,
  "status" | "data"
>;

/** The queries the tab bar's state reads: the loader's scry-itself reads, and the monitors. */
interface SelfSummaryQueries extends Readonly<Record<SelfSummaryRead, ReadingQuery>> {
  readonly monitors: MonitorsQuery;
}

/** The parts scry reads the resources of, in the order the page lists them. */
export const PARTS = ["scry", "collector", "clickhouse", "postgres"] as const;

/** One part of scry: its agent and server, which share one process, or one of its containers. */
export type Part = (typeof PARTS)[number];

/** Each part's name on the page. */
export const PART_NAMES = {
  scry: "scry (agent and server)",
  collector: "Collector",
  clickhouse: "ClickHouse",
  postgres: "Postgres",
} as const satisfies Record<Part, string>;

/** Why the server couldn't read a part, in words, by `pipeline.part_unread`'s `reason`. */
const UNREAD_REASONS: ReadonlyMap<string, string> = new Map([
  [
    "no_cgroup",
    "no cgroup v2 folder for its container (stopped, created again since scry up started, or no cgroup v2 on the host)",
  ],
  ["unreadable", "its cgroup files couldn't be read"],
  ["not_running", "scry up found no container of it when it started"],
]);

/** The last of `values` that isn't null, the latest reading; null when none is. */
export function latestOf(values: ReadonlyArray<number | null>): number | null {
  for (let index = values.length - 1; index >= 0; index -= 1) {
    const value = values[index];
    if (value !== undefined && value !== null) return value;
  }
  return null;
}

/**
 * The latest reading of `name` in a read grouped by nothing, which answers one series or none;
 * null before the read loads or with none.
 */
export function latestReading(
  response: MetricResponseOutput | undefined,
  name: string,
): number | null {
  if (response === undefined) return null;
  const [series] = response.series;
  return series === undefined ? null : latestOf(valuesOf(response, series, name));
}

/** A range total of `name` in a read grouped by nothing; 0 when nothing was counted. */
export function rangeTotal(response: MetricResponseOutput, name: string): number {
  const [series] = response.series;
  return series === undefined ? 0 : (valuesOf(response, series, name)[0] ?? 0);
}

/** `response`'s series of part `part`, if it answers one. */
export function partSeries(
  response: MetricResponseOutput,
  part: string | null,
): MetricSeriesOutput | undefined {
  return response.series.find((series) => dimensionOf(response, series, "part") === part);
}

/**
 * When the latest of `series`' chart buckets whose value `valueName` `isPresent` keeps starts, in
 * milliseconds since the epoch; null when it keeps none.
 */
function latestBucketMs(
  response: MetricResponseOutput,
  series: MetricSeriesOutput,
  { valueName, isPresent }: { valueName: string; isPresent: (value: number | null) => boolean },
): number | null {
  const values = valuesOf(response, series, valueName);
  for (let index = values.length - 1; index >= 0; index -= 1) {
    const point = series.points[index];
    if (point !== undefined && isPresent(values[index] ?? null)) return Date.parse(point.start);
  }
  return null;
}

/**
 * When the latest chart bucket with a reading of `part`'s value `valueName` starts, in
 * milliseconds since the epoch; null before the read loads or when the range has none.
 */
export function latestReadingBucketMs(
  response: MetricResponseOutput | undefined,
  part: string | null,
  valueName: string,
): number | null {
  if (response === undefined) return null;
  const series = partSeries(response, part);
  return series === undefined
    ? null
    : latestBucketMs(response, series, { valueName, isPresent: (value) => value !== null });
}

/** The part's name on the page, or the id the API sent for a part this page doesn't know. */
export function partName(part: string | null): string {
  const known = PARTS.find((candidate) => candidate === part);
  return known === undefined ? (part ?? "Unknown part") : PART_NAMES[known];
}

/** The server's reports in the range that couldn't read one part. */
export interface PartMisses {
  /** How many reports couldn't read it. */
  readonly reports: number;
  /** When the latest chart bucket with such a report starts, in milliseconds since the epoch. */
  readonly latestMs: number;
  /** Why the reports in that bucket couldn't read it, in words; several reasons join in one line. */
  readonly latestReason: string;
}

/**
 * Each part the server couldn't read in the range, with when and why, from `pipeline.part_unread`
 * over chart buckets, grouped by part and reason.
 */
export function unreadParts(response: MetricResponseOutput): Map<string | null, PartMisses> {
  const misses = new Map<string | null, { reports: number; latestMs: number; reasons: string[] }>();
  for (const series of response.series) {
    const latestMs = latestBucketMs(response, series, {
      valueName: "reports",
      isPresent: (value) => (value ?? 0) > 0,
    });
    if (latestMs === null) continue;
    const part = dimensionOf(response, series, "part");
    const reason = dimensionOf(response, series, "reason");
    const words = (reason === null ? undefined : UNREAD_REASONS.get(reason)) ?? reason ?? "unknown";
    const reports = valuesOf(response, series, "reports").reduce<number>(
      (sum, value) => sum + (value ?? 0),
      0,
    );
    const known = misses.get(part);
    if (known === undefined || latestMs > known.latestMs) {
      misses.set(part, { reports: (known?.reports ?? 0) + reports, latestMs, reasons: [words] });
    } else {
      known.reports += reports;
      if (latestMs === known.latestMs) known.reasons.push(words);
    }
  }
  return new Map(
    [...misses].map(([part, { reports, latestMs, reasons }]) => [
      part,
      { reports, latestMs, latestReason: reasons.join("; ") },
    ]),
  );
}

/** `response`'s value `valueName` per chart bucket, one line per part, each value times `scale`. */
export function partChart(
  response: MetricResponseOutput,
  { valueName, scale = 1 }: { valueName: string; scale?: number },
): TimeSeriesData {
  const series = response.series.map((one) => {
    const part = dimensionOf(response, one, "part");
    return {
      id: part ?? "",
      name: partName(part),
      values: valuesOf(response, one, valueName).map((value) =>
        value === null ? null : value * scale,
      ),
    };
  });
  // Parts keep the page's order, so each keeps its grey from range to range.
  series.sort((a, b) => partOrder(a.id) - partOrder(b.id) || a.id.localeCompare(b.id));
  return { ...bucketedTimes(response), series };
}

function partOrder(part: string): number {
  const index = PARTS.findIndex((known) => known === part);
  return index === -1 ? PARTS.length : index;
}

/** The one line of value `valueName` in a read grouped by nothing, named `seriesName`. */
export function singleChart(
  response: MetricResponseOutput,
  { valueName, seriesName }: { valueName: string; seriesName: string },
): TimeSeriesData {
  return {
    ...bucketedTimes(response),
    series: response.series.map((one) => ({
      id: valueName,
      name: seriesName,
      values: valuesOf(response, one, valueName),
    })),
  };
}

/** A store's layer's name, such as "ClickHouse raw"; Postgres has no layers. */
function layerName(store: string | null, layer: string | null): string {
  if (store === "postgres") return "Postgres";
  if (store === "clickhouse") return `ClickHouse ${layer ?? "other"}`;
  return [store, layer].filter((word) => word !== null).join(" ") || "Unknown store";
}

/**
 * The stores' bytes per chart bucket from `pipeline.store_disk`, one series per store and layer,
 * the four largest kept and the rest summed into "Other", as the neutral greys run out.
 */
export function diskChart(response: MetricResponseOutput): StackedTimeData {
  const series: ChartSeries[] = response.series.map((one) => {
    const store = dimensionOf(response, one, "store");
    const layer = dimensionOf(response, one, "layer");
    return {
      id: JSON.stringify([store, layer]),
      name: layerName(store, layer),
      values: valuesOf(response, one, "bytes"),
    };
  });
  return { ...bucketedTimes(response), series: foldedSeries(series, 4), totalSplit: null };
}

/** Each store layer's latest bytes on disk from `pipeline.store_disk`, in the answer's order. */
export function diskLayers(
  response: MetricResponseOutput,
): Array<{ store: string | null; layer: string | null; bytes: number | null }> {
  return response.series.map((series) => ({
    store: dimensionOf(response, series, "store"),
    layer: dimensionOf(response, series, "layer"),
    bytes: latestOf(valuesOf(response, series, "bytes")),
  }));
}

/**
 * The scry-itself tab's state in the bar, as the monitors over the data disk's free space,
 * ClickHouse's memory share and its patch parts' share of their cap judge their latest readings:
 * the most severe one firing, figured by its reading; else the data disk's free space, or
 * ClickHouse's memory share without it, or its patch share without either. Unknown without the
 * monitors, or with no reading.
 */
export function selfSummary({
  clickhouseMemory,
  clickhousePatches,
  dataDisk,
  monitors,
}: SelfSummaryQueries): TabSummary {
  if (
    [clickhouseMemory, clickhousePatches, dataDisk, monitors].some(
      (query) => query.status === "pending",
    )
  ) {
    return { status: "pending" };
  }
  const monitorList = monitors.data?.data;
  if (monitorList === undefined) return { status: "unknown" };
  const share = latestReading(clickhouseMemory.data?.data, "share");
  const patchShare = latestReading(clickhousePatches.data?.data, "share");
  const freeBytes = latestReading(dataDisk.data?.data, "free_bytes");
  const judged = [
    freeBytes === null
      ? null
      : {
          severity: firingSeverity(monitorList, "dataDisk", freeBytes),
          figure: `${formatBytes(freeBytes)} free`,
        },
    share === null
      ? null
      : {
          severity: firingSeverity(monitorList, "clickhouseMemory", share),
          figure: `ClickHouse ${formatValue(share * 100, "percent")}`,
        },
    patchShare === null
      ? null
      : {
          severity: firingSeverity(monitorList, "clickhousePatches", patchShare),
          figure: `Patch parts ${formatValue(patchShare * 100, "percent")}`,
        },
  ].filter((reading) => reading !== null);
  const shown =
    judged.find(({ severity }) => severity === "critical") ??
    judged.find(({ severity }) => severity === "warning") ??
    judged[0];
  return shown === undefined
    ? { status: "unknown" }
    : { status: "known", level: shown.severity ?? "healthy", figure: shown.figure };
}
