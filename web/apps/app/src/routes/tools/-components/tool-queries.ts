import { metricParamsLimitMax } from "@scry/api/model";
import type { QueryClient } from "@tanstack/react-query";
import type { MetricParams } from "@scry/api/model";
import { isBelow } from "#/lib/breakpoints";
import { metricPagesQueryOptions } from "#/lib/metric-pages";
import { bucketsOptions, inZone, periodOptions, prefetchReads } from "#/lib/metric-reads";
import type { FigureReads, MetricOptions, ReadAt } from "#/lib/metric-reads";
import { DAY_MS, windowQueryOptions } from "#/lib/time-range";
import type { ApiSpan, TimeWindow, WindowPeriod } from "#/lib/time-range";
import { z } from "zod";
import { HARNESSES } from "#/lib/harness";
import type { Harness } from "#/lib/harness";

/** What a row of the table stands for: a tool by what runs it, or a program, server or hook. */
export const ROW_KINDS = ["builtin", "shell", "mcp", "skill", "subagent", "hook"] as const;

/** The columns the table sorts by. */
export const TOOL_COLUMN_KEYS = [
  "name",
  "calls",
  "outcome",
  "total",
  "p50",
  "p95",
  "waits",
  "denied",
  "trend",
] as const;

/** One kind of row in the table. */
export type RowKind = (typeof ROW_KINDS)[number];

/** A table read of a metric: which metric, the dimensions that name a group, its filter. */
export interface TableQuery {
  readonly metricId: string;
  readonly groupBy: readonly string[];
  readonly filter: readonly string[];
}

/** The table read of one kind of row, and the value its calls, trend and order count. */
export interface RowQuery extends TableQuery {
  readonly countValue: string;
}

/** Where each kind's rows come from. */
export const ROW_QUERIES = {
  builtin: {
    metricId: "tools.calls",
    groupBy: ["harness", "tool"],
    filter: ["kind:builtin"],
    countValue: "call_count",
  },
  // A program counts its runs, the unit its failures are counted in: one call can run it twice.
  shell: {
    metricId: "tools.shell_runs",
    groupBy: ["program", "subcommand"],
    filter: [],
    countValue: "run_count",
  },
  mcp: {
    metricId: "tools.calls",
    groupBy: ["mcp_server"],
    filter: ["kind:mcp"],
    countValue: "call_count",
  },
  skill: {
    metricId: "tools.calls",
    groupBy: ["skill"],
    filter: ["kind:skill"],
    countValue: "call_count",
  },
  subagent: {
    metricId: "tools.calls",
    groupBy: ["subagent_type"],
    filter: ["kind:subagent"],
    countValue: "call_count",
  },
  hook: {
    metricId: "tools.hook_runs",
    groupBy: ["event", "command"],
    filter: [],
    countValue: "run_count",
  },
} as const satisfies Record<RowKind, RowQuery>;

/** The waits the page counts: permission prompts, not the questions a harness asks the user. */
const PERMISSION_WAITS = ["wait_kind:permission"];

/** Permission waits per tool, which each built-in tool's and MCP server's row sums. */
const WAITS_QUERY: TableQuery = {
  metricId: "tools.waits",
  groupBy: ["harness", "tool", "kind", "mcp_server"],
  filter: PERMISSION_WAITS,
};

/**
 * Permission waits per tool and the decision that ended each, which tell the waits a person denied
 * from the ones they allowed.
 */
const DECISIONS_QUERY: TableQuery = {
  metricId: "tools.waits",
  groupBy: ["harness", "tool", "kind", "mcp_server", "permission_decision"],
  filter: PERMISSION_WAITS,
};

/** The spend Claude Code attributes, per billing kind and what it names. */
const ATTRIBUTED_QUERY: TableQuery = {
  metricId: "tools.attributed_cost",
  groupBy: ["billing_kind", "skill", "mcp_server", "subagent_type"],
  filter: [],
};

/** The context tokens each tool's results added, per tool, MCP server, skill and subagent type. */
const CONTEXT_QUERY: TableQuery = {
  metricId: "tools.context",
  groupBy: ["harness", "tool", "kind", "mcp_server", "skill", "subagent_type"],
  filter: [],
};

/**
 * What the context each tool's results took up cost, per billing kind, tool, MCP server, skill and
 * subagent type.
 */
const CONTEXT_COST_QUERY: TableQuery = {
  metricId: "tools.context_cost",
  groupBy: ["billing_kind", "harness", "tool", "kind", "mcp_server", "skill", "subagent_type"],
  filter: [],
};

/** Shared enclosing-call measures at exactly the program/subcommand grouping of the rows. */
const SHELL_CONTEXT_QUERY: TableQuery = {
  metricId: "tools.shell_context",
  groupBy: ["program", "subcommand"],
  filter: [],
};

/** Shared result-context cost per program/subcommand and billing kind; groups can overlap. */
const SHELL_CONTEXT_COST_QUERY: TableQuery = {
  metricId: "tools.shell_context_cost",
  groupBy: ["billing_kind", "program", "subcommand"],
  filter: [],
};

/** The page's headline figures, in the order they show. */
export const FIGURE_IDS = ["calls", "failures", "p95", "waits", "context"] as const;

/** One of the page's headline figures. */
export type FigureId = (typeof FIGURE_IDS)[number];

/**
 * The Tools route's search: the harness scope, the picked figure, the table's sort, the kinds it
 * lists and whether it lists only rows with a problem. A value that doesn't parse is dropped, and
 * a default is left out of the URL.
 */
export const toolsSearchSchema = z.object({
  harness: z.enum(HARNESSES).optional().catch(undefined),
  figure: z.enum(FIGURE_IDS).optional().catch(undefined),
  sort: z.enum(TOOL_COLUMN_KEYS).optional().catch(undefined),
  direction: z.enum(["ascending", "descending"]).optional().catch(undefined),
  kind: z.array(z.enum(ROW_KINDS)).optional().catch(undefined),
  problems: z.boolean().optional().catch(undefined),
});

/** The Tools route's search. */
export type ToolsSearch = z.output<typeof toolsSearchSchema>;

/** The metric, value and filter behind each figure. */
export const FIGURE_VALUES = {
  calls: { metricId: "tools.calls", value: "call_count", filter: [] },
  failures: { metricId: "tools.calls", value: "failure_rate", filter: [] },
  p95: { metricId: "tools.calls", value: "duration_ms_p95", filter: [] },
  // Each reads its table's metric and filter, whose answer is the figure's total.
  waits: { metricId: WAITS_QUERY.metricId, value: "wait_count", filter: WAITS_QUERY.filter },
  context: {
    metricId: CONTEXT_QUERY.metricId,
    value: "context_tokens",
    filter: CONTEXT_QUERY.filter,
  },
} as const satisfies Record<
  FigureId,
  { metricId: string; value: string; filter: readonly string[] }
>;

/** The last 7 days, which each row's trend covers whatever range the top bar shows. */
export const TREND_WINDOW: TimeWindow = {
  range: { kind: "relative", durationMs: 7 * DAY_MS },
  compare: "off",
};

function params(query: TableQuery, span: ApiSpan): MetricParams {
  return { ...span, group_by: [...query.groupBy], filter: [...query.filter] };
}

/** `query`'s one row per group over the window's `period`, largest first by `order`. */
export function tableOptions(
  timeWindow: TimeWindow,
  at: ReadAt,
  query: TableQuery,
  order: string,
  period: WindowPeriod,
): MetricOptions {
  return periodOptions(
    timeWindow,
    at,
    (span) =>
      metricPagesQueryOptions(query.metricId, {
        ...params(query, span),
        order,
        limit: metricParamsLimitMax,
      }),
    period,
  );
}

/** `query`'s calls per day over the last 7 days, one series per group. */
export function trendOptions({ nowMs, timeZone }: ReadAt, query: RowQuery): MetricOptions {
  return inZone(
    windowQueryOptions(
      TREND_WINDOW,
      nowMs,
      (span, bucket) =>
        metricPagesQueryOptions(query.metricId, {
          ...params(query, span),
          bucket,
          // A page of the default 100 groups runs the query once per page, one after another.
          limit: metricParamsLimitMax,
          ...(timeZone === null ? {} : { time_zone: timeZone }),
        }),
      // One bar per day, as the column's "7 days" names them.
      { bucket: { count: 1, unit: "day" } },
    ),
    timeZone,
  );
}

/** A figure's metric over the window's `period`: one total, or per harness and chart bucket. */
function figureOptions(
  timeWindow: TimeWindow,
  at: ReadAt,
  id: FigureId,
  shape: "total" | "buckets",
  period: WindowPeriod,
  harnessFilter: readonly string[],
): MetricOptions {
  const { metricId } = FIGURE_VALUES[id];
  const filter = [...FIGURE_VALUES[id].filter, ...harnessFilter];
  if (shape === "buckets")
    // The hero draws each figure as lines, and the tiles' sparklines are lines.
    return bucketsOptions(timeWindow, at, metricId, {
      groupBy: ["harness"],
      filter,
      period,
      mark: "lines",
    });
  return periodOptions(
    timeWindow,
    at,
    (span) => metricPagesQueryOptions(metricId, { ...span, group_by: [""], filter: [...filter] }),
    period,
  );
}

/** The calls figure's buckets over every harness: its own read while no harness is picked. */
export function callsByHarnessOptions(timeWindow: TimeWindow, at: ReadAt): MetricOptions {
  return figureOptions(timeWindow, at, "calls", "buckets", "current", []);
}

/**
 * A kind's reads: its table over the range and the compared period, its trend, and its table by
 * call status, which its outcome bars split by.
 */
export interface KindReads<TRead> {
  readonly current: TRead;
  readonly previous: TRead;
  readonly trend: TRead;
  readonly outcomes: TRead;
}

/** Only the selected figure reads and draws its compared buckets. */
export interface ToolFigureReads<TRead> extends FigureReads<TRead> {
  readonly previousBuckets: TRead;
}

/** Each read of the Tools page, named for what it answers. */
export interface ToolsReads<TRead> {
  readonly figures: Readonly<Record<FigureId, ToolFigureReads<TRead>>>;
  readonly kinds: Readonly<Record<RowKind, KindReads<TRead>>>;
  readonly waits: TRead;
  readonly decisions: TRead;
  readonly attributed: TRead;
  readonly context: TRead;
  readonly contextCost: TRead;
  readonly shellContext: TRead;
  readonly shellContextCost: TRead;
  /** Every call's duration percentiles per chart bucket, which the p95 figure charts. */
  readonly durations: TRead;
}

/**
 * Every query the Tools page reads over `timeWindow`, which its loader starts and its page reads.
 * A compared period's query is skipped (`skipToken`) while nothing is compared, and a bucketed or
 * compared one until the zone is known.
 */
export function toolsPageOptions(
  timeWindow: TimeWindow,
  at: ReadAt,
  { harness }: { harness?: Harness | undefined } = {},
): ToolsReads<MetricOptions> {
  const filter = harness === undefined ? [] : [`harness:${harness}`];
  const scoped = <T extends TableQuery>(query: T): T => ({
    ...query,
    filter: [...query.filter, ...filter],
  });
  const table = (query: TableQuery, order: string) =>
    tableOptions(timeWindow, at, scoped(query), order, "current");
  const figure = (id: FigureId): ToolFigureReads<MetricOptions> => ({
    total: figureOptions(timeWindow, at, id, "total", "current", filter),
    previousTotal: figureOptions(timeWindow, at, id, "total", "previous", filter),
    buckets: figureOptions(timeWindow, at, id, "buckets", "current", filter),
    previousBuckets: figureOptions(timeWindow, at, id, "buckets", "previous", filter),
  });
  const kind = (rowKind: RowKind): KindReads<MetricOptions> => {
    const query = scoped(ROW_QUERIES[rowKind]);
    return {
      current: tableOptions(timeWindow, at, query, query.countValue, "current"),
      previous: tableOptions(timeWindow, at, query, query.countValue, "previous"),
      trend: trendOptions(at, query),
      outcomes: tableOptions(
        timeWindow,
        at,
        { ...query, groupBy: [...query.groupBy, "status"] },
        query.countValue,
        "current",
      ),
    };
  };
  const waits = table(WAITS_QUERY, "wait_count");
  const context = table(CONTEXT_QUERY, "context_tokens");
  return {
    figures: {
      calls: figure("calls"),
      failures: figure("failures"),
      p95: figure("p95"),
      // Their tables' counts add up to the figures' totals, so one read serves both.
      waits: { ...figure("waits"), total: waits },
      context: { ...figure("context"), total: context },
    },
    kinds: {
      builtin: kind("builtin"),
      shell: kind("shell"),
      mcp: kind("mcp"),
      skill: kind("skill"),
      subagent: kind("subagent"),
      hook: kind("hook"),
    },
    waits,
    decisions: table(DECISIONS_QUERY, "wait_count"),
    attributed: table(ATTRIBUTED_QUERY, "cost_estimated"),
    context,
    contextCost: table(CONTEXT_COST_QUERY, "cost_estimated"),
    shellContext: table(SHELL_CONTEXT_QUERY, "context_tokens"),
    shellContextCost: table(SHELL_CONTEXT_COST_QUERY, "cost_estimated"),
    durations: bucketsOptions(timeWindow, at, FIGURE_VALUES.p95.metricId, {
      groupBy: [""],
      filter,
      period: "current",
      mark: "lines",
    }),
  };
}

interface FirstScreen {
  figure?: FigureId | undefined;
  isPreload?: boolean;
}

/** Start the picked chart first. The duration chart has no comparison line. */
function figureReads<TRead>(
  reads: ToolsReads<TRead>,
  { figure: selected = "calls", isPreload = false }: FirstScreen,
): TRead[] {
  const { total, previousTotal, buckets, previousBuckets } = reads.figures[selected];
  const chart = selected === "p95" ? [reads.durations] : [buckets, previousBuckets];
  const opening = [...chart, total, previousTotal];
  if (isPreload) return opening;
  return [
    ...opening,
    // The duration chart and the calls by harness also supply the tiles' trends.
    selected === "p95" ? buckets : reads.durations,
    ...FIGURE_IDS.flatMap((id) => {
      if (id === selected) return [];
      const figure = reads.figures[id];
      return [figure.total, figure.previousTotal, figure.buckets];
    }),
  ];
}

/** The tool rows that supply the filter counts and pinned problems. */
function rankingReads<TRead>(reads: ToolsReads<TRead>): TRead[] {
  return [
    ...ROW_KINDS.flatMap((kind) => {
      const { current, previous } = reads.kinds[kind];
      return [current, previous];
    }),
    reads.attributed,
  ];
}

/** The selected chart and all the page's reads, including columns that start when visible. */
export function readList<TRead>(reads: ToolsReads<TRead>, selected: FigureId): TRead[] {
  return [
    ...figureReads(reads, { figure: selected }),
    ...rankingReads(reads),
    ...ROW_KINDS.flatMap((kind) => {
      const { trend, outcomes } = reads.kinds[kind];
      return [trend, outcomes];
    }),
    reads.decisions,
    reads.contextCost,
    reads.shellContext,
    reads.shellContextCost,
  ];
}

interface PrefetchOptions extends FirstScreen {
  harness?: Harness | undefined;
}

/**
 * On intent, start just the opening figure. Queue the sidebar counts behind the chart even
 * on a cold visit, when its buckets have to wait for the zone. With no sidebar the counts
 * wait for the filter menu or table.
 */
export function prefetchTools(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  at: ReadAt,
  { harness, ...screen }: PrefetchOptions = {},
): void {
  const reads = toolsPageOptions(timeWindow, at, { harness });
  prefetchReads(queryClient, figureReads(reads, screen));
  if (screen.isPreload !== true && at.timeZone !== null && !isBelow("lg")) {
    prefetchReads(queryClient, rankingReads(reads));
  }
}
