import { SkeletonRows } from "#/components/ui/skeleton";
import { useListMonitors } from "@scry/api/endpoints/monitors/monitors";
import type { MetricResponseOutput, MonitorListOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import { getRouteApi } from "@tanstack/react-router";
import { useState } from "react";
import { FigureTabs } from "#/components/charts/figure-tabs";
import type { Figure } from "#/components/charts/figure-tabs";
import { NO_VALUE, countOf, formatBytes, formatValue } from "#/components/charts/format";
import type { ChartUnit } from "#/components/charts/format";
import type { TimeSeriesData } from "#/components/charts/options";
import type { ChartSeries } from "#/components/charts/series";
import type { SparkShape } from "#/components/charts/spark";
import { StackedTimeChart } from "#/components/charts/stacked-time-chart";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { Status } from "#/components/ui/status";
import type { StatusLevel } from "#/components/ui/status";
import {
  magnitudeColor,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { chartState } from "#/lib/metric-reads";
import type { MetricQuery } from "#/lib/metric-reads";
import { valuesOf } from "#/lib/metric-pages";
import { useTallestHeight } from "#/lib/use-tallest-height";
import type { MinHeightStyle } from "#/lib/use-tallest-height";
import { failureOf, panelState } from "#/lib/refresh-failure";
import { rangePhrase, useTimeWindow } from "#/lib/time-range";
import { browserTimeZone, useMetricTimeZone } from "#/lib/time-zone";
import { firingSeverity, firstAlertValue } from "./self-monitors";
import { SELF_READS, selfReadOptions } from "./self-queries";
import type { SelfRead } from "./self-queries";
import {
  PARTS,
  PART_NAMES,
  diskChart,
  diskLayers,
  latestOf,
  latestReading,
  latestReadingBucketMs,
  partChart,
  partName,
  partSeries,
  rangeTotal,
  singleChart,
  unreadParts,
} from "./self-readings";
import type { Part, PartMisses } from "./self-readings";

const pipelineRoute = getRouteApi("/settings/pipeline/");

/**
 * The collector's export queue holds 1,000 batches, the `queue_size` of the collector config
 * `scry up` writes, which no monitor carries.
 */
const QUEUE_CAPACITY_BATCHES = 1000;

/** A container's share of its memory limit from which the parts table marks it; no monitor watches it. */
const CONTAINER_MEMORY_WARNING_SHARE = 0.9;

/** The tab's figures, in the order they show. */
const FIGURE_IDS = ["cpu", "memory", "queue", "ingestLag", "disk"] as const;

type FigureId = (typeof FIGURE_IDS)[number];

/**
 * Each figure's label, unit, trend shape, chart and what a range without a reading lacks, and the
 * value name of the one series it shows, null to add every series up.
 */
const FIGURES = {
  cpu: {
    label: "CPU",
    unit: "percent",
    shape: "area",
    shownValueName: null,
    chartLabel: "CPU by part",
    yTitle: "% of a core",
    gap: "No CPU readings",
  },
  memory: {
    label: "Memory",
    unit: "bytes",
    shape: "area",
    shownValueName: null,
    chartLabel: "Memory by part",
    yTitle: "Memory",
    gap: "No memory readings",
  },
  queue: {
    label: "Collector queue",
    unit: "count",
    shape: "line",
    shownValueName: null,
    chartLabel: "Collector queue",
    yTitle: "Batches waiting",
    gap: "No readings of the collector's queue",
  },
  ingestLag: {
    label: "Ingest lag, p95",
    unit: "ms",
    shape: "line",
    shownValueName: "p95_ms",
    chartLabel: "Ingest lag",
    yTitle: "Agent to raw",
    gap: "No ingest lag readings",
  },
  disk: {
    label: "Disk",
    unit: "bytes",
    shape: "area",
    shownValueName: null,
    chartLabel: "Disk by store",
    yTitle: "On disk",
    gap: "No disk readings",
  },
} as const satisfies Record<
  FigureId,
  {
    label: string;
    unit: ChartUnit;
    shape: SparkShape;
    shownValueName: string | null;
    chartLabel: string;
    yTitle: string;
    gap: string;
  }
>;

/**
 * A line figure's chart from its read's answer; CPU reads in cores and shows as % of one, and
 * ingest lag draws its p50 and p95.
 */
function lineChart(id: Exclude<FigureId, "disk">, response: MetricResponseOutput): TimeSeriesData {
  switch (id) {
    case "cpu":
      return partChart(response, { valueName: "cores", scale: 100 });
    case "memory":
      return partChart(response, { valueName: "bytes" });
    case "queue":
      return singleChart(response, { valueName: "batches", seriesName: "Batches waiting" });
    case "ingestLag": {
      const p50 = singleChart(response, { valueName: "p50_ms", seriesName: "p50" });
      const p95 = singleChart(response, {
        valueName: FIGURES.ingestLag.shownValueName,
        seriesName: "p95",
      });
      return { ...p95, series: [...p50.series, ...p95.series] };
    }
    default: {
      const unknown: never = id;
      throw new Error(`cannot chart figure ${String(unknown)}`);
    }
  }
}

function figureSeries(id: FigureId, response: MetricResponseOutput): readonly ChartSeries[] {
  return id === "disk" ? diskChart(response).series : lineChart(id, response).series;
}

/**
 * One figure: the sum of its series' latest readings, or ingest lag's latest p95, the worst
 * report's of any stream in its bucket. CPU and memory leave out a part the server
 * couldn't read at its latest reading, and name it as a gap.
 */
function figureOf(
  id: FigureId,
  query: MetricQuery,
  { unread, range }: { unread: ReadonlyMap<string | null, string>; range: string },
): Figure {
  const { label, unit, shape, shownValueName, gap } = FIGURES[id];
  const base = { id, label, unit };
  const response = query.data?.data;
  if (response === undefined) {
    return query.status === "error"
      ? { ...base, status: "uncovered", gap: `Couldn't load ${label.toLowerCase()}` }
      : { ...base, status: "pending" };
  }
  // `singleChart` names each series by its value.
  const series = figureSeries(id, response).filter(
    (one) => shownValueName === null || one.id === shownValueName,
  );
  const isPerPart = id === "cpu" || id === "memory";
  const latest = series
    .filter((one) => !(isPerPart && unread.has(one.id)))
    .map((one) => latestOf(one.values))
    .filter((value) => value !== null);
  if (latest.length === 0) return { ...base, status: "uncovered", gap: `${gap} in the ${range}` };
  return {
    ...base,
    status: "measured",
    value: latest.reduce((sum, value) => sum + value, 0),
    previous: null,
    worse: null,
    changeForm: "absolute",
    trend: { series, colorBy: "accent", shape },
    gaps: isPerPart
      ? [...unread].map(([part, reason]) => ({ reason: `${partName(part)} not read: ${reason}` }))
      : [],
    ...(id === "queue"
      ? { note: `of ${formatValue(QUEUE_CAPACITY_BATCHES, "count")} batches` }
      : {}),
  };
}

/**
 * The selected figure's chart: a line per part; the queue against its capacity and `queueAlert`,
 * the batches its monitor first fires at, null for no line; or the stores' layers stacked.
 */
function SelfChart({
  id,
  query,
  range,
  queueAlert,
}: {
  id: FigureId;
  query: MetricQuery;
  range: string;
  queueAlert: number | null;
}) {
  const { chartLabel, unit, yTitle, gap } = FIGURES[id];
  const common = {
    label: chartLabel,
    emptyMessage: `${gap} in the ${range}`,
    unit,
    // The one measure in cobalt; a split into parts, layers or percentiles in greys.
    colorBy: id === "queue" ? "accent" : "neutral",
    yTitle,
    size: "hero",
  } as const;
  if (id === "disk") {
    return <StackedTimeChart {...common} state={chartState(query, diskChart)} shape="bars" />;
  }
  return (
    <TimeSeriesChart
      {...common}
      state={chartState(query, (response) => lineChart(id, response))}
      {...(id === "queue"
        ? {
            ...(queueAlert === null
              ? {}
              : {
                  thresholds: [
                    {
                      value: queueAlert,
                      label: `Alert at ${formatValue(queueAlert, "count")}`,
                      level: "critical",
                    },
                  ],
                }),
            yMax: QUEUE_CAPACITY_BATCHES,
          }
        : {})}
    />
  );
}

/**
 * A part's memory against its cap: ClickHouse's share of its own server cap, at the level its
 * monitor fires at, null when the monitors aren't read; a container's share of its limit; a
 * container read without a limit; or unknown, with no memory reading to judge.
 */
type PartCap =
  | { readonly against: "server-cap"; readonly share: number; readonly level: StatusLevel | null }
  | { readonly against: "limit"; readonly share: number; readonly limitBytes: number }
  | { readonly against: "no-limit" }
  | { readonly against: "unknown" };

/** Each part's latest readings and what to know about it, as one row of the parts table. */
interface PartRow {
  readonly part: Part;
  readonly cpuPercent: number | null;
  readonly memoryBytes: number | null;
  readonly cap: PartCap;
  readonly diskBytes: number | null;
  readonly notes: readonly string[];
}

/** Each read's answer; a read has none until it loads. */
type Answers = Readonly<Partial<Record<SelfRead, MetricResponseOutput>>>;

function answersOf(queries: Readonly<Record<SelfRead, MetricQuery>>): Answers {
  return Object.fromEntries(
    SELF_READS.flatMap((read) => {
      const answer = queries[read].data?.data;
      return answer === undefined ? [] : [[read, answer]];
    }),
  );
}

/** The latest reading of `part`'s value `name`; null before the read loads or with none. */
function partLatest(
  response: MetricResponseOutput | undefined,
  part: Part,
  name: string,
): number | null {
  if (response === undefined) return null;
  const series = partSeries(response, part);
  return series === undefined ? null : latestOf(valuesOf(response, series, name));
}

/**
 * `part`'s latest memory reading and the limit read in the same bucket, null there for none; null
 * before the read loads or with no reading.
 */
function latestMemory(
  response: MetricResponseOutput | undefined,
  part: Part,
): { bytes: number; limitBytes: number | null } | null {
  const series = response === undefined ? undefined : partSeries(response, part);
  if (response === undefined || series === undefined) return null;
  const readings = valuesOf(response, series, "bytes");
  const limits = valuesOf(response, series, "limit_bytes");
  // The server reads a container's memory and its limit together, so a bucket's null limit beside
  // a reading means it had none then, whatever earlier buckets read.
  for (let index = readings.length - 1; index >= 0; index -= 1) {
    const bytes = readings[index];
    if (bytes !== undefined && bytes !== null) return { bytes, limitBytes: limits[index] ?? null };
  }
  return null;
}

/** Each part the server couldn't read in the range, with when and why; none until the read loads. */
function missesOf(answers: Answers): ReadonlyMap<string | null, PartMisses> {
  return answers.unread === undefined ? new Map() : unreadParts(answers.unread);
}

/**
 * Whether the server couldn't read `part` at its latest reading: its latest unread report is in
 * the bucket of its latest CPU or memory reading or after it, or it has neither.
 */
function isUnreadNow(part: string | null, misses: PartMisses, answers: Answers): boolean {
  const readMs = [
    latestReadingBucketMs(answers.cpu, part, "cores"),
    latestReadingBucketMs(answers.memory, part, "bytes"),
  ].filter((ms) => ms !== null);
  return readMs.length === 0 || misses.latestMs >= Math.max(...readMs);
}

/** The parts the server couldn't read at their latest reading, with why; none until the reads load. */
function unreadOf(answers: Answers): ReadonlyMap<string | null, string> {
  return new Map(
    [...missesOf(answers)]
      .filter(([part, misses]) => isUnreadNow(part, misses, answers))
      .map(([part, misses]) => [part, misses.latestReason]),
  );
}

/**
 * Why a part's readings show none, or how many of the range's reports couldn't read it; null when
 * every report read it.
 */
function unreadNote(reason: string | null, misses: PartMisses | undefined): string | null {
  if (reason !== null) return `Not read: ${reason}`;
  return misses === undefined
    ? null
    : `Unread in ${countOf(misses.reports, "report")}: ${misses.latestReason}`;
}

/** What the reads say of each part beyond its resources. */
function partNotes(part: Part, answers: Answers): string[] {
  const { loops, refusals, exportFailures, disk, clickhouseParts, pool } = answers;
  switch (part) {
    case "scry": {
      const notes: string[] = [];
      if (loops !== undefined) {
        const failedCount = loops.series.filter((series) =>
          valuesOf(loops, series, "passes").some((passes) => (passes ?? 0) > 0),
        ).length;
        notes.push(
          failedCount === 0
            ? "No pipeline loop reported failing"
            : `${countOf(failedCount, "pipeline loop")} reported failing`,
        );
      }
      if (refusals !== undefined) {
        notes.push(`${countOf(rangeTotal(refusals, "records"), "record")} refused for disk space`);
      }
      return notes;
    }
    case "collector": {
      const notes: string[] = [];
      const batches = latestReading(answers.queue, "batches");
      if (batches !== null) {
        notes.push(
          `Queue ${formatValue(batches, "count")} of ${formatValue(QUEUE_CAPACITY_BATCHES, "count")} batches`,
        );
      }
      if (exportFailures !== undefined) {
        notes.push(countOf(rangeTotal(exportFailures, "records"), "export failure"));
      }
      return notes;
    }
    case "clickhouse": {
      const notes: string[] = [];
      const layers = (disk === undefined ? [] : diskLayers(disk)).flatMap(
        ({ store, layer, bytes }) =>
          store === "clickhouse" && bytes !== null
            ? [`${layer ?? "other"} ${formatBytes(bytes)}`]
            : [],
      );
      if (layers.length > 0) notes.push(`On disk: ${layers.join(", ")}`);
      const dataPartCount = latestReading(clickhouseParts, "parts");
      const mergeCount = latestReading(clickhouseParts, "merges");
      if (dataPartCount !== null && mergeCount !== null) {
        notes.push(
          `${countOf(dataPartCount, "data part")}, ${countOf(mergeCount, "merge")} running`,
        );
      }
      const patchShare = latestReading(answers.clickhousePatches, "share");
      if (patchShare !== null) {
        notes.push(`Patch parts at ${formatValue(patchShare * 100, "percent")} of their cap`);
      }
      return notes;
    }
    case "postgres": {
      const connections = latestReading(pool, "connections");
      const max = latestReading(pool, "max");
      return connections === null || max === null
        ? []
        : [`${formatValue(connections, "count")} of ${formatValue(max, "count")} pool connections`];
    }
    default: {
      const unknown: never = part;
      throw new Error(`cannot note part ${String(unknown)}`);
    }
  }
}

/**
 * A part's memory against its cap: ClickHouse's latest share of its own server cap, which comes
 * from its tables and so holds when its container can't be read, judged by `monitors` (undefined
 * while they load or when they fail); else its container's latest memory against its limit,
 * unknown when the server couldn't read it at its latest reading.
 */
function capOf(
  part: Part,
  answers: Answers,
  { unread, monitors }: { unread: string | null; monitors: MonitorListOutput | undefined },
): PartCap {
  if (part === "clickhouse") {
    const share = latestReading(answers.clickhouseMemory, "share");
    if (share === null) return { against: "unknown" };
    const level =
      monitors === undefined
        ? null
        : (firingSeverity(monitors, "clickhouseMemory", share) ?? "healthy");
    return { against: "server-cap", share, level };
  }
  const memory = latestMemory(answers.memory, part);
  if (unread !== null || memory === null) return { against: "unknown" };
  const { bytes, limitBytes } = memory;
  if (limitBytes === null) return { against: "no-limit" };
  return limitBytes === 0
    ? { against: "unknown" }
    : { against: "limit", share: bytes / limitBytes, limitBytes };
}

/**
 * The parts table's rows, one per part whether or not any read names it, with ClickHouse's memory
 * judged by `monitors`.
 */
function partRows(answers: Answers, monitors: MonitorListOutput | undefined): PartRow[] {
  const misses = missesOf(answers);
  const unread = unreadOf(answers);
  return PARTS.map((part) => {
    const reason = unread.get(part) ?? null;
    const cores = partLatest(answers.cpu, part, "cores");
    // The stores' sizes come from their own tables, so they hold when a container can't be read.
    const layerBytes = (answers.disk === undefined ? [] : diskLayers(answers.disk)).flatMap(
      ({ store, bytes }) => (store === part && bytes !== null ? [bytes] : []),
    );
    const note = unreadNote(reason, misses.get(part));
    return {
      part,
      cpuPercent: reason === null && cores !== null ? cores * 100 : null,
      memoryBytes: reason === null ? partLatest(answers.memory, part, "bytes") : null,
      cap: capOf(part, answers, { unread: reason, monitors }),
      diskBytes: layerBytes.length === 0 ? null : layerBytes.reduce((sum, bytes) => sum + bytes, 0),
      notes: [...(note === null ? [] : [note]), ...partNotes(part, answers)],
    };
  });
}

/**
 * A part's memory against its cap: ClickHouse's at the level its monitor fires at, with none
 * while the monitors aren't read, or a container's, a warning from 90% of its limit; "no cap" for
 * a container without a limit.
 */
function CapCell({ cap }: { cap: PartCap }) {
  switch (cap.against) {
    case "unknown":
      return <span className="text-muted-foreground">{NO_VALUE}</span>;
    case "no-limit":
      return <span className="text-muted-foreground">no cap</span>;
    case "server-cap": {
      const label = `${formatValue(cap.share * 100, "percent")} of its cap`;
      return cap.level === null ? <span>{label}</span> : <Status level={cap.level} label={label} />;
    }
    case "limit":
      return (
        <Status
          level={cap.share >= CONTAINER_MEMORY_WARNING_SHARE ? "warning" : "healthy"}
          label={`${formatValue(cap.share * 100, "percent")} of ${formatBytes(cap.limitBytes)}`}
        />
      );
    default: {
      const unknown: never = cap;
      throw new Error(`cannot render memory cap ${JSON.stringify(unknown)}`);
    }
  }
}

/** A part's memory level against its cap, when it needs a look: its row takes that tint. */
function capTint(cap: PartCap) {
  let level: StatusLevel | null = null;
  if (cap.against === "server-cap") level = cap.level;
  else if (cap.against === "limit" && cap.share >= CONTAINER_MEMORY_WARNING_SHARE)
    level = "warning";
  return level === "critical" || level === "warning" ? { level } : {};
}

/**
 * Each part's latest readings, its memory against its cap, and its notes. Memory, what a part's
 * cap judges, compares the parts' sizes, so its cells take a tint scaled within the column.
 */
function PartsTable({ rows }: { rows: readonly PartRow[] }) {
  const memoryMax = Math.max(0, ...rows.map((row) => row.memoryBytes ?? 0));
  return (
    <Table>
      <TableHeader>
        <TableRow>
          <TableHead>Part</TableHead>
          <TableHead variant="numeric">CPU</TableHead>
          <TableHead variant="numeric">Memory</TableHead>
          <TableHead>Against its cap</TableHead>
          <TableHead variant="numeric" className="max-sm:hidden">
            Disk
          </TableHead>
          <TableHead isFill>Notes</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {rows.map((row) => (
          <TableRow key={row.part} {...capTint(row.cap)}>
            <TableCell>{PART_NAMES[row.part]}</TableCell>
            <TableCell variant="numeric">
              {row.cpuPercent === null ? NO_VALUE : formatValue(row.cpuPercent, "percent")}
            </TableCell>
            <TableCell variant="numeric" tint={magnitudeColor(row.memoryBytes, memoryMax)}>
              {row.memoryBytes === null ? NO_VALUE : formatBytes(row.memoryBytes)}
            </TableCell>
            <TableCell>
              <CapCell cap={row.cap} />
            </TableCell>
            <TableCell variant="numeric" className="max-sm:hidden">
              {row.diskBytes === null ? NO_VALUE : formatBytes(row.diskBytes)}
            </TableCell>
            <TableCell className="min-w-56 whitespace-normal">
              {row.notes.length === 0 ? NO_VALUE : row.notes.join("; ")}
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>
  );
}

/** Each read of the tab, by read, keyed on the instant the route's loader picked. */
function useSelfQueries(): Readonly<Record<SelfRead, MetricQuery>> {
  const timeWindow = useTimeWindow();
  const timeZone = useMetricTimeZone();
  const { nowMs } = pipelineRoute.useLoaderData();
  const read = (id: SelfRead) => selfReadOptions(id, timeWindow, nowMs, timeZone);
  return {
    cpu: useQuery(read("cpu")),
    memory: useQuery(read("memory")),
    queue: useQuery(read("queue")),
    ingestLag: useQuery(read("ingestLag")),
    disk: useQuery(read("disk")),
    clickhouseMemory: useQuery(read("clickhouseMemory")),
    clickhousePatches: useQuery(read("clickhousePatches")),
    dataDisk: useQuery(read("dataDisk")),
    loops: useQuery(read("loops")),
    clickhouseParts: useQuery(read("clickhouseParts")),
    pool: useQuery(read("pool")),
    unread: useQuery(read("unread")),
    refusals: useQuery(read("refusals")),
    exportFailures: useQuery(read("exportFailures")),
  };
}

/**
 * The parts table's state: loading until every read answers, empty when the range holds no
 * reading of any part's resources; a failure names itself, or only its time when the figures
 * already name a failed refresh.
 */
function partsState(
  queries: readonly MetricQuery[],
  answers: Answers,
  { range, isPageStale }: { range: string; isPageStale: boolean },
): PanelState {
  const failure = failureOf(queries);
  if (failure !== null) return panelState(failure, { isPageStale });
  if (queries.some((query) => query.status === "pending")) return { status: "pending" };
  const hasReadings = [answers.cpu, answers.memory, answers.disk].some(
    (response) => response !== undefined && response.series.length > 0,
  );
  return hasReadings
    ? { status: "success" }
    : { status: "empty", message: `No readings of scry's parts in the ${range}` };
}

/**
 * The scry-itself tab: scry's own resource use with its history, as figure tabs over a chart with a
 * line per part, then each part's latest readings. A part the server couldn't read at its latest
 * reading shows none, with the reason, while the others show.
 */
export function SelfTab() {
  // Memory opens first: a store near its memory cap is the reading most likely to need a look.
  const [selectedId, setSelectedId] = useState<FigureId>("memory");
  const [chartRef, chartHeight] = useTallestHeight();
  const chartStyle: MinHeightStyle = { "--h": `${String(chartHeight)}px` };
  const timeWindow = useTimeWindow();
  const timeZone = useMetricTimeZone();
  const range = rangePhrase(timeWindow.range, timeZone ?? browserTimeZone());
  const queries = useSelfQueries();
  const answers = answersOf(queries);
  // The monitors judge ClickHouse's memory and draw the queue's alert; while they load or when
  // they fail, neither shows.
  const monitors = useListMonitors().data?.data;

  const unread = unreadOf(answers);
  const figures = FIGURE_IDS.map((id) => figureOf(id, queries[id], { unread, range }));
  const freeBytes = latestReading(answers.dataDisk, "free_bytes");
  // The figures name a failed refresh once for the tab; the table then only says when it's from.
  const allQueries = SELF_READS.map((read) => queries[read]);
  const refreshFailure = failureOf(allQueries.filter((query) => query.data !== undefined));

  return (
    <div className="flex flex-col section-gap">
      <FigureTabs
        label="scry itself"
        figures={figures}
        selectedId={selectedId}
        onSelect={(id) => {
          const figureId = FIGURE_IDS.find((candidate) => candidate === id);
          if (figureId !== undefined) setSelectedId(figureId);
        }}
        {...(refreshFailure !== null && refreshFailure.lastGoodTime !== null
          ? {
              error: {
                message: refreshFailure.message,
                lastGoodTime: refreshFailure.lastGoodTime,
                onRetry: refreshFailure.onRetry,
              },
            }
          : {})}
        // No figure menu: the tabs below name the figure.
        renderHeader={() => (
          <div className="flex min-h-7 flex-wrap items-center gap-x-2">
            <h2 className="section-title">scry itself</h2>
            {answers.dataDisk !== undefined && (
              <span className="text-xs text-muted-foreground">
                {freeBytes === null ? (
                  `no reading of the data disk's free space in the ${range}`
                ) : (
                  <>
                    <span className="text-fg-1 tabular-nums">{formatBytes(freeBytes)}</span> free on
                    the data disk
                  </>
                )}
              </span>
            )}
          </div>
        )}
      >
        {/* Holds the tallest chart shown, so switching figures moves nothing under it. */}
        <div ref={chartRef} className="min-h-(--h)" style={chartStyle}>
          <SelfChart
            id={selectedId}
            query={queries[selectedId]}
            range={range}
            queueAlert={monitors === undefined ? null : firstAlertValue(monitors, "queue")}
          />
        </div>
      </FigureTabs>
      <Panel
        title="Parts"
        sub="latest readings"
        body="flush"
        state={partsState(allQueries, answers, { range, isPageStale: refreshFailure !== null })}
        // The table's header and its four parts.
        skeleton={
          <>
            <div aria-hidden="true" className="head-rule h-8" />
            <SkeletonRows rows={4} />
          </>
        }
      >
        <PartsTable rows={partRows(answers, monitors)} />
      </Panel>
    </div>
  );
}
