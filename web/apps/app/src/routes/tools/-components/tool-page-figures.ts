import type { MetricResponseOutput } from "@scry/api/model";
import type { Figure } from "#/components/charts/figure-tabs";
import { sumOf } from "#/components/charts/series";
import type { ChartUnit } from "#/components/charts/format";
import type { StackedTimeData, TimeSeriesData } from "#/components/charts/options";
import { isReferenceLine } from "#/components/charts/options";
import {
  BILLING_NAMES,
  NO_BILLING_AMOUNTS,
  billingKindOf,
  billingSplit,
  isBasisKind,
  isBillingKind,
} from "#/lib/billing";
import type { BillingAmounts, SpendBasis } from "#/lib/billing";
import { dimensionOf } from "#/lib/metric-pages";
import { figureTotal, harnessLines, pointValue, summedValue } from "#/lib/metric-reads";
import type { MetricQuery } from "#/lib/metric-reads";
import {
  FIGURES,
  FIGURE_INFO,
  isAdditiveUnit,
  totalTrend,
  trendLines,
  waitsTip,
} from "./tool-figures";
import type { SourceReads, ToolScope } from "./tool-page-queries";

/** What a source's read gives a figure: its status and answer. */
type FigureQuery = Pick<MetricQuery, "status" | "data">;

/** The reads of one source of a tool's figures, as `useQuery` returns them. */
export type FigureSourceReads = SourceReads<FigureQuery>;

/** The figures of a tool's page, in the order they show. */
export const TOOL_FIGURE_IDS = ["calls", "failures", "p95", "waits", "context", "cost"] as const;

/** One figure of a tool's page. */
type ToolFigureId = (typeof TOOL_FIGURE_IDS)[number];

interface FigureSettings {
  readonly label: string;
  readonly unit: ChartUnit;
  readonly worse: "up" | null;
  readonly title: string;
  readonly gap: string;
  readonly info: string | null;
}

/**
 * How each figure reads: its label, unit, which way is worse, the chart's y-axis title, what a
 * range without a value lacks, and what its info button explains (null for a figure whose label
 * says it all). The figures the Tools page also has read as it does, but for the labels and titles
 * that name a tool's own calls and waits.
 */
const TOOL_FIGURES = {
  calls: { ...FIGURES.calls, label: "Calls", info: FIGURE_INFO.calls },
  failures: { ...FIGURES.failures, info: FIGURE_INFO.failures },
  p95: {
    ...FIGURES.p95,
    label: "p95, incl. waits",
    title: "p95 duration, including permission waits",
    info: FIGURE_INFO.p95,
  },
  // Its tip names the time waited, from the figure's note.
  waits: { ...FIGURES.waits, title: "Permission waits", info: null },
  context: { ...FIGURES.context, info: FIGURE_INFO.context },
  cost: {
    label: "Est. cost",
    unit: "usd",
    worse: "up",
    title: "Estimated cost",
    gap: "No priced context in this range",
    info: "What the context the tool's results took up cost, estimated: each result's tokens at the rate of the model call that read them first, then of each later call that carried them.",
  },
} as const satisfies Record<ToolFigureId, FigureSettings>;

const SHARED_FIGURES = {
  context: {
    ...TOOL_FIGURES.context,
    label: "Shared call context",
    title: "Shared call context",
    info: "Result-context tokens of distinct enclosing calls containing this parsed program. Calls can overlap across programs. Parsed structure does not prove execution or exclusive attribution.",
  },
  cost: {
    ...TOOL_FIGURES.cost,
    label: "Shared result context cost",
    title: "Shared result context cost",
    info: "Estimated result-context cost of distinct enclosing calls containing this parsed program, later readers included. Calls can overlap across programs; do not sum those groups. Argument-output cost and Codex parent-cell inheritance are unavailable. Unpriced portions remain unknown.",
  },
} as const satisfies Record<"context" | "cost", FigureSettings>;

/** A figure's wording, with the shared enclosing-call scope explicit for parsed programs. */
export function toolFigureSettings(id: ToolFigureId, scope: ToolScope): FigureSettings {
  return scope.calls.metricId === "tools.shell_runs" && (id === "context" || id === "cost")
    ? SHARED_FIGURES[id]
    : TOOL_FIGURES[id];
}

/** The source each figure reads, which the calls' three figures share. */
export const FIGURE_SOURCES = {
  calls: "calls",
  failures: "calls",
  p95: "calls",
  waits: "waits",
  context: "context",
  cost: "cost",
} as const satisfies Record<ToolFigureId, "calls" | "waits" | "context" | "cost">;

/** The value of a figure's source that the figure shows; `scope` names the calls' own count. */
function valueNameOf(id: ToolFigureId, scope: ToolScope): string {
  switch (id) {
    case "calls":
      return scope.calls.countValue;
    case "failures":
      return "failure_rate";
    case "p95":
      return "duration_ms_p95";
    case "waits":
      return "wait_count";
    case "context":
      return "context_tokens";
    case "cost":
      return "cost_estimated";
    default: {
      const unknown: never = id;
      throw new Error(`cannot name the value of figure ${String(unknown)}`);
    }
  }
}

/** The figures `scope`'s tool has, in order: a tool's metrics decide which it lacks. */
export function toolFigureIds(scope: ToolScope): ToolFigureId[] {
  return TOOL_FIGURE_IDS.filter((id) => {
    const source = FIGURE_SOURCES[id];
    return source === "calls" || (source === "waits" ? scope.hasWaits : scope.hasContext);
  });
}

/** A cost answer's dollars per billing kind, which its series split by. */
export function costAmounts(response: MetricResponseOutput): BillingAmounts {
  const dollars = { ...NO_BILLING_AMOUNTS };
  for (const series of response.series) {
    dollars[billingKindOf(response, series)] +=
      pointValue(response, series.points[0], "cost_estimated") ?? 0;
  }
  return dollars;
}

/**
 * Figure `id`'s answer toward the top bar's `basis`: for the cost figure, each billing kind outside
 * the basis costs nothing, so context priced only outside it reads $0 rather than unpriced; any
 * other figure's answer as it is.
 */
function basisAnswerOf(
  id: ToolFigureId,
  response: MetricResponseOutput,
  basis: SpendBasis,
): MetricResponseOutput {
  if (id !== "cost") return response;
  const costAt = response.values.findIndex((value) => value.name === "cost_estimated");
  return {
    ...response,
    series: response.series.map((series) =>
      isBasisKind(billingKindOf(response, series), basis)
        ? series
        : {
            ...series,
            points: series.points.map((point) => ({
              ...point,
              values: point.values.map((value, index) =>
                index === costAt && value !== null ? 0 : value,
              ),
            })),
          },
    ),
  };
}

/** What `id`'s figure's tip opens with: the time waited, or a cost's split by billing kind. */
function noteOf(id: ToolFigureId, response: MetricResponseOutput): string | null {
  if (id === "waits") {
    const waitMs = summedValue(response, "wait_ms");
    return waitMs === null ? null : waitsTip(waitMs);
  }
  if (id !== "cost" || response.series.length === 0) return null;
  const unpriced = response.series.flatMap((series) => {
    const kind = dimensionOf(response, series, "billing_kind");
    return kind !== null &&
      isBillingKind(kind) &&
      (pointValue(response, series.points[0], "unpriced_call_count") ?? 0) > 0
      ? [BILLING_NAMES[kind]]
      : [];
  });
  const split = billingSplit(costAmounts(response));
  return unpriced.length === 0
    ? split
    : `${split} · unpriced context in ${[...new Set(unpriced)].join(", ")}`;
}

type MetricPoint = MetricResponseOutput["series"][number]["points"][number];

/** The measured part of a context value; a fully unpriced cost or unmeasured result stays unknown. */
function measuredValue(
  response: MetricResponseOutput,
  point: MetricPoint | undefined,
  name: string,
): number | null {
  const value = pointValue(response, point, name);
  if (value === null || (name !== "context_tokens" && name !== "cost_estimated")) return value;
  const measured = pointValue(response, point, "measured_call_count");
  const unpriced =
    name === "cost_estimated" ? pointValue(response, point, "unpriced_call_count") : 0;
  if (measured === null || unpriced === null)
    throw new Error(`cannot read context coverage of ${response.metric}`);
  return measured > unpriced ? value : null;
}

function measuredTotal(
  response: MetricResponseOutput | undefined,
  name: string,
  unit: ChartUnit,
): number | null {
  if (response === undefined) return null;
  // Detail cost totals split only by billing kind; program groups themselves may overlap.
  if (name === "cost_estimated") {
    let dollars: number | null = null;
    for (const series of response.series) {
      dollars = plus(dollars, measuredValue(response, series.points[0], name));
    }
    return dollars;
  }
  if (
    name === "context_tokens" &&
    !response.series.some((series) => measuredValue(response, series.points[0], name) !== null)
  )
    return null;
  return figureTotal(response, { value: name, unit });
}

/**
 * One figure from its source's total, the compared period's total and its chart's answer; the cost
 * figure reads its money toward the top bar's `basis`, with the basis's prefix.
 */
export function toolFigureOf(
  id: ToolFigureId,
  reads: FigureSourceReads,
  {
    isCompared,
    scope,
    whole,
    basis,
  }: { isCompared: boolean; scope: ToolScope; whole: FigureQuery | undefined; basis: SpendBasis },
): Figure {
  const { label, unit, worse, gap, info } = toolFigureSettings(id, scope);
  const valueName = valueNameOf(id, scope);
  const base = {
    id,
    label,
    unit,
    ...(id === "cost" ? { moneyKind: basis } : {}),
  };
  const response = reads.total.data?.data;
  if (response === undefined) {
    return reads.total.status === "error"
      ? { ...base, status: "uncovered", gap: "Couldn't load" }
      : { ...base, status: "pending" };
  }
  const value = measuredTotal(basisAnswerOf(id, response, basis), valueName, unit);
  if (value === null) return { ...base, status: "uncovered", gap };
  // The trend is the whole alone, in cobalt (web/DESIGN.md "Colour"): a count's or an amount's
  // harness lines added, or a rate's or percentile's line over every call, none until it loads.
  const answer = (isAdditiveUnit(unit) ? reads.buckets : whole)?.data?.data;
  const lines = trendLines(
    answer && basisAnswerOf(id, answer, basis),
    isAdditiveUnit(unit),
    valueName,
    summedHarnessLines,
  );
  const note = noteOf(id, response);
  const previousResponse = reads.previousTotal.data?.data;
  return {
    ...base,
    status: "measured",
    value,
    previous:
      isCompared && previousResponse !== undefined
        ? measuredTotal(basisAnswerOf(id, previousResponse, basis), valueName, unit)
        : null,
    worse,
    // A rate's or percentile's percent change means nothing; a count's reads as one.
    changeForm: isAdditiveUnit(unit) ? "percent" : "absolute",
    trend: {
      series: totalTrend(lines),
      colorBy: "accent",
      shape: isAdditiveUnit(unit) ? "area" : "line",
    },
    gaps: [],
    // The label row has no room for a note beside the trend, so the note leads the tip.
    ...(note === null && info === null
      ? {}
      : { info: [note, info].filter((part) => part !== null).join(". ") }),
  };
}

/** `a` and `b` added, where a missing value adds nothing and two missing stay missing. */
function plus(a: number | null, b: number | null): number | null {
  if (a === null) return b;
  return b === null ? a : a + b;
}

/** `name` per chart bucket, one line per harness, adding the billing kinds a harness's money splits into. */
function summedHarnessLines(response: MetricResponseOutput, name: string): TimeSeriesData {
  const lines = harnessLines(response, name);
  const byHarness = new Map<string, TimeSeriesData["series"][number]>();
  for (const [seriesIndex, original] of lines.series.entries()) {
    const line = {
      ...original,
      values: original.values.map((_, point) =>
        measuredValue(response, response.series[seriesIndex]?.points[point], name),
      ),
    };
    const sum = byHarness.get(line.id);
    byHarness.set(
      line.id,
      sum === undefined
        ? line
        : {
            ...sum,
            values: sum.values.map((value, index) => plus(value, line.values[index] ?? null)),
          },
    );
  }
  return { ...lines, series: [...byHarness.values()] };
}

/** Each of `lines`' values added up, which a count's or an amount's legend shows as its overall. */
function withOverall(
  lines: TimeSeriesData,
  { isAdditive }: { isAdditive: boolean },
): TimeSeriesData {
  if (!isAdditive) return lines;
  return {
    ...lines,
    series: lines.series.map((line) => {
      let overall: number | null = null;
      for (const value of line.values) overall = plus(overall, value);
      return overall === null ? line : { ...line, overall };
    }),
  };
}

/**
 * The chart of figure `id`: one line per harness, with the compared period's dashed in its
 * harness's color and named for `comparedName`; none compared while that is null or `previous`
 * hasn't loaded. A count's and an amount's lines carry their sum as their legend value; the cost
 * figure's lines draw its money toward the top bar's `basis`.
 */
export function toolChartLines(
  id: ToolFigureId,
  scope: ToolScope,
  {
    current,
    previous,
  }: { current: MetricResponseOutput; previous: MetricResponseOutput | undefined },
  comparedName: string | null,
  basis: SpendBasis,
): TimeSeriesData {
  const { unit } = TOOL_FIGURES[id];
  const valueName = valueNameOf(id, scope);
  const isAdditive = isAdditiveUnit(unit);
  const lines = withOverall(summedHarnessLines(basisAnswerOf(id, current, basis), valueName), {
    isAdditive,
  });
  if (comparedName === null || previous === undefined || current.series.length === 0) return lines;
  const previousLines = withOverall(
    summedHarnessLines(basisAnswerOf(id, previous, basis), valueName),
    { isAdditive },
  ).series;
  // A dashed line takes its color from its harness's line, so each harness needs one.
  const currentIds = new Set(lines.series.map((line) => line.id));
  const missing = isAdditive ? 0 : null;
  const addedLines = previousLines
    .filter((line) => !currentIds.has(line.id))
    .map((line) => ({ id: line.id, name: line.name, values: lines.times.map(() => missing) }));
  const dashedLines = previousLines.map((line) => ({
    ...line,
    id: `${line.id}-previous`,
    name: `${line.name}, ${comparedName.toLowerCase()}`,
    // The compared period's buckets line up with the range's, one for one.
    values: lines.times.map((_, index) => line.values[index] ?? null),
    reference: { seriesId: line.id },
  }));
  return { ...lines, series: [...lines.series, ...addedLines, ...dashedLines] };
}

/**
 * The chart of a count's or an amount's figure `id` as bars stacked by harness, with the compared
 * period's total named for `comparedName`, which the tooltip adds; none compared while that is
 * null or `previous` hasn't loaded. The cost figure's bars draw its money toward `basis`.
 */
export function toolChartBars(
  id: ToolFigureId,
  scope: ToolScope,
  answers: { current: MetricResponseOutput; previous: MetricResponseOutput | undefined },
  comparedName: string | null,
  basis: SpendBasis,
): StackedTimeData {
  const lines = toolChartLines(id, scope, answers, comparedName, basis);
  const references = lines.series.filter(isReferenceLine);
  // Bars stack counts and amounts, so each harness's key entry reads its sum over the range.
  const series = lines.series
    .filter((line) => !isReferenceLine(line))
    .map((line) => ({ ...line, overall: sumOf(line.values) }));
  return {
    times: lines.times,
    bucket: lines.bucket,
    series,
    totalSplit: null,
    ...(comparedName === null || references.length === 0
      ? {}
      : {
          previous: {
            name: comparedName,
            values: lines.times.map((_, index) => {
              let total: number | null = null;
              for (const line of references) total = plus(total, line.values[index] ?? null);
              return total;
            }),
            split: null,
          },
        }),
  };
}
