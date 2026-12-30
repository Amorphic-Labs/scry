import type { useListMetrics } from "@scry/api/endpoints/metrics/metrics";
import type { MonitorOutput, MonitorRunOutput } from "@scry/api/model";
import type { Figure } from "#/components/charts/figure-tabs";
import { formatBytes, formatCount } from "#/components/charts/format";
import type { ChartUnit } from "#/components/charts/format";
import type { TimeSeriesData } from "#/components/charts/options";
import { presentValues } from "#/components/charts/series";
import { sparkBars, sparkLine } from "#/components/charts/spark-labels";
import type { MetricQuery } from "#/lib/metric-reads";
import { DAY_MS } from "#/lib/time-range";
import { figureLabel, isLowerWorse, matchBars, runChart, runValue } from "./overview-data";
import type { OverviewFigure } from "./overview-data";

/** What the figures' headlines and trends read of the page, which they share with its chart. */
export interface FigureReads {
  monitor: MonitorOutput;
  /** The runs inside the selected span, newest first. */
  shownRuns: readonly MonitorRunOutput[];
  isMatch: boolean;
  /** Whether the monitor reads a registry metric the chart can draw. */
  isMetric: boolean;
  runs: { readonly status: "pending" | "error" | "success" };
  registry: ReturnType<typeof useListMetrics>;
  metricRead: MetricQuery;
  /** The metric's buckets; null until they load or while the monitor names no value. */
  metricData: TimeSeriesData | null;
  valueName: string | null;
  chartUnit: ChartUnit;
  /** A run or metric value in the unit the chart draws. */
  toChart: (value: number) => number;
  rangeStartMs: number;
  nowMs: number;
  spanDays: number;
}

/** The unit a figure's chart and headline read in, given the unit a monitor's value reads in. */
export function figureUnit(figure: OverviewFigure, valueUnit: ChartUnit): ChartUnit {
  switch (figure) {
    case "duration":
      return "ms";
    case "value":
      return valueUnit;
    case "groups":
    case "rows":
      return "count";
    default: {
      const unknown: never = figure;
      throw new Error(`cannot choose figure unit ${String(unknown)}`);
    }
  }
}

/** The headline tile of `id`, which describes the same observations as its chart. */
export function overviewFigure(id: OverviewFigure, reads: FigureReads): Figure {
  const label = figureLabel(id, reads.monitor.condition.kind);
  return id === "value" && reads.isMetric
    ? metricFigure(id, label, reads)
    : runFigure(id, label, reads);
}

/** The value figure of a monitor over a registry metric, read from the metric's own buckets. */
function metricFigure(id: OverviewFigure, label: string, reads: FigureReads): Figure {
  const { monitor, registry, metricRead, metricData, valueName, chartUnit, spanDays } = reads;
  switch (registry.status) {
    case "pending":
      return { id, label, unit: chartUnit, status: "pending" };
    case "error":
      if (registry.data === undefined)
        return {
          id,
          label,
          unit: chartUnit,
          status: "uncovered",
          gap: "Couldn't read the metric registry.",
        };
      break;
    case "success":
      break;
    default: {
      const unknown: never = registry;
      throw new Error(`cannot choose metric figure state ${String(unknown)}`);
    }
  }
  if (valueName !== null && metricRead.status === "pending") {
    return { id, label, unit: chartUnit, status: "pending" };
  }
  const lastValues =
    metricData?.series.flatMap((series) => {
      const last = presentValues(series.values).at(-1);
      return last === undefined ? [] : [last];
    }) ?? [];
  if (lastValues.length === 0 || metricData === null) {
    return {
      id,
      label,
      unit: chartUnit,
      status: "uncovered",
      gap: valueName === null ? "Metric value unavailable" : "No metric values in this range",
    };
  }
  const isLower = isLowerWorse(monitor.condition);
  return {
    id,
    label,
    unit: chartUnit,
    status: "measured",
    value: isLower ? Math.min(...lastValues) : Math.max(...lastValues),
    previous: null,
    worse: null,
    changeForm: "absolute",
    gaps: [],
    note:
      lastValues.length > 1
        ? `${isLower ? "lowest" : "highest"} of ${formatCount(lastValues.length)}`
        : "now",
    trend: {
      colorBy: "accent",
      shape: "line",
      ...sparkLine(metricData.series, metricData.times, {
        unit: chartUnit,
        spanMs: spanDays * DAY_MS,
      }),
    },
  };
}

/** The figure of `id` read from the runs: a headline over their reported values and a trend. */
function runFigure(id: OverviewFigure, label: string, reads: FigureReads): Figure {
  const { monitor, shownRuns, isMatch, runs, chartUnit, toChart } = reads;
  const { rangeStartMs, nowMs, spanDays } = reads;
  if (runs.status === "pending") return { id, label, unit: "count", status: "pending" };
  const headline = runHeadline(id, { isMatch, shownRuns, monitor });
  if (headline === undefined || shownRuns.length === 0) {
    return {
      id,
      label,
      unit: "count",
      status: "uncovered",
      gap: id === "value" && !isMatch ? "No crossing value returned" : "No reported run value",
    };
  }
  const matchTrend =
    id === "value" && isMatch
      ? matchBars(shownRuns, { startMs: rangeStartMs, endMs: nowMs })
      : null;
  // A run value is in the metric's own unit until it reaches the chart's, as the headline does.
  const isScaled = id === "value" && !isMatch;
  const figureChartUnit = figureUnit(id, isMatch ? "count" : chartUnit);
  const runLine = runChart(shownRuns, monitor, id);
  const runSeries = runLine.series.map((one) => ({
    id: one.id,
    values: one.values.map((point) => (point === null || !isScaled ? point : toChart(point))),
  }));
  return {
    id,
    label,
    status: "measured",
    value: isScaled ? toChart(headline) : headline,
    unit: figureChartUnit,
    previous: null,
    worse: null,
    changeForm: "absolute",
    gaps: [],
    note: runFigureNote(id, { isMatch, shownRuns, spanLabel: spanDays === 1 ? "24 h" : "7 days" }),
    // Match bars read each 6-hour stretch's key observations on hover, and a line each point.
    trend:
      matchTrend === null
        ? {
            colorBy: "accent",
            shape: "line",
            ...sparkLine(runSeries, runLine.times, {
              unit: figureChartUnit,
              spanMs: spanDays * DAY_MS,
            }),
          }
        : {
            colorBy: "accent",
            shape: "bars",
            ...sparkBars(matchTrend.series, matchTrend.times, {
              noun: "key observations",
              spanMs: spanDays * DAY_MS,
            }),
          },
  };
}

/**
 * A run figure's headline: a match monitor's matches summed over its ok runs, the middle run
 * duration, else the newest run's reported value; undefined when no run reported it.
 */
function runHeadline(
  id: OverviewFigure,
  {
    isMatch,
    shownRuns,
    monitor,
  }: { isMatch: boolean; shownRuns: readonly MonitorRunOutput[]; monitor: MonitorOutput },
): number | undefined {
  if (id === "value" && isMatch) {
    return shownRuns
      .filter((run) => run.status.kind === "ok")
      .reduce((sum, run) => sum + run.groups_returned, 0);
  }
  const reported = shownRuns.map((run) => runValue(run, id, monitor));
  return id === "duration" ? median(reported) : reported.find((value) => value !== null);
}

/** The middle of `values`' reported numbers, or undefined when none was reported. */
function median(values: ReadonlyArray<number | null>): number | undefined {
  const reported = values.filter((value) => value !== null);
  reported.sort((a, b) => a - b);
  if (reported.length === 0) return undefined;
  const middle = Math.floor(reported.length / 2);
  const upper = reported[middle];
  const lower = reported[reported.length % 2 === 0 ? middle - 1 : middle];
  return upper === undefined || lower === undefined ? undefined : (lower + upper) / 2;
}

/** The short line under a run-derived figure: its span, its aggregate or what it was read from. */
function runFigureNote(
  figure: OverviewFigure,
  {
    isMatch,
    shownRuns,
    spanLabel,
  }: { isMatch: boolean; shownRuns: readonly MonitorRunOutput[]; spanLabel: string },
): string {
  switch (figure) {
    case "value":
      return isMatch ? `in ${spanLabel}` : "latest crossing run";
    case "groups": {
      const latest = shownRuns.find((run) => run.status.kind === "ok");
      return isMatch || latest === undefined
        ? "latest run"
        : `of ${formatCount(latest.groups_returned)} returned`;
    }
    case "duration":
      return `p50, ${spanLabel}`;
    case "rows": {
      const read = shownRuns.find((run) => run.read !== null)?.read;
      return read === undefined || read === null
        ? "latest run"
        : `${formatBytes(read.bytes_read)} read`;
    }
    default: {
      const unknown: never = figure;
      throw new Error(`cannot describe monitor figure ${String(unknown)}`);
    }
  }
}
