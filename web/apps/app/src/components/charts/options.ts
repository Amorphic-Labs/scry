import type { BarSeriesOption, LineSeriesOption } from "echarts/charts";
import type {
  GridComponentOption,
  MarkAreaComponentOption,
  MarkLineComponentOption,
  TitleComponentOption,
  TooltipComponentOption,
} from "echarts/components";
import type { ComposeOption } from "echarts/core";
import type { MoneyKind } from "#/lib/billing";
import type { StatusLevel } from "#/components/ui/status";
import type { ChartStyle } from "#/lib/appearance";
import type { CalendarBucketOutput } from "@scry/api/model";
import { DAY_MS, HOUR_MS, MINUTE_MS, bucketEndMs, pointEndMs } from "#/lib/time-range";
import {
  NO_VALUE,
  byteExponent,
  formatAxisBytes,
  formatAxisDuration,
  formatAxisMoney,
  formatAxisMultiple,
  formatAxisTime,
  formatAxisTokenRate,
  formatCount,
  formatDateTime,
  formatPercent,
  formatTooltipTime,
  isAdditive,
} from "./format";
import type { ChartUnit } from "./format";
import { modelLineColors, seriesColor } from "./palette";
import type { ChartTheme, ColorBy } from "./palette";
import { TREND_SMOOTHING } from "./trend-path";
import {
  bucketTotals,
  chartValueText,
  dataSeriesId,
  presentValues,
  seriesValueText,
  sumOf,
} from "./series";
import type { ChartSeries } from "./series";
import { HOVER_CARD } from "#/components/ui/hover-card";

// Pure option builders: data, chart style and theme in, ECharts options out. Nothing here touches
// the DOM, so tests run them without a canvas. No ECharts type leaves this folder.

/** The options the kit hands the engine. */
export type ChartOption = ComposeOption<
  | LineSeriesOption
  | BarSeriesOption
  | GridComponentOption
  | TitleComponentOption
  | TooltipComponentOption
  | MarkAreaComponentOption
  | MarkLineComponentOption
>;

/** A series on a time chart; a reference series (a forecast, a target) draws dashed. */
export interface TimeSeriesLine extends ChartSeries {
  /**
   * Marks a reference. `seriesId` names the series this one is a reference for, such as that
   * series' previous period: it draws dashed in that series' color at reduced weight, so a split
   * chart never compares its parts with a total. Null for a reference in its own color.
   */
  readonly reference?: { readonly seriesId: string | null };
  /**
   * Whether the line breaks at an empty bucket instead of bridging it, for a line whose empty
   * bucket means it doesn't apply there, such as a quota window's even pace between periods. Read
   * only on a chart without a total.
   */
  readonly isBrokenAtGaps?: boolean;
  /**
   * A muted line under the series' value in the tooltip, one per bucket aligned with `values`, such
   * as what its spend is made of ("API $3.83 · Plan value ≈$2.87"); null for a bucket without.
   */
  readonly bucketDetails?: ReadonlyArray<string | null>;
}

/** Whether a time chart's series is a reference, drawn dashed and listed under the hairline. */
export function isReferenceLine(line: TimeSeriesLine): boolean {
  return line.reference !== undefined;
}

/** Each line's color: its own by `colorBy`, or for a reference to a series, that series'. */
export function lineColors(
  { series, total }: TimeSeriesData,
  colorBy: ColorBy,
  theme: ChartTheme,
): string[] {
  const own =
    colorBy === "model"
      ? modelLineColors(
          series.map((s) => s.id),
          theme,
          total === undefined ? "named" : "ranked",
        )
      : series.map((s, i) => seriesColor(colorBy, s.id, i, theme));
  return series.map((s, i) => {
    const ownerId = s.reference?.seriesId ?? null;
    const owner = ownerId === null ? -1 : series.findIndex((o) => o.id === ownerId);
    return own[owner] ?? own[i] ?? theme.fg1;
  });
}

/**
 * A vertical mark at a moment: a named one, such as a new harness version, or a bare one, too
 * frequent to name, such as a quota window's reset.
 */
export type ChartEvent =
  | NamedChartEvent
  | { readonly timeMs: number; readonly label?: never; readonly detail?: never };

/** A mark a label names, which the chart's hover card and "View data" table also list. */
export interface NamedChartEvent {
  readonly timeMs: number;
  readonly label: string;
  /** A line under the label in the hover card, such as which hosts it reached. */
  readonly detail?: string;
}

/** A stretch of a time axis that a source didn't report, drawn as a shaded band. */
interface CoverageGap {
  readonly startMs: number;
  readonly endMs: number;
  /** The band's label, such as "No Codex data". */
  readonly label: string;
}

/**
 * Buckets on a time axis: `times` holds each bucket's start in epoch milliseconds, and `bucket`
 * each one's span and the zone that cut it, as the API's response names them.
 */
export interface BucketedTimes {
  readonly times: readonly number[];
  readonly bucket: CalendarBucketOutput;
}

/**
 * A figure's whole over its parts, as the hero under figure tabs draws it: one line in ink over
 * the parts, and the compared period's whole dashed and faint.
 */
interface SeriesTotal {
  /** "Total" over parts that add up, "All calls" over ones that don't; its `overall` is the figure's. */
  readonly line: ChartSeries;
  /** The compared period's whole, named as the comparison is; null when nothing is compared. */
  readonly previous: ChartSeries | null;
  /**
   * Additive parts stack. Independent rates or percentiles draw as separate lines, or only
   * in the key when their one series would coincide with the whole.
   */
  readonly parts: "stacked" | "lines" | "listed";
}

/** Lines over bucketed times. */
export interface TimeSeriesData extends BucketedTimes {
  readonly series: readonly TimeSeriesLine[];
  /** The whole the series are parts of, drawn over them; the series carry no references then. */
  readonly total?: SeriesTotal;
}

/** A dashed line across a time series chart at `value`, in the color of its `level`. */
export interface ChartThreshold {
  /** Where the line sits, in the chart's `unit`: a metric's value through `chartScale`. */
  readonly value: number;
  /** The text on the line: at its end for critical, at its start for warning. */
  readonly label: string;
  readonly level: Extract<StatusLevel, "warning" | "critical">;
}

/** A stretch a monitor fired over, shaded in its severity's tint. */
export interface FiringSpan {
  readonly startMs: number;
  readonly endMs: number;
  readonly level: ChartThreshold["level"];
}

/** What a chart that can show money takes to mark its figures with their kind. */
interface ChartMoney {
  /**
   * The kind of money a `usd` chart shows, whose prefix (`MONEY_SYMBOLS`) its tooltip's and key's
   * figures carry unless their series names its own; a figure of money with neither reads bare, as
   * spent.
   */
  readonly moneyKind?: MoneyKind | undefined;
}

/** What a time series chart draws besides its data. */
export interface TimeSeriesInput extends ChartMoney {
  readonly data: TimeSeriesData;
  readonly unit: ChartUnit;
  readonly colorBy: ColorBy;
  readonly yTitle?: string;
  /** The y-axis maximum, such as 100 for a share of a quota window. */
  readonly yMax?: number;
  /** Dashed lines, each in its level's color with its label at the end, for a quota or an alert. */
  readonly thresholds?: readonly ChartThreshold[];
  /** Vertical marks at moments such as a deploy or a quota reset. */
  readonly events?: readonly ChartEvent[];
  /** Stretches of the range a source didn't report. */
  readonly gaps?: readonly CoverageGap[];
  /** Stretches a monitor fired over, each shaded in its severity's tint. */
  readonly firings?: readonly FiringSpan[];
  /**
   * The chart's width in pixels, which sizes the room each event mark's label takes; absent until
   * its frame is measured.
   */
  readonly widthPx?: number;
  /**
   * The quiet chart under figure tabs: a light area under the top solid line, three y ticks, and
   * axis text a step fainter and smaller.
   */
  readonly isQuiet?: boolean;
  /**
   * How the lines join their points whatever the reader's style: `straight` for a value that drops
   * at once, such as a quota window's share at its reset, which a smooth curve would dip before.
   */
  readonly lines?: ChartStyle["lines"];
}

/** How a stacked time chart draws: stacked bars, or one line per series. */
type StackedShape = "bars" | "lines";

/** What each bucket's total is made of, or null when the totals span no such kinds. */
type TotalSplit = readonly ChartSeries[] | null;

/** Stacked buckets over time, with the compared period's totals when compared. */
export interface StackedTimeData extends BucketedTimes {
  readonly series: readonly ChartSeries[];
  /** The compared period's totals, named as the comparison is ("Previous period", "Same period last week"). */
  readonly previous?: Pick<ChartSeries, "name" | "values"> & {
    /** What each compared total is made of, printed under it as `totalSplit` is under the total. */
    readonly split: TotalSplit;
  };
  /**
   * What each bucket's total is made of, such as spend by billing kind ("API", "Plan value"),
   * printed under the tooltip's total, so it never shows without its split.
   * Null only when the total spans no such kinds, such as a count of calls.
   */
  readonly totalSplit: TotalSplit;
}

/** What a stacked time chart draws besides its data. */
export interface StackedTimeInput extends ChartMoney {
  readonly data: StackedTimeData;
  readonly unit: ChartUnit;
  readonly colorBy: ColorBy;
  readonly shape: StackedShape;
  readonly yTitle?: string;
  /** Stretches of the range a source didn't report. */
  readonly gaps?: readonly CoverageGap[];
  /** Vertical marks at moments such as a new harness version. */
  readonly events?: readonly ChartEvent[];
  /**
   * The chart's width in pixels, which sizes the room each event mark's label takes; absent until
   * its frame is measured.
   */
  readonly widthPx?: number;
}

/** A group's latency percentiles over the whole range. */
export interface PercentileOverall {
  readonly p50: number;
  readonly p95: number;
  readonly p99: number;
}

/** One group's latency percentiles, aligned with the chart's `times`. */
export interface PercentileGroup {
  readonly id: string;
  readonly name: string;
  readonly p50: ReadonlyArray<number | null>;
  readonly p95: ReadonlyArray<number | null>;
  readonly p99: ReadonlyArray<number | null>;
  /**
   * The group's percentiles over the whole range, which its legend shows: the page's own query with
   * no bucket, never a combination of the buckets. Without them the legend shows no overall value.
   */
  readonly overall?: PercentileOverall;
}

/** Each group's latency percentiles over shared bucket times. */
export interface PercentileData extends BucketedTimes {
  readonly groups: readonly PercentileGroup[];
}

/** What a percentile chart draws besides its data. */
export interface PercentileInput {
  readonly data: PercentileData;
  readonly unit: ChartUnit;
  readonly colorBy: ColorBy;
  readonly yTitle?: string;
}

/** Stacked values per category (a tool, a project). */
export interface CategoryBarsData {
  readonly categories: readonly string[];
  readonly series: readonly ChartSeries[];
  /**
   * What each category's total is made of, printed under the tooltip's total, as in `StackedTimeData`;
   * null only when the totals span no such kinds, such as a count of tokens.
   */
  readonly totalSplit: TotalSplit;
}

/** A solid vertical line at a category, such as a compaction, the first labelled at its top. */
export interface CategoryMark {
  /** The category's place on the axis, from 0. */
  readonly index: number;
  /** The mark's label, which only the first mark draws, as labels a few categories apart overlap. */
  readonly label?: string;
}

/** A dashed line across a category bars plot, such as a context window, labelled at its left end. */
interface ReferenceLine {
  /** Where the line sits on the y axis, in the chart's unit. */
  readonly value: number;
  readonly label: string;
}

/** What a category bars chart draws besides its data. */
export interface CategoryBarsInput extends ChartMoney {
  readonly data: CategoryBarsData;
  readonly unit: ChartUnit;
  readonly colorBy: ColorBy;
  /** Explicit series colors for parts of one model, shared by bars, legend and text descriptions. */
  readonly colors?: readonly string[];
  readonly yTitle?: string;
  readonly reference?: ReferenceLine;
  readonly marks?: readonly CategoryMark[];
  /** Keep the last label when it names a different kind of bar, even on a narrow chart. */
  readonly showLastLabel?: boolean;
}

// Shared pieces.

function axisText(theme: ChartTheme) {
  return { color: theme.mutedForeground, fontFamily: theme.fontSans, fontSize: 11 };
}

/** The hero's axis text: a step fainter and smaller than other charts'. */
function faint(theme: ChartTheme) {
  return { color: theme.fg3, fontSize: 10 };
}

function base(theme: ChartTheme) {
  return { animation: false, textStyle: { fontFamily: theme.fontSans } };
}

// Y tick labels sit right-aligned in a fixed gutter, so every chart's plot starts at the same x
// and the page's synced crosshair lands on the same time in each. The gutter fits the kit's
// compact ticks (`$2.5K`, `100%`, `1.5 s`); a chart whose ticks don't fit widens its own.
const Y_LABEL_WIDTH_PX = 33;
const Y_LABEL_MARGIN_PX = 6;
// Geist Mono's advance is 0.6em, so a tick's width follows from its length at the 11px tick size.
const Y_TICK_CHAR_PX = 6.6;

/** The plot's box, and the y title above it at the panel's text edge. */
function frame({
  hasEndLabels,
  yTitle,
  yAxis,
  theme,
  isQuiet = false,
}: {
  hasEndLabels: boolean;
  yTitle: string | undefined;
  yAxis: ReturnType<typeof valueAxis>;
  theme: ChartTheme;
  isQuiet?: boolean;
}): { grid: GridComponentOption; title?: TitleComponentOption } {
  let top = 12;
  // Room for the y title above the plot; the hero's smaller title takes a little less.
  if (yTitle !== undefined) top = isQuiet ? 22 : 24;
  return {
    grid: {
      left: yAxis.axisLabel.width + Y_LABEL_MARGIN_PX,
      right: hasEndLabels ? 96 : 4,
      // Room for the time ticks under the plot.
      top,
      bottom: 24,
      outerBoundsMode: "none",
    },
    ...(yTitle === undefined
      ? {}
      : {
          title: {
            text: yTitle,
            left: 0,
            top: 0,
            padding: 0,
            textStyle: {
              ...axisText(theme),
              ...(isQuiet ? faint(theme) : {}),
              fontWeight: "normal",
            },
          },
        }),
  };
}

/** A chart's frame without end labels, with `yAxis` as its y axis. */
function frameWith(
  yTitle: string | undefined,
  yAxis: ReturnType<typeof valueAxis>,
  theme: ChartTheme,
) {
  return { ...frame({ hasEndLabels: false, yTitle, yAxis, theme }), yAxis };
}

/** The largest value in `values`, or 0 when none is. */
function largest(values: ReadonlyArray<number | null>): number {
  let max = 0;
  for (const value of values) if (value !== null && value > max) max = value;
  return max;
}

/** A y tick: durations in one unit per axis, dollars whole once ticks are, the rest short. */
function valueTick(value: number, unit: ChartUnit, axisMax: number): string {
  switch (unit) {
    case "ms":
      return formatAxisDuration(value, axisMax);
    case "usd":
      return formatAxisMoney(value, axisMax);
    case "count":
      return formatCount(value);
    case "percent":
      return formatPercent(value);
    case "multiple":
      return formatAxisMultiple(value);
    case "tokens-per-second":
      return formatAxisTokenRate(value);
    case "bytes":
      return formatAxisBytes(value, axisMax);
    default: {
      const unknown: never = unit;
      throw new Error(`cannot format a tick in unit ${String(unknown)}`);
    }
  }
}

/**
 * A y axis for sizes up to `maxBytes`: steps of about a quarter of it, each a 1, 2 or 5 step of its
 * binary unit, up to the first step at or past it.
 */
function byteTicks(maxBytes: number): { max: number; interval: number } {
  const unitBytes = 1024 ** byteExponent(maxBytes);
  const interval = niceStep(maxBytes / unitBytes / 4) * unitBytes;
  return { max: Math.ceil(maxBytes / interval) * interval, interval };
}

function valueAxis(
  unit: ChartUnit,
  theme: ChartTheme,
  {
    dataMax,
    yMax,
    hasNegative = false,
  }: { dataMax: number; yMax?: number | undefined; hasNegative?: boolean },
) {
  const axisMax = yMax ?? dataMax;
  const tick = (value: number) => valueTick(value, unit, axisMax);
  return {
    type: "value" as const,
    splitNumber: 4,
    // Headroom above the highest mark, so a line never runs along the plot's top edge.
    ...(yMax === undefined ? { boundaryGap: [0, "8%"] as [number, string] } : {}),
    // A fixed maximum gets even steps up to it, so the top tick never crowds the one below.
    ...(yMax === undefined ? {} : { max: yMax, interval: yMax / 4 }),
    // A size steps by a round number of its axis's binary unit, so ticks read 1Gi, not 0.9Gi.
    ...(unit === "bytes" && yMax === undefined && dataMax > 0 ? byteTicks(dataMax) : {}),
    ...(unit === "count" ? { minInterval: 1 } : {}),
    axisLabel: {
      ...axisText(theme),
      width: tickLabelWidth(tick, axisMax, hasNegative),
      // Left-aligned at the canvas' edge, so every label starts on the section's text line.
      margin: tickLabelWidth(tick, axisMax, hasNegative) + Y_LABEL_MARGIN_PX,
      align: "left" as const,
      overflow: "truncate" as const,
      formatter: tick,
    },
    splitLine: { lineStyle: { color: theme.grid } },
  };
}

/**
 * The gutter's width for an axis up to `axisMax`, wider than the shared one only when its longest
 * tick, read at the 1, 2 or 5 steps ECharts takes, doesn't fit.
 */
function tickLabelWidth(
  tick: (value: number) => string,
  axisMax: number,
  hasNegative: boolean,
): number {
  if (axisMax <= 0) return Y_LABEL_WIDTH_PX;
  const step = niceStep(axisMax / 4);
  const top = Math.ceil(axisMax / step) * step;
  let chars = 0;
  for (let value = hasNegative ? -top : 0; value <= top; value += step) {
    chars = Math.max(chars, tick(value).length);
  }
  return Math.max(Y_LABEL_WIDTH_PX, Math.ceil(chars * Y_TICK_CHAR_PX));
}

/** The smallest 1, 2 or 5 times a power of ten that is at least `step`. */
function niceStep(step: number): number {
  const power = 10 ** Math.floor(Math.log10(step));
  const nice = [1, 2, 5, 10].find((factor) => factor * power >= step - 1e-9) ?? 10;
  return nice * power;
}

/**
 * A percentage line's y range: its values with a margin either side, rounded out to at most
 * `steps` even ticks within 0 to 100, so a move of a point or two shows instead of a flat line.
 */
function percentAxisRange(
  values: ReadonlyArray<number | null>,
  steps: number,
): { min: number; max: number; interval: number } | null {
  const present = presentValues(values).filter((value) => Number.isFinite(value));
  if (present.length === 0) return null;
  const low = Math.min(...present);
  const high = Math.max(...present);
  const pad = Math.max((high - low) / 4, 1);
  // Widen the step until the rounded-out range fits in `steps` ticks.
  for (
    let interval = niceStep((high - low + 2 * pad) / steps);
    ;
    interval = niceStep(interval * 1.01)
  ) {
    const min = Math.max(Math.min(0, low), Math.floor((low - pad) / interval) * interval);
    const max = Math.min(Math.max(100, high), Math.ceil((high + pad) / interval) * interval);
    if ((max - min) / interval <= steps + 1e-9) return { min, max, interval };
  }
}

// The steps a time axis can tick at, finest first; each is one reader-local unit or a whole
// multiple of one, so every tick lands on a round clock time or a midnight.
const TICK_STEPS = [
  { unit: "minute", count: 1 },
  { unit: "minute", count: 2 },
  { unit: "minute", count: 5 },
  { unit: "minute", count: 10 },
  { unit: "minute", count: 15 },
  { unit: "minute", count: 30 },
  { unit: "hour", count: 1 },
  { unit: "hour", count: 2 },
  { unit: "hour", count: 3 },
  { unit: "hour", count: 6 },
  { unit: "hour", count: 12 },
  { unit: "day", count: 1 },
  { unit: "day", count: 2 },
  { unit: "day", count: 3 },
  { unit: "day", count: 7 },
  { unit: "day", count: 10 },
  { unit: "day", count: 14 },
] as const;
const LONGEST_STEP = { unit: "day", count: 28 } as const;
type TickStep = (typeof TICK_STEPS)[number] | typeof LONGEST_STEP;

const TICK_UNIT_MS = { minute: MINUTE_MS, hour: HOUR_MS, day: DAY_MS } as const satisfies Record<
  TickStep["unit"],
  number
>;

/** A tick step's length, for choosing a step; the ticks themselves walk the local clock. */
function tickStepMs(step: TickStep): number {
  return step.count * TICK_UNIT_MS[step.unit];
}

/** Whether a tick on the local clock falls on one of `step`'s round times. */
function isRoundTick(tick: Date, step: TickStep): boolean {
  switch (step.unit) {
    case "day":
      return true;
    case "hour":
      return tick.getHours() % step.count === 0;
    case "minute":
      return tick.getMinutes() % step.count === 0;
    default: {
      const unknown: never = step;
      throw new Error(`cannot tick at ${JSON.stringify(unknown)}`);
    }
  }
}

// A time tick's label needs about this much width, "26 Mon" or "14:00" with room either side.
const TIME_TICK_PX = 70;

/**
 * The ticks of a time axis from `minMs` to `maxMs` on a chart `widthPx` wide: one even step, the
 * finest that leaves each label its room, at round reader-local times, so two charts of one width
 * and range tick at the same times and no two labels crowd.
 */
export function timeTickValues(minMs: number, maxMs: number, widthPx: number): number[] {
  const most = Math.max(2, Math.floor(widthPx / TIME_TICK_PX));
  const step: TickStep =
    TICK_STEPS.find((candidate) => (maxMs - minMs) / tickStepMs(candidate) <= most) ?? LONGEST_STEP;
  // Count on the local clock, so a daylight-saving change keeps the ticks on midnight.
  const first = new Date(minMs);
  first.setSeconds(0, 0);
  if (step.unit === "day") first.setHours(0, 0);
  else if (step.unit === "hour") first.setMinutes(0);
  const ticks: number[] = [];
  // Walk the clock one unit at a time to the first round tick, then step past it.
  for (const tick = first; tick.getTime() <= maxMs;) {
    const isTick = tick.getTime() >= minMs && isRoundTick(tick, step);
    if (isTick) ticks.push(tick.getTime());
    const stride = isTick ? step.count : 1;
    if (step.unit === "day") tick.setDate(tick.getDate() + stride);
    else if (step.unit === "hour") tick.setHours(tick.getHours() + stride);
    else tick.setMinutes(tick.getMinutes() + stride);
  }
  return ticks;
}

/** The time span a time chart's x axis covers, or null for a chart without one. */
export function timeAxisSpan(option: ChartOption): { minMs: number; maxMs: number } | null {
  const axis = option.xAxis;
  if (axis === undefined || Array.isArray(axis) || axis.type !== "time") return null;
  const { min, max } = axis;
  return typeof min === "number" && typeof max === "number" ? { minMs: min, maxMs: max } : null;
}

/**
 * A time x axis from the first bucket's start to the last one's end, each bucket's point at its
 * centre (`centres`), so a time maps to the same x on every chart, canvas or drawn, and a point
 * stands in the middle of the span it sums.
 */
function timeAxis({ times, bucket }: BucketedTimes, style: ChartStyle, theme: ChartTheme) {
  const first = times[0] ?? 0;
  const last = times.at(-1) ?? first;
  return {
    type: "time" as const,
    min: first,
    max: bucketEndMs(last, bucket),
    // ECharts widens a bar chart's time axis past min and max to fit its edge bars, which would
    // map a time to another x than a line chart's; the buckets already fit them.
    containShape: false,
    axisLine: { lineStyle: { color: theme.axis } },
    axisTick: { show: false },
    splitLine: { show: style.gridlines === "both", lineStyle: { color: theme.grid } },
    axisLabel: {
      ...axisText(theme),
      margin: 10,
      hideOverlap: true,
      // The edge labels hang inside the plot instead of clipping at its edge.
      alignMinLabel: "left" as const,
      alignMaxLabel: "right" as const,
      formatter: (value: number) => formatAxisTime(value, last - first),
    },
  };
}

function categoryAxis(
  { data, showLastLabel = false }: CategoryBarsInput,
  style: ChartStyle,
  theme: ChartTheme,
) {
  return {
    type: "category" as const,
    data: [...data.categories],
    axisLine: { lineStyle: { color: theme.axis } },
    axisTick: { show: false },
    splitLine: { show: style.gridlines === "both", lineStyle: { color: theme.grid } },
    axisLabel: {
      ...axisText(theme),
      margin: 10,
      hideOverlap: true,
      ...(showLastLabel ? { showMaxLabel: true } : {}),
    },
  };
}

/** What a tooltip names of the bucket at `index`: its bucket, its end and the axis's span. */
function tooltipSpan({ times, bucket }: BucketedTimes, index: number) {
  const first = times[0] ?? 0;
  return {
    bucket,
    spanMs: (times.at(-1) ?? first) - first,
    endMs: pointEndMs(times, index, bucket),
  };
}

/** Each bucket's centre, where its point sits on the time axis. */
export function centres({ times, bucket }: BucketedTimes): number[] {
  return times.map((time, index) => (time + pointEndMs(times, index, bucket)) / 2);
}

function points(
  times: readonly number[],
  values: ReadonlyArray<number | null>,
): Array<Array<number | null>> {
  return times.map((time, i) => [time, values[i] ?? null]);
}

/**
 * A vertical mark's label: level, beside the top of its line, as a threshold's sits at its end.
 * Past the plot's middle it sits left of the line, clear of a threshold label at the right end.
 */
function verticalMarkLabel(theme: ChartTheme, { isPastMiddle }: { isPastMiddle: boolean }) {
  return {
    position: "end" as const,
    align: isPastMiddle ? ("right" as const) : ("left" as const),
    verticalAlign: "top" as const,
    distance: 0,
    padding: isPastMiddle ? [0, 4, 0, 0] : [0, 0, 0, 4],
    fontFamily: theme.fontSans,
    fontSize: 11,
  };
}

function tooltipBox(theme: ChartTheme) {
  return {
    // On <body>, so a short chart or a panel that clips its overflow never hides the tooltip.
    appendTo: "body",
    transitionDuration: 0,
    hideDelay: 0,
    // The shared hover card's surface (HOVER_CARD.surface); ECharts sets these inline. Until its
    // first show sets `display: block` inline, ECharts leaves the box unstyled in <body>'s flow, a
    // grey bar under the page that adds scroll height, so `hidden` keeps it out until then.
    // The position callback sets the translation against the viewport, overriding the
    // engine's inline document transform.
    className: `${HOVER_CARD.surface} fixed! hidden transform-none!`,
    backgroundColor: theme.popover,
    borderWidth: 0,
    padding: [8, 10],
    extraCssText:
      "box-shadow: var(--elevation); border-radius: 0; max-inline-size: min(20rem, 100dvw - 2rem); white-space: normal; overflow-wrap: anywhere;",
    textStyle: { color: theme.foreground, fontFamily: theme.fontSans, fontSize: 12 },
  };
}

function crosshair(theme: ChartTheme) {
  return {
    type: "line" as const,
    // On the pointer's exact time, as the page's shared cursor; the tooltip and dots read the
    // nearest bucket (web/DESIGN.md "Charts").
    snap: false,
    lineStyle: { color: theme.mutedForeground, type: [3, 3], width: 1 },
    label: { show: false },
  };
}

/** A faint fill behind the hovered column; above the bars it would wash them out. */
function columnShade(theme: ChartTheme) {
  return {
    type: "shadow" as const,
    snap: true,
    z: 0,
    shadowStyle: { color: theme.foreground, opacity: theme.isDark ? 0.06 : 0.04 },
  };
}

/** A dashed horizontal line at `value` in `color`, labelled where `position` puts the label. */
function dashedLine(
  value: number,
  {
    formatter,
    position,
    color,
    theme,
  }: {
    formatter: string;
    position: "insideStartBottom" | "insideStartTop" | "insideEndTop";
    color: string;
    theme: ChartTheme;
  },
) {
  return {
    yAxis: value,
    lineStyle: { color, type: [4, 3], width: 1 },
    label: {
      formatter,
      position,
      color,
      fontFamily: theme.fontSans,
      fontSize: 11,
      // The panel's surface behind the label keeps a series crossing it from striking it out.
      backgroundColor: theme.card,
      padding: [1, 2],
    },
  };
}

/** A bare mark, a quiet solid line too frequent to name, such as a quota window's reset. */
interface BareMark {
  readonly at: number;
  readonly isNamed: false;
}

/** A named mark, such as a release or a compaction; its label is null where it is hidden. */
interface NamedMark {
  readonly at: number;
  readonly isNamed: true;
  readonly label: string | null;
}

/** A mark label chip's padding left and right of its text, in pixels. */
const MARK_LABEL_PADDING_PX = 4;

/** A mark label chip's offset from its line, clear of the 6 px head, in pixels. */
const MARK_LABEL_OFFSET_PX = 5;

/** One line of a markLine: a one-value line, or a line between two written-out ends. */
type MarkLineItem = NonNullable<MarkLineComponentOption["data"]>[number];

/** A vertical line per mark: a named one as `namedMark` draws it, a bare one quiet and solid. */
function verticalMarks(
  marks: ReadonlyArray<BareMark | NamedMark>,
  { middle, labelColor }: { middle: number; labelColor: string },
  theme: ChartTheme,
): MarkLineItem[] {
  return marks.map((mark) =>
    mark.isNamed
      ? namedMark(mark, { middle, labelColor }, theme)
      : {
          xAxis: mark.at,
          lineStyle: { color: theme.lineStrong, type: "solid" as const, width: 1 },
          label: { show: false },
        },
  );
}

/**
 * A dashed line under a square head at the plot's top, with its label, when it shows, as a chip
 * beside the head on the side toward the plot's middle at `middle`, in `labelColor`. The 3:1 marks
 * grey, the dash and the head keep it from reading as a gridline.
 */
function namedMark(
  mark: NamedMark,
  { middle, labelColor }: { middle: number; labelColor: string },
  theme: ChartTheme,
): MarkLineItem {
  // Both ends are written out, the plot's bottom and top as ECharts writes a one-value line's,
  // since a one-value line's far end takes the markLine's symbol, not its own.
  return [
    {
      coord: [mark.at, Number.NEGATIVE_INFINITY],
      symbol: "none",
      lineStyle: { color: theme.line3, type: [3, 3], width: 1 },
      label:
        mark.label === null
          ? { show: false }
          : {
              ...verticalMarkLabel(theme, { isPastMiddle: mark.at > middle }),
              verticalAlign: "middle" as const,
              // Clear of the 6 px head, so the chip reads as its label rather than hiding it.
              offset: [mark.at > middle ? -MARK_LABEL_OFFSET_PX : MARK_LABEL_OFFSET_PX, 0],
              padding: [2, MARK_LABEL_PADDING_PX],
              backgroundColor: theme.card,
              formatter: mark.label,
              color: labelColor,
            },
    },
    {
      coord: [mark.at, Number.POSITIVE_INFINITY],
      symbol: "rect",
      symbolSize: 6,
      itemStyle: { color: theme.line3 },
    },
  ];
}

/**
 * The index of the bucket of `times`, each a bucket's start in order, that `timeMs` falls in; -1
 * before the first.
 */
function bucketIndexAt(times: readonly number[], timeMs: number): number {
  return times.findLastIndex((time) => time <= timeMs);
}

/**
 * The hover card's rows for the named events in the bucket at `index`, the earliest first, each
 * at its moment in the zone that cut the buckets, since its mark can't say.
 */
function eventRows(
  events: readonly ChartEvent[],
  { times, bucket }: BucketedTimes,
  index: number,
): TooltipRow[] {
  return events
    .flatMap((event) =>
      event.label !== undefined && bucketIndexAt(times, event.timeMs) === index ? [event] : [],
    )
    .toSorted((a, b) => a.timeMs - b.timeMs)
    .map((event, i) => ({
      color: null,
      id: `event-${i}`,
      name: event.label,
      value: formatDateTime(event.timeMs, bucket.time_zone),
      tone: "muted",
      ...(event.detail === undefined ? {} : { detail: event.detail }),
    }));
}

/** The width a chart is drawn as until its frame is measured: a desktop hero's. */
const UNMEASURED_WIDTH_PX = 1000;

/** The y axis's labels and the plot's inner margins, which the plot's width leaves out. */
const PLOT_GUTTER_PX = 48;

/**
 * A mark label's width in pixels: its text, at about 6.5 px a character of its 11 px type, the
 * chip's padding on both sides and its offset from the head.
 */
// shortcut: the text's width is estimated per character, not measured; measure it with a canvas
// if a label set in wider glyphs ever overlaps.
function markLabelWidthPx(label: string): number {
  return label.length * 6.5 + 2 * MARK_LABEL_PADDING_PX + MARK_LABEL_OFFSET_PX;
}

/**
 * One line per bucket that holds named events, at its earliest, labelled with its first label and
 * how many more (`Codex 0.172.0 +2`), and a line per bare event, since each reset happened apart.
 * A label shows only where its chip, at the chart's `widthPx`, would cover no other head and no
 * other label, so every head stays visible; the hover card lists every named event.
 */
function eventMarks(
  events: readonly ChartEvent[],
  data: BucketedTimes,
  { widthPx }: { widthPx: number | undefined },
  theme: ChartTheme,
): MarkLineItem[] {
  const first = data.times[0] ?? 0;
  const last = data.times.at(-1);
  const end = last === undefined ? first : bucketEndMs(last, data.bucket);
  const middle = (first + end) / 2;
  const plotPx = Math.max(1, (widthPx ?? UNMEASURED_WIDTH_PX) - PLOT_GUTTER_PX);
  const msPerPx = (end - first) / plotPx;
  // Each bucket's earliest event, which names its line, and how many it holds.
  const groups = new Map<number, { at: number; firstLabel: string; count: number }>();
  const bare: BareMark[] = [];
  for (const event of events.toSorted((a, b) => a.timeMs - b.timeMs)) {
    if (event.label === undefined) {
      bare.push({ at: event.timeMs, isNamed: false });
      continue;
    }
    const index = bucketIndexAt(data.times, event.timeMs);
    const group = groups.get(index);
    if (group === undefined)
      groups.set(index, { at: event.timeMs, firstLabel: event.label, count: 1 });
    else group.count += 1;
  }
  const heads = [...groups.values()].map(({ at }) => at);
  const named: NamedMark[] = [];
  let shownEndMs = Number.NEGATIVE_INFINITY;
  for (const { at, firstLabel, count } of groups.values()) {
    const label = count === 1 ? firstLabel : `${firstLabel} +${count - 1}`;
    // A label runs right of its line before the middle and left of it after (verticalMarkLabel).
    const labelMs = markLabelWidthPx(label) * msPerPx;
    const labelStartMs = at > middle ? at - labelMs : at;
    const labelEndMs = labelStartMs + labelMs;
    const isCovering = heads.some(
      (head) => head !== at && head >= labelStartMs && head <= labelEndMs,
    );
    const isShown = labelStartMs >= shownEndMs && !isCovering;
    if (isShown) shownEndMs = labelEndMs;
    named.push({ at, isNamed: true, label: isShown ? label : null });
  }
  return verticalMarks([...bare, ...named], { middle, labelColor: theme.mutedForeground }, theme);
}

/** The tooltip's total row for the bucket at `index`, with what it is made of under it when known. */
function totalRow(
  value: number | null,
  split: TotalSplit,
  { index, unit, moneyKind }: { index: number; unit: ChartUnit; moneyKind: MoneyKind | undefined },
): TooltipRow {
  return {
    color: null,
    id: "total",
    name: "Total",
    value: formatOrNoValue(value, { unit, moneyKind }),
    ...(split === null || value === null
      ? {}
      : { detail: splitText(split, index, { unit, moneyKind }) }),
  };
}

/**
 * Shaded bands over the stretches a source didn't report, each labelled above the plot, and over
 * those a monitor fired in, in its severity's tint.
 */
function coverageBands(
  gaps: readonly CoverageGap[],
  theme: ChartTheme,
  firings: readonly FiringSpan[] = [],
): MarkAreaComponentOption {
  const gapBands: NonNullable<MarkAreaComponentOption["data"]> = gaps.map((gap) => [
    { name: gap.label, xAxis: gap.startMs },
    { xAxis: gap.endMs },
  ]);
  return {
    silent: true,
    itemStyle: { color: theme.fg3, opacity: theme.isDark ? 0.14 : 0.06 },
    // Above the plot, where no bar or line can cross the label.
    label: {
      position: "top",
      distance: 2,
      color: theme.mutedForeground,
      fontFamily: theme.fontSans,
      fontSize: 11,
    },
    data: [...firingBands(firings, theme), ...gapBands],
  };
}

/** A shaded band per firing, in its severity's tint, unlabelled: the legend names them once. */
function firingBands(
  firings: readonly FiringSpan[],
  theme: ChartTheme,
): NonNullable<MarkAreaComponentOption["data"]> {
  return firings.map((span) => [
    {
      xAxis: span.startMs,
      itemStyle: {
        color: span.level === "critical" ? theme.criticalTint : theme.warningTint,
        opacity: theme.isDark ? 0.8 : 1,
      },
    },
    { xAxis: span.endMs },
  ]);
}

/** The index of the hovered bucket in an ECharts tooltip's params. */
function hoveredIndex(params: unknown): number | null {
  const first: unknown = Array.isArray(params) ? params[0] : params;
  if (typeof first === "object" && first !== null && "dataIndex" in first) {
    return typeof first.dataIndex === "number" ? first.dataIndex : null;
  }
  return null;
}

/** One tooltip row: a swatch (none for a footer row), a name and a formatted value. */
interface TooltipRow extends ChartDataRow {
  readonly color: string | null;
  /** A dashed swatch for a series drawn dashed; a square otherwise. */
  readonly isDashed?: boolean;
  readonly tone?: "muted";
}

function escapeHtml(text: string): string {
  return text.replace(/[&<>"]/gu, (c) => `&#${c.charCodeAt(0)};`);
}

function swatchHtml(row: TooltipRow): string {
  if (row.color === null) return "";
  if (row.isDashed === true) {
    return `<span class="w-2 shrink-0 border-t-[1.5px] border-dashed" style="border-color:${row.color}"></span>`;
  }
  return `<span class="size-2 shrink-0 rounded-xs" style="background:${row.color}"></span>`;
}

function tooltipRowHtml(row: TooltipRow): string {
  const tone = row.tone === undefined ? "" : " text-muted-foreground";
  const swatch = swatchHtml(row);
  const detail =
    row.detail === undefined
      ? ""
      : `<div class="${HOVER_CARD.detail}">${escapeHtml(row.detail)}</div>`;
  return `<div class="${HOVER_CARD.row}${tone}"><span class="${HOVER_CARD.name}">${swatch}${escapeHtml(row.name)}</span><span class="${HOVER_CARD.value}">${escapeHtml(row.value)}</span></div>${detail}`;
}

/**
 * The parts' values at `index`, each with its own kind's prefix or else `moneyKind`'s, as
 * "API $3.83 · Plan value ≈$2.87"; parts without one drop.
 */
function splitText(
  parts: readonly ChartSeries[],
  index: number,
  { unit, moneyKind }: { unit: ChartUnit; moneyKind: MoneyKind | undefined },
): string {
  return parts
    .flatMap((part) => {
      const value = part.values[index] ?? null;
      return value === null
        ? []
        : [`${part.name} ${seriesValueText(part, value, { unit, moneyKind })}`];
    })
    .join(" · ");
}

/** The index of the series with the largest total, which owns the top edge where series overlay. */
function topSeriesIndex(series: readonly ChartSeries[]): number {
  const totals = series.map((s) => sumOf(s.values));
  return totals.indexOf(Math.max(...totals));
}

/**
 * The kit's tooltip: the time or category, one row per series, then any footer rows under a
 * hairline: totals and reference rows such as the previous period.
 */
function tooltipHtml(
  title: string,
  rows: readonly TooltipRow[],
  footer: readonly TooltipRow[] = [],
): string {
  const head = `<div class="${HOVER_CARD.title}">${escapeHtml(title)}</div>`;
  if (rows.length === 0 && footer.length === 0) return `${head}<div>No data</div>`;
  const tail =
    footer.length === 0
      ? ""
      : `<div class="${HOVER_CARD.divider}">${footer.map(tooltipRowHtml).join("")}</div>`;
  return `${head}${rows.map(tooltipRowHtml).join("")}${tail}`;
}

/**
 * Rows for the series with a value at `index`, largest first, each with its bucket's detail and
 * its own kind of money or else `moneyKind`; stacks also skip zero segments.
 */
function seriesRows(
  series: readonly TimeSeriesLine[],
  colors: readonly string[],
  index: number,
  { unit, moneyKind }: { unit: ChartUnit; moneyKind: MoneyKind | undefined },
  {
    skipsZero = false,
    includesMissing = false,
    previous,
  }: { skipsZero?: boolean; includesMissing?: boolean; previous?: ChartSeries | null } = {},
): TooltipRow[] {
  const present = series.flatMap((line, i) => {
    const value = line.values[index] ?? null;
    if (!includesMissing && (value === null || (skipsZero && value === 0))) return [];
    return [{ line, color: colors[i] ?? null, value }];
  });
  present.sort(
    (a, b) =>
      (b.value ?? -Infinity) - (a.value ?? -Infinity) || a.line.name.localeCompare(b.line.name),
  );
  return present.map(({ line, color, value }) => {
    const detail = line.bucketDetails?.[index] ?? null;
    return {
      id: line === previous ? "previous" : dataSeriesId(line.id),
      name: line.name,
      color,
      value: value === null ? NO_VALUE : seriesValueText(line, value, { unit, moneyKind }),
      ...(detail === null ? {} : { detail }),
    };
  });
}

/**
 * Whether the point at `index` is the series' only value, so no segment draws it; lines bridge
 * empty buckets, so any other value joins its neighbours.
 */
function isIsolated(data: ReadonlyArray<ReadonlyArray<number | null>>, index: number): boolean {
  const valueAt = (i: number) => data[i]?.[1] ?? null;
  return (
    valueAt(index) !== null && data.filter((point) => (point[1] ?? null) !== null).length === 1
  );
}

/**
 * A line's data with its points: shown when the style turns points on, else only on hover, and
 * always for a series' only value, which no segment draws.
 */
function pointedLine(data: ReadonlyArray<ReadonlyArray<number | null>>, style: ChartStyle) {
  return {
    // ECharts types its data as mutable, so each point is a copy.
    data: data.map((point, i) =>
      isIsolated(data, i) ? { value: [...point], itemStyle: { opacity: 1 } } : [...point],
    ),
    showSymbol: true,
    symbol: "circle",
    symbolSize: 4,
    // Hidden rather than sized 0, since a hovered point keeps its size and takes its emphasis.
    itemStyle: { opacity: style.points ? 1 : 0 },
  } as const satisfies LineSeriesOption;
}

/** The emphasis that shows a line's hidden point on the hovered bucket. */
const HOVERED_POINT = { itemStyle: { opacity: 1 } } as const;

function lineSeries(
  line: ChartSeries,
  data: ReadonlyArray<ReadonlyArray<number | null>>,
  color: string,
  style: ChartStyle,
  theme: ChartTheme,
  {
    role,
    isDashed = false,
    isFaint = false,
    hasEndLabel = false,
    isFilled = style.area,
    width = 1.5,
    isBrokenAtGaps = false,
  }: {
    role?: "total" | "previous";
    isDashed?: boolean;
    isFaint?: boolean;
    hasEndLabel?: boolean;
    isFilled?: boolean;
    width?: number;
    isBrokenAtGaps?: boolean;
  } = {},
): LineSeriesOption {
  return {
    id: role ?? dataSeriesId(line.id),
    name: line.name,
    type: "line",
    ...pointedLine(data, style),
    color,
    smooth: style.lines === "smooth" ? TREND_SMOOTHING : false,
    smoothMonotone: "x",
    // More points than pixels draw as their largest-triangle sample; API data is already bucketed.
    sampling: "lttb",
    // A line bridges an empty bucket (web/DESIGN.md "Charts") unless it breaks at gaps; a stretch
    // no source reported is shaded by the coverage bands instead, so a sparse series never breaks
    // into fragments.
    connectNulls: !isBrokenAtGaps,
    lineStyle: isFaint
      ? { width: 1, type: isDashed ? [4, 3] : "solid", opacity: 0.7 }
      : { width, type: isDashed ? [4, 3] : "solid" },
    emphasis: {
      ...HOVERED_POINT,
      focus: "none",
      scale: false,
      lineStyle: { width: isFaint ? 1 : width },
    },
    ...(isFilled && !isDashed ? { areaStyle: { color, opacity: theme.isDark ? 0.08 : 0.1 } } : {}),
    ...(hasEndLabel
      ? {
          endLabel: {
            show: true,
            formatter: "{a}",
            color: theme.fg1,
            fontFamily: theme.fontSans,
            fontSize: 11,
            distance: 8,
          },
          labelLayout: { moveOverlap: "shiftY" },
        }
      : {}),
  };
}

// The forms.

/** A part of a hero's whole: a stacked area in its color, without a line or a hover point. */
function stackedArea(
  part: ChartSeries,
  times: readonly number[],
  color: string,
  style: ChartStyle,
  opacity: number,
): LineSeriesOption {
  return {
    id: dataSeriesId(part.id),
    name: part.name,
    type: "line",
    data: points(times, part.values),
    color,
    stack: "parts",
    smooth: style.lines === "smooth" ? TREND_SMOOTHING : false,
    smoothMonotone: "x",
    connectNulls: true,
    showSymbol: false,
    lineStyle: { width: 0 },
    areaStyle: { color, opacity },
    emphasis: { disabled: true },
  };
}

/**
 * Lines over time, with optional thresholds, event marks and firing bands; with a total, its line
 * over the parts' stacked areas, or over parts only the legend lists, and the compared total dashed.
 */
export function timeSeriesOption(
  input: TimeSeriesInput,
  readerStyle: ChartStyle,
  theme: ChartTheme,
): ChartOption {
  const description = timeSeriesDescription(input, theme);
  const { data, unit, colorBy, thresholds = [], events = [], gaps = [], firings = [] } = input;
  const { total } = data;
  const isQuiet = input.isQuiet === true;
  const style = { ...readerStyle, lines: input.lines ?? readerStyle.lines };
  const bands =
    gaps.length === 0 && firings.length === 0
      ? {}
      : { markArea: coverageBands(gaps, theme, firings) };
  const colors = lineColors(data, colorBy, theme);
  const isReference = data.series.map(isReferenceLine);
  // Overlaid fills mix into a grey smear, so only the series on top is shaded.
  const top = topSeriesIndex(
    data.series.map((s, i) => (isReference[i] === true ? { ...s, values: [] } : s)),
  );
  const hasEndLabels = total === undefined && style.legend === "labels" && data.series.length > 1;
  // The axis fits the drawn lines, a total's stack included, and the thresholds.
  const drawn = [
    ...(total === undefined || total.parts === "lines" ? data.series.map((s) => s.values) : []),
    ...(total === undefined ? [] : [total.line.values, total.previous?.values ?? []]),
  ];
  const plotted = [...drawn.flat(), ...thresholds.map((t) => t.value)];
  const markLine: MarkLineComponentOption = {
    symbol: "none",
    silent: true,
    data: [
      ...thresholds.map(({ value, label, level }) =>
        dashedLine(value, {
          formatter: label,
          // Two levels close together keep both labels, one at each end.
          position: level === "critical" ? "insideEndTop" : "insideStartTop",
          color: theme[level],
          theme,
        }),
      ),
      ...eventMarks(events, data, { widthPx: input.widthPx }, theme),
    ],
  };
  const yAxis = valueAxis(unit, theme, {
    dataMax: largest(
      unit === "ms" ? plotted.map((value) => (value === null ? null : Math.abs(value))) : plotted,
    ),
    yMax: input.yMax,
    hasNegative: plotted.some((value) => value !== null && value < 0),
  });
  const xAxis = timeAxis(data, style, theme);
  // Keep gridlines visible through the stack, as on Home.
  const fill = theme.isDark ? 0.25 : 0.14;
  const times = centres(data);
  const series: LineSeriesOption[] =
    total === undefined
      ? data.series.map((s, i) =>
          lineSeries(s, points(times, s.values), colors[i] ?? theme.fg1, style, theme, {
            isDashed: isReference[i] === true,
            isFaint: (s.reference?.seriesId ?? null) !== null,
            hasEndLabel: hasEndLabels,
            isFilled: (style.area || isQuiet) && i === top,
            isBrokenAtGaps: s.isBrokenAtGaps === true,
          }),
        )
      : [
          ...data.series.flatMap((part, index) => {
            if (total.parts === "listed") return [];
            const color = colors[index] ?? theme.fg1;
            return total.parts === "stacked"
              ? [stackedArea(part, times, color, style, fill)]
              : [
                  lineSeries(part, points(times, part.values), color, style, theme, {
                    width: 1.25,
                  }),
                ];
          }),
          lineSeries(total.line, points(times, total.line.values), theme.accent, style, theme, {
            role: "total",
            isFilled: false,
            width: 1.25,
          }),
          ...(total.previous === null
            ? []
            : [
                lineSeries(
                  total.previous,
                  points(times, total.previous.values),
                  theme.fg3,
                  style,
                  theme,
                  { role: "previous", isDashed: true, isFaint: colorBy === "model" },
                ),
              ]),
        ];
  return {
    ...base(theme),
    ...frame({ hasEndLabels, yTitle: input.yTitle, yAxis, theme, isQuiet }),
    xAxis: isQuiet
      ? {
          ...xAxis,
          axisLine: { lineStyle: { color: theme.grid } },
          axisLabel: { ...xAxis.axisLabel, ...faint(theme) },
        }
      : xAxis,
    yAxis: {
      ...yAxis,
      ...(isQuiet ? { splitNumber: 2, axisLabel: { ...yAxis.axisLabel, ...faint(theme) } } : {}),
      // A whole over parts that don't add, such as a percentile, moves within a narrow range, so
      // its axis fits its values instead of starting at zero.
      ...(total !== undefined && total.parts !== "stacked" ? { scale: true } : {}),
      // ECharts sizes an axis from its series alone and drops a mark past it, so the thresholds
      // widen the data extent for every unit, a line past every value included.
      ...(thresholds.length === 0
        ? {}
        : {
            dataMin: Math.min(...thresholds.map((t) => t.value)),
            dataMax: Math.max(...thresholds.map((t) => t.value)),
          }),
      // A rate's line fits its axis to its values; a zero baseline would flatten a 2-point move.
      ...(unit === "percent" && input.yMax === undefined
        ? percentAxisRange(plotted, isQuiet ? 2 : 4)
        : {}),
    },
    tooltip: {
      ...tooltipBox(theme),
      trigger: "axis",
      axisPointer: crosshair(theme),
      formatter: (params: unknown) => descriptionHtml(description, hoveredIndex(params)),
    },
    series: series.map((line, i) => ({
      ...line,
      ...(i === 0 && (markLine.data?.length ?? 0) > 0 ? { markLine } : {}),
      ...(i === 0 ? bands : {}),
    })),
  };
}

/** `value` in `unit`, money with `moneyKind`'s prefix (`chartValueText`), or `NO_VALUE` when null. */
function formatOrNoValue(
  value: number | null,
  { unit, moneyKind }: { unit: ChartUnit; moneyKind: MoneyKind | undefined },
): string {
  return value === null ? NO_VALUE : chartValueText(value, unit, moneyKind);
}

/**
 * Stacked buckets over time in one of two shapes; the bars' previous period draws as a dashed step
 * line of its totals, and appears in the tooltip.
 */
export function stackedTimeOption(
  input: StackedTimeInput,
  style: ChartStyle,
  theme: ChartTheme,
): ChartOption {
  const description = stackedTimeDescription(input, theme);
  const { data, unit, colorBy, shape, gaps = [], events = [] } = input;
  const marks = {
    ...(gaps.length === 0 ? {} : { markArea: coverageBands(gaps, theme) }),
    ...(events.length === 0
      ? {}
      : {
          markLine: {
            symbol: "none",
            silent: true,
            data: eventMarks(events, data, { widthPx: input.widthPx }, theme),
          } satisfies MarkLineComponentOption,
        }),
  };
  const colors = data.series.map((s, i) => seriesColor(colorBy, s.id, i, theme));
  const { totals, previous } = stackedValues(input);
  const isLines = shape === "lines";
  const times = centres(data);

  const bars: BarSeriesOption[] = data.series.map((s, i) => ({
    id: dataSeriesId(s.id),
    name: s.name,
    type: "bar",
    stack: "total",
    data: points(times, s.values),
    color: colors[i] ?? theme.fg1,
    barWidth: "64%",
    itemStyle: {
      borderColor: theme.card,
      borderWidth: 1,
      borderRadius: 0,
    },
    emphasis: { disabled: true },
    ...(i === 0 ? marks : {}),
  }));
  // The top series shades its area, so the lines shape keeps some of the bars' sense of volume;
  // shading every series would mix the fills into a grey smear.
  const top = topSeriesIndex(data.series);
  const lines = data.series.map((s, i) => ({
    ...lineSeries(s, points(times, s.values), colors[i] ?? theme.fg1, style, theme, {
      isFilled: i === top,
    }),
    ...(i === 0 ? marks : {}),
  }));

  return {
    ...base(theme),
    ...frameWith(
      input.yTitle,
      valueAxis(unit, theme, { dataMax: largest([...totals, ...(previous?.values ?? [])]) }),
      theme,
    ),
    xAxis: timeAxis(data, style, theme),
    tooltip: {
      ...tooltipBox(theme),
      trigger: "axis",
      axisPointer: isLines ? crosshair(theme) : columnShade(theme),
      formatter: (params: unknown) => descriptionHtml(description, hoveredIndex(params)),
    },
    series: [
      ...(isLines ? lines : bars),
      ...(previous === undefined
        ? []
        : [
            {
              id: "previous",
              name: previous.name,
              type: "line" as const,
              data: points(times, previous.values),
              color: theme.fg3,
              // A step per bucket, level across each bar it compares with.
              step: "middle" as const,
              showSymbol: false,
              lineStyle: { width: 1, type: [4, 3] },
              z: 5,
              emphasis: { disabled: true },
            },
          ]),
    ],
  };
}

/**
 * Latency percentiles. One group draws p50 as a line, p50–p95 shaded and p99 dashed; several
 * groups draw p50 solid and p95 dashed each, without fills, so they can be compared.
 */
export function percentileOption(
  input: PercentileInput,
  style: ChartStyle,
  theme: ChartTheme,
): ChartOption {
  const description = percentileDescription(input, theme);
  const { data, unit, colorBy } = input;
  const colors = data.groups.map((g, i) => seriesColor(colorBy, g.id, i, theme));
  const isCompare = data.groups.length > 1;
  const smooth = style.lines === "smooth" ? TREND_SMOOTHING : false;
  const times = centres(data);
  // The stacked base and spread under a group's band draw no line and take no hover.
  const bandLine = (
    name: string,
    values: ReadonlyArray<number | null>,
    extra: LineSeriesOption,
  ) => ({
    name,
    type: "line" as const,
    data: points(times, values),
    showSymbol: false,
    smooth,
    smoothMonotone: "x" as const,
    connectNulls: true,
    emphasis: { disabled: true },
    ...extra,
  });
  // A drawn line keeps its width on hover, which shows the hovered bucket's point.
  const line = (
    name: string,
    values: ReadonlyArray<number | null>,
    width: number,
    extra: LineSeriesOption,
  ) => ({
    name,
    type: "line" as const,
    ...pointedLine(points(times, values), style),
    smooth,
    smoothMonotone: "x" as const,
    connectNulls: true,
    ...extra,
    lineStyle: { ...extra.lineStyle, width },
    emphasis: { ...HOVERED_POINT, focus: "none" as const, scale: false, lineStyle: { width } },
  });

  const series = data.groups.flatMap((g, i) => {
    const color = colors[i] ?? theme.fg1;
    if (isCompare) {
      return [
        line(`${g.name} p50`, g.p50, 1.75, { id: dataSeriesId(`${g.id}-p50`), color }),
        line(`${g.name} p95`, g.p95, 1.5, {
          id: dataSeriesId(`${g.id}-p95`),
          color,
          lineStyle: { type: [4, 3] },
        }),
      ];
    }
    const spread = g.p95.map((p95, k) => {
      const p50 = g.p50[k] ?? null;
      return p95 === null || p50 === null ? null : p95 - p50;
    });
    return [
      bandLine(`${g.name} p50 base`, g.p50, {
        stack: g.id,
        symbol: "none",
        lineStyle: { width: 0 },
        color,
      }),
      bandLine(`${g.name} p50–p95`, spread, {
        stack: g.id,
        symbol: "none",
        lineStyle: { width: 0 },
        areaStyle: { color, opacity: theme.isDark ? 0.18 : 0.14 },
        color,
      }),
      line(`${g.name} p50`, g.p50, 1.75, { id: dataSeriesId(`${g.id}-p50`), color, z: 4 }),
      line(`${g.name} p99`, g.p99, 1.5, {
        id: dataSeriesId(`${g.id}-p99`),
        color,
        lineStyle: { type: [4, 3], opacity: 0.7 },
      }),
    ];
  });

  return {
    ...base(theme),
    ...frameWith(
      input.yTitle,
      valueAxis(unit, theme, {
        dataMax: largest(data.groups.flatMap((g) => [...g.p50, ...g.p95, ...g.p99])),
      }),
      theme,
    ),
    xAxis: timeAxis(data, style, theme),
    tooltip: {
      ...tooltipBox(theme),
      trigger: "axis",
      axisPointer: crosshair(theme),
      formatter: (params: unknown) => descriptionHtml(description, hoveredIndex(params)),
    },
    series,
  };
}

// More categories than this draw bars too thin for the 1px gap between their segments.
const MANY_CATEGORIES = 40;

/** Stacked bars, one per category. */
export function categoryBarsOption(
  input: CategoryBarsInput,
  style: ChartStyle,
  theme: ChartTheme,
): ChartOption {
  const description = categoryBarsDescription(input, theme);
  const { data, unit, colorBy, reference, marks = [] } = input;
  const colors = data.series.map(
    (s, i) => input.colors?.[i] ?? seriesColor(colorBy, s.id, i, theme),
  );
  const { totals } = categoryValues(input);
  const markLine: MarkLineComponentOption = {
    symbol: "none",
    silent: true,
    data: [
      ...(reference === undefined
        ? []
        : [
            dashedLine(reference.value, {
              formatter: reference.label,
              position: "insideStartBottom",
              color: theme.mutedForeground,
              theme,
            }),
          ]),
      // Labels a few categories apart would overlap, so only the first mark names what they are.
      ...verticalMarks(
        marks.map((mark, i) => ({
          at: mark.index,
          isNamed: true as const,
          label: i === 0 ? (mark.label ?? null) : null,
        })),
        { middle: data.categories.length / 2, labelColor: theme.fg1 },
        theme,
      ),
    ],
  };
  return {
    ...base(theme),
    // The reference line is the top of the axis while the bars stay under it, as a window is.
    ...frameWith(
      input.yTitle,
      valueAxis(unit, theme, {
        dataMax: largest(totals),
        yMax: reference === undefined ? undefined : Math.max(reference.value, largest(totals)),
      }),
      theme,
    ),
    xAxis: categoryAxis(input, style, theme),
    tooltip: {
      ...tooltipBox(theme),
      trigger: "axis",
      axisPointer: columnShade(theme),
      formatter: (params: unknown) => descriptionHtml(description, hoveredIndex(params)),
    },
    series: data.series.map((s, i) => ({
      id: dataSeriesId(s.id),
      name: s.name,
      type: "bar" as const,
      stack: "total",
      data: [...s.values],
      color: colors[i] ?? theme.fg1,
      barWidth: "48%",
      // A bar is never thinner than a pixel, which a phone's many categories would draw.
      barMinWidth: 1,
      itemStyle: {
        borderColor: theme.card,
        // The 1px gap between segments would eat a bar of a few pixels whole.
        borderWidth: data.categories.length > MANY_CATEGORIES ? 0 : 1,
        borderRadius: 0,
      },
      emphasis: { disabled: true },
      ...(i === 0 && (markLine.data?.length ?? 0) > 0 ? { markLine } : {}),
    })),
  };
}

/** One displayed series or reference value, already formatted in the chart's unit. */
interface ChartDataRow {
  readonly id: string;
  readonly name: string;
  readonly value: string;
  readonly detail?: string;
}

/** One fetched bucket or category. */
export interface ChartDataBucket {
  readonly id: string;
  readonly title: string;
  readonly rows: readonly ChartDataRow[];
}

interface TooltipBucket extends ChartDataBucket {
  readonly rows: readonly TooltipRow[];
  readonly footer: readonly TooltipRow[];
}

/** The chart's indexed descriptions; missing and zero rows are included only for text access. */
export interface ChartDescription {
  readonly count: number;
  readonly bucket: (index: number, options: { includesMissing: boolean }) => TooltipBucket | null;
}

function tooltipBucket(
  id: string,
  title: string,
  rows: readonly TooltipRow[],
  footer: readonly TooltipRow[] = [],
): TooltipBucket {
  return { id, title, rows, footer };
}

function descriptionHtml(description: ChartDescription, index: number | null): string {
  const bucket = index === null ? null : description.bucket(index, { includesMissing: false });
  return bucket === null ? "" : tooltipHtml(bucket.title, bucket.rows, bucket.footer);
}

/** All fetched bucket rows, with explicit unavailable text and no invented absent cells. */
export function chartDataBuckets(description: ChartDescription): ChartDataBucket[] {
  return Array.from({ length: description.count }, (_, index) => {
    const bucket = description.bucket(index, { includesMissing: true });
    return bucket === null
      ? []
      : [
          {
            id: bucket.id,
            title: bucket.title,
            rows: [...bucket.rows, ...bucket.footer].map((row) => ({
              ...row,
              value: row.value === NO_VALUE ? "No data" : row.value,
            })),
          },
        ];
  }).flat();
}

function stackedValues(input: StackedTimeInput) {
  const { data, shape } = input;
  const totals = bucketTotals(
    data.series.map((s) => s.values),
    data.times.length,
  );
  const previous = shape === "lines" ? undefined : data.previous;
  return { totals, previous };
}

function categoryValues(input: CategoryBarsInput) {
  const { data, unit } = input;
  const totals = bucketTotals(
    data.series.map((s) => s.values),
    data.categories.length,
  );
  // A total that spans billing kinds shows with its split, even over one series.
  const hasTotal = (data.series.length > 1 || data.totalSplit !== null) && isAdditive(unit);
  return { totals, hasTotal };
}

/** Structured bucket facts shared by pointer tooltips and the on-demand text table. */
export function timeSeriesDescription(input: TimeSeriesInput, theme: ChartTheme): ChartDescription {
  const { data, unit, moneyKind, colorBy, events = [] } = input;
  const colors = lineColors(data, colorBy, theme);
  const isReference = data.series.map(isReferenceLine);
  return {
    count: data.times.length,
    bucket: (index, { includesMissing }) => {
      const time = data.times[index];
      if (time === undefined) return null;
      // Reference series sit under the hairline, as the previous period does on stacked bars.
      const pick = (wantsReference: boolean) => ({
        series: data.series.filter((_, i) => isReference[i] === wantsReference),
        colors: colors.filter((_, i) => isReference[i] === wantsReference),
      });
      const measured = pick(false);
      const reference = pick(true);
      const { total } = data;
      // A total and its compared period sit under the hairline, the parts above it.
      const totalValue = total?.line.values[index] ?? null;
      const totals =
        total === undefined
          ? []
          : [
              {
                color: null,
                id: "total",
                name: total.line.name,
                value:
                  totalValue === null
                    ? NO_VALUE
                    : seriesValueText(total.line, totalValue, { unit, moneyKind }),
              },
            ];
      const compared = total?.previous ?? null;
      const previous = compared === null ? [] : [compared];
      return tooltipBucket(
        String(time),
        formatTooltipTime(time, tooltipSpan(data, index)),
        seriesRows(
          measured.series,
          measured.colors,
          index,
          { unit, moneyKind },
          {
            skipsZero: total?.parts === "stacked",
            includesMissing,
          },
        ),
        [
          ...totals,
          ...seriesRows(
            [...reference.series, ...previous],
            [...reference.colors, ...previous.map(() => theme.fg3)],
            index,
            { unit, moneyKind },
            { includesMissing, previous: compared },
          ).map((row) => ({
            ...row,
            isDashed: true,
            tone: "muted" as const,
          })),
          ...eventRows(events, data, index),
        ],
      );
    },
  };
}

/** Structured bucket facts shared by pointer tooltips and the on-demand text table. */
export function stackedTimeDescription(
  input: StackedTimeInput,
  theme: ChartTheme,
): ChartDescription {
  const { data, unit, moneyKind, colorBy, events = [] } = input;
  const colors = data.series.map((s, i) => seriesColor(colorBy, s.id, i, theme));
  const { totals, previous } = stackedValues(input);
  return {
    count: data.times.length,
    bucket: (index, { includesMissing }) => {
      const time = data.times[index];
      if (time === undefined) return null;
      const previousValue = previous?.values[index] ?? null;
      const totalValue = totals[index] ?? null;
      return tooltipBucket(
        String(time),
        formatTooltipTime(time, tooltipSpan(data, index)),
        seriesRows(
          data.series,
          colors,
          index,
          { unit, moneyKind },
          { skipsZero: true, includesMissing },
        ),
        [
          totalRow(totalValue, data.totalSplit, { index, unit, moneyKind }),
          ...(previous === undefined || previousValue === null
            ? []
            : [
                {
                  color: null,
                  id: "previous",
                  name: previous.name,
                  value: chartValueText(previousValue, unit, moneyKind),
                  tone: "muted" as const,
                  ...(previous.split === null
                    ? {}
                    : { detail: splitText(previous.split, index, { unit, moneyKind }) }),
                },
              ]),
          ...eventRows(events, data, index),
        ],
      );
    },
  };
}

/** Structured bucket facts shared by pointer tooltips and the on-demand text table. */
export function percentileDescription(input: PercentileInput, theme: ChartTheme): ChartDescription {
  const { data, unit, colorBy } = input;
  const colors = data.groups.map((g, i) => seriesColor(colorBy, g.id, i, theme));
  return {
    count: data.times.length,
    bucket: (index, { includesMissing }) => {
      const time = data.times[index];
      if (time === undefined) return null;
      const rows = data.groups.flatMap((g, i) => {
        const p50 = g.p50[index] ?? null;
        const values = [p50, g.p95[index] ?? null, g.p99[index] ?? null];
        if (!includesMissing && values.every((value) => value === null)) return [];
        const shown = values.map((v) =>
          v === null && includesMissing
            ? "No data"
            : formatOrNoValue(v, { unit, moneyKind: undefined }),
        );
        return [
          {
            p50,
            row: {
              id: `group:${g.id}`,
              color: colors[i] ?? null,
              name: g.name,
              value: shown.join(" / "),
            },
          },
        ];
      });
      rows.sort((a, b) => (b.p50 ?? -Infinity) - (a.p50 ?? -Infinity));
      return tooltipBucket(
        String(time),
        `${formatTooltipTime(time, tooltipSpan(data, index))} · p50 / p95 / p99`,
        rows.map((r) => r.row),
      );
    },
  };
}

/** Structured bucket facts shared by pointer tooltips and the on-demand text table. */
export function categoryBarsDescription(
  input: CategoryBarsInput,
  theme: ChartTheme,
): ChartDescription {
  const { data, unit, moneyKind, colorBy } = input;
  const colors = data.series.map(
    (s, i) => input.colors?.[i] ?? seriesColor(colorBy, s.id, i, theme),
  );
  const { totals, hasTotal } = categoryValues(input);
  return {
    count: data.categories.length,
    bucket: (index, { includesMissing }) => {
      const category = data.categories[index];
      if (category === undefined) return null;
      const totalValue = totals[index] ?? null;
      return tooltipBucket(
        String(index),
        category,
        seriesRows(
          data.series,
          colors,
          index,
          { unit, moneyKind },
          { skipsZero: true, includesMissing },
        ),
        hasTotal ? [totalRow(totalValue, data.totalSplit, { index, unit, moneyKind })] : [],
      );
    },
  };
}
