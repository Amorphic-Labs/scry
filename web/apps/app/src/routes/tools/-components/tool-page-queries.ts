import { skipToken } from "@tanstack/react-query";
import type { QueryClient } from "@tanstack/react-query";
import { metricPagesQueryOptions } from "#/lib/metric-pages";
import { bucketsOptions, periodOptions, prefetchReads } from "#/lib/metric-reads";
import type { FigureReads, MetricOptions, ReadAt } from "#/lib/metric-reads";
import type { TimeWindow } from "#/lib/time-range";
import { ROW_QUERIES, TREND_WINDOW, tableOptions, trendOptions } from "./tool-queries";
import type { TableQuery } from "./tool-queries";
import type { ToolRef } from "./tool-ref";

/** Where a tool's own records are read, and which of the other metrics name them. */
export interface ToolScope {
  /** The metric of the tool's calls (a program's runs, a hook's runs) and the value counting them. */
  readonly calls: { readonly metricId: string; readonly countValue: string };
  /** The filter that keeps the tool's records in `calls`' metric and in the call metrics. */
  readonly filter: readonly string[];
  /** Whether `tools.waits` names the tool's permission waits: built-in tools and MCP servers. */
  readonly hasWaits: boolean;
  /** Whether the call or shared-program metrics measure the enclosing calls' results. */
  readonly hasContext: boolean;
}

/** The two words a name joins: a program and its subcommand, or a hook's event and its command. */
export function splitAt(name: string, separator: string): [string, string | null] {
  const index = name.indexOf(separator);
  return index === -1 ? [name, null] : [name.slice(0, index), name.slice(index + separator.length)];
}

/** The scope of the tool `ref` names, from the dimensions its row's name was made of. */
export function scopeOf({ kind, name }: ToolRef): ToolScope {
  switch (kind) {
    case "builtin":
      return {
        calls: ROW_QUERIES.builtin,
        filter: ["kind:builtin", `tool:${name}`],
        hasWaits: true,
        hasContext: true,
      };
    case "shell": {
      const [program, subcommand] = splitAt(name, " ");
      return {
        calls: ROW_QUERIES.shell,
        filter: [
          `program:${program}`,
          ...(subcommand === null ? [] : [`subcommand:${subcommand}`]),
        ],
        hasWaits: false,
        hasContext: true,
      };
    }
    case "mcp":
      return {
        calls: ROW_QUERIES.mcp,
        filter: ["kind:mcp", `mcp_server:${name}`],
        hasWaits: true,
        hasContext: true,
      };
    case "skill":
      return {
        calls: ROW_QUERIES.skill,
        filter: ["kind:skill", `skill:${name}`],
        hasWaits: false,
        hasContext: true,
      };
    case "subagent":
      return {
        calls: ROW_QUERIES.subagent,
        filter: ["kind:subagent", `subagent_type:${name}`],
        hasWaits: false,
        hasContext: true,
      };
    case "hook": {
      const [event, command] = splitAt(name, ": ");
      return {
        calls: ROW_QUERIES.hook,
        filter: [`event:${event}`, ...(command === null ? [] : [`command:${command}`])],
        hasWaits: false,
        hasContext: false,
      };
    }
    default: {
      const unknown: never = kind;
      throw new Error(`cannot scope a tool of kind ${String(unknown)}`);
    }
  }
}

/** The metric a figure reads, its filter, and whether its money splits by billing kind. */
interface ReadSource {
  readonly metricId: string;
  readonly filter: readonly string[];
  /** Whether the metric's money splits by billing kind, which a total and a chart both group by. */
  readonly splitsMoney: boolean;
}

/** The metrics a tool's figures read; null for one the tool lacks, whose figures aren't shown. */
interface ToolSources {
  readonly calls: ReadSource;
  readonly waits: ReadSource | null;
  readonly context: ReadSource | null;
  readonly cost: ReadSource | null;
}

/** The sources of `scope`'s figures: calls, failure rate and p95 all read the calls' own answer. */
function sourcesOf(scope: ToolScope): ToolSources {
  const { filter } = scope;
  const isProgram = scope.calls.metricId === "tools.shell_runs";
  return {
    calls: { metricId: scope.calls.metricId, filter, splitsMoney: false },
    waits: scope.hasWaits
      ? { metricId: "tools.waits", filter: [...filter, "wait_kind:permission"], splitsMoney: false }
      : null,
    context: scope.hasContext
      ? {
          metricId: isProgram ? "tools.shell_context" : "tools.context",
          filter,
          splitsMoney: false,
        }
      : null,
    cost: scope.hasContext
      ? {
          metricId: isProgram ? "tools.shell_context_cost" : "tools.context_cost",
          filter,
          splitsMoney: true,
        }
      : null,
  };
}

/** A source's reads over the range and the compared period: its totals and its chart per harness. */
export interface SourceReads<TRead> extends FigureReads<TRead> {
  /** The chart's compared period, read once the figure is selected. */
  readonly previousBuckets: TRead;
}

function sourceReads(
  timeWindow: TimeWindow,
  at: ReadAt,
  { metricId, filter, splitsMoney }: ReadSource,
): SourceReads<MetricOptions> {
  const total = (period: "current" | "previous") =>
    periodOptions(
      timeWindow,
      at,
      (span) =>
        metricPagesQueryOptions(metricId, {
          ...span,
          group_by: splitsMoney ? ["billing_kind"] : [""],
          filter: [...filter],
        }),
      period,
    );
  const buckets = (period: "current" | "previous") =>
    bucketsOptions(timeWindow, at, metricId, {
      groupBy: splitsMoney ? ["harness", "billing_kind"] : ["harness"],
      filter,
      period,
    });
  return {
    total: total("current"),
    previousTotal: total("previous"),
    buckets: buckets("current"),
    previousBuckets: buckets("previous"),
  };
}

/**
 * Each read of a tool's page, named for what it answers. A source the tool's metrics lack is
 * skipped (`skipToken`), so the page calls the same hooks for every tool.
 */
export interface ToolPageReads<TRead> {
  /** The tool's calls by harness and category: which harnesses ran it, and what it does. */
  readonly identity: TRead;
  /** The tool's calls over the last 7 days, which with `identity` say whether the tool exists. */
  readonly recent: TRead;
  readonly calls: SourceReads<TRead>;
  readonly waits: SourceReads<TRead>;
  readonly context: SourceReads<TRead>;
  readonly cost: SourceReads<TRead>;
  /** The tool's calls per chart bucket over every harness, for a rate's or percentile's trend. */
  readonly wholeCalls: TRead;
  /** The spend the harness attributes to the tool, per billing kind; skipped for a kind it never names. */
  readonly attributed: TRead;
}

/** The filter that names `ref` in `tools.attributed_cost`, or null for a kind it never names. */
export function attributedFilter({ kind, name }: ToolRef): string | null {
  switch (kind) {
    case "skill":
      return `skill:${name}`;
    case "mcp":
      return `mcp_server:${name}`;
    case "subagent":
      return `subagent_type:${name}`;
    case "builtin":
    case "hook":
    case "shell":
      return null;
    default: {
      const unknown: never = kind;
      throw new Error(`cannot name the attributed spend of tool kind ${String(unknown)}`);
    }
  }
}

/** `reads` that never fetch, for a metric the tool lacks. */
function skipped(reads: SourceReads<MetricOptions>): SourceReads<MetricOptions> {
  const skip = (options: MetricOptions): MetricOptions => ({ ...options, queryFn: skipToken });
  return {
    total: skip(reads.total),
    previousTotal: skip(reads.previousTotal),
    buckets: skip(reads.buckets),
    previousBuckets: skip(reads.previousBuckets),
  };
}

/**
 * Every read the tool `ref`'s page makes of its figures, over `timeWindow`: its identity, the last
 * 7 days (a tool with no calls in either, and no attributed spend in the range, is unknown), and
 * one source per figure metric.
 */
export function toolPageOptions(
  ref: ToolRef,
  timeWindow: TimeWindow,
  at: ReadAt,
): ToolPageReads<MetricOptions> {
  const scope = scopeOf(ref);
  const sources = sourcesOf(scope);
  const { metricId } = scope.calls;
  const count = (groupBy: readonly string[], window: TimeWindow): MetricOptions =>
    periodOptions(
      window,
      at,
      (span) =>
        metricPagesQueryOptions(metricId, {
          ...span,
          group_by: [...groupBy],
          filter: [...scope.filter],
        }),
      "current",
    );
  const calls = sourceReads(timeWindow, at, sources.calls);
  const named = attributedFilter(ref);
  const attributed = tableOptions(
    timeWindow,
    at,
    {
      metricId: "tools.attributed_cost",
      groupBy: ["billing_kind"],
      filter: named === null ? [] : [named],
    },
    "cost_estimated",
    "current",
  );
  return {
    // A category only the call metric has, which says whether a built-in tool runs shell commands.
    identity: count(metricId === "tools.calls" ? ["harness", "category"] : ["harness"], timeWindow),
    recent: count([""], TREND_WINDOW),
    calls,
    wholeCalls: bucketsOptions(timeWindow, at, metricId, {
      groupBy: [""],
      filter: [...scope.filter],
      period: "current",
      // The rate's and percentile's sparklines are lines.
      mark: "lines",
    }),
    waits: sources.waits === null ? skipped(calls) : sourceReads(timeWindow, at, sources.waits),
    context:
      sources.context === null ? skipped(calls) : sourceReads(timeWindow, at, sources.context),
    cost: sources.cost === null ? skipped(calls) : sourceReads(timeWindow, at, sources.cost),
    attributed: named === null ? { ...attributed, queryFn: skipToken } : attributed,
  };
}

/** The reads the page's first screen needs at once: the header's identity, and each figure's total and chart. */
function firstScreenReads(reads: ToolPageReads<MetricOptions>): MetricOptions[] {
  return [
    reads.identity,
    reads.attributed,
    ...[reads.calls, reads.waits, reads.context, reads.cost].flatMap((source) => [
      source.total,
      source.previousTotal,
      source.buckets,
    ]),
  ];
}

/** Starts the first screen's reads without awaiting them (web/STYLE.md Router 7). */
export function prefetchToolPage(
  queryClient: QueryClient,
  reads: ToolPageReads<MetricOptions>,
): void {
  prefetchReads(queryClient, firstScreenReads(reads));
}

/** What a shell tool's Programs table reads: each program's calls, the previous period, trend, exit codes. */
export interface ProgramReads<TRead> {
  readonly current: TRead;
  readonly previous: TRead;
  readonly trend: TRead;
  readonly exitCodes: TRead;
  readonly context: TRead;
  readonly contextCost: TRead;
}

/** Parsed programs and shared call measures for `tool` in its `harnesses`, over the page's range. */
export function programOptions(
  timeWindow: TimeWindow,
  at: ReadAt,
  harnesses: readonly string[],
  tool: string,
): ProgramReads<MetricOptions> {
  const query = {
    ...ROW_QUERIES.shell,
    filter: [...harnesses.map((harness) => `harness:${harness}`), `tool:${tool}`],
  };
  const exits: TableQuery = { ...query, groupBy: ["program", "subcommand", "exit_code"] };
  return {
    current: tableOptions(timeWindow, at, query, query.countValue, "current"),
    previous: tableOptions(timeWindow, at, query, query.countValue, "previous"),
    trend: trendOptions(at, query),
    exitCodes: tableOptions(timeWindow, at, exits, query.countValue, "current"),
    context: tableOptions(
      timeWindow,
      at,
      { ...query, metricId: "tools.shell_context" },
      "context_tokens",
      "current",
    ),
    contextCost: tableOptions(
      timeWindow,
      at,
      {
        ...query,
        metricId: "tools.shell_context_cost",
        groupBy: ["billing_kind", ...query.groupBy],
      },
      "cost_estimated",
      "current",
    ),
  };
}

/** What an MCP server's tools table reads: each tool's calls, trend and context. */
export interface ServerToolReads<TRead> {
  readonly current: TRead;
  readonly trend: TRead;
  readonly context: TRead;
  readonly contextCost: TRead;
  readonly attributed: TRead;
  readonly waits: TRead;
}

/** The tools table's reads, over the tools of the MCP server `server`. */
export function serverToolOptions(
  timeWindow: TimeWindow,
  at: ReadAt,
  server: string,
): ServerToolReads<MetricOptions> {
  const { filter } = scopeOf({ kind: "mcp", name: server });
  const calls = { ...ROW_QUERIES.mcp, groupBy: ["tool"], filter };
  const context: TableQuery = { metricId: "tools.context", groupBy: ["tool"], filter };
  return {
    current: tableOptions(timeWindow, at, calls, calls.countValue, "current"),
    trend: trendOptions(at, calls),
    context: tableOptions(timeWindow, at, context, "context_tokens", "current"),
    contextCost: tableOptions(
      timeWindow,
      at,
      { metricId: "tools.context_cost", groupBy: ["billing_kind", "tool"], filter },
      "cost_estimated",
      "current",
    ),
    attributed: tableOptions(
      timeWindow,
      at,
      {
        metricId: "tools.attributed_cost",
        groupBy: ["billing_kind", "mcp_tool"],
        filter: [`mcp_server:${server}`],
      },
      "cost_estimated",
      "current",
    ),
    waits: tableOptions(
      timeWindow,
      at,
      { metricId: "tools.waits", groupBy: ["tool"], filter: [...filter, "wait_kind:permission"] },
      "wait_count",
      "current",
    ),
  };
}
