import type { MetricResponseOutput } from "@scry/api/model";
import {
  billingKindOf,
  combinedAttributedCost,
  combinedContextCost,
  contextByRow,
  contextCostByRow,
  kindRows,
  programNameOf,
  seriesRows,
} from "./tool-rows";
import type { AttributedCost, RowExtras, ToolRow } from "./tool-rows";

/** The program rows of a shell tool, from its programs' runs over the range, the compared period and 7 days. */
export function programRows(answers: {
  current: MetricResponseOutput;
  previous: MetricResponseOutput | null;
  trend: MetricResponseOutput;
  context: MetricResponseOutput | undefined;
  contextCost: MetricResponseOutput | undefined;
}): ToolRow[] {
  const extras: RowExtras = {
    waits: new Map(),
    deniedWaits: new Map(),
    attributed: new Map(),
    contextTokens: answers.context === undefined ? new Map() : contextByRow(answers.context),
    contextCost:
      answers.contextCost === undefined ? new Map() : contextCostByRow(answers.contextCost),
    outcomes: null,
  };
  return kindRows({ kind: "shell", ...answers }, extras);
}

/** The exit code of runs that report none, which Claude Code's runs that succeeded all do. */
export const NO_EXIT_CODE = "none";

/** How many runs of a program ended with one exit code, `NO_EXIT_CODE` when they report none. */
export interface ExitCodeRuns {
  readonly exitCode: string;
  readonly runCount: number;
}

/** The exit codes of each program's runs, the most runs first, by the program's name. */
export function exitCodesByProgram(response: MetricResponseOutput): Map<string, ExitCodeRuns[]> {
  const byProgram = new Map<string, ExitCodeRuns[]>();
  for (const { dimensions, values } of seriesRows(response)) {
    const name = programNameOf(dimensions);
    const runs = byProgram.get(name) ?? [];
    runs.push({
      exitCode: dimensions.get("exit_code") ?? NO_EXIT_CODE,
      runCount: values.get("run_count") ?? 0,
    });
    byProgram.set(name, runs);
  }
  for (const runs of byProgram.values()) runs.sort((a, b) => b.runCount - a.runCount);
  return byProgram;
}

/** One row of an MCP server's tools table. */
export interface ServerToolRow {
  /** The tool's name, which no two tools of a server share. */
  readonly id: string;
  readonly name: string;
  readonly calls: number | null;
  readonly failures: number | null;
  readonly failureRate: number | null;
  readonly p50Ms: number | null;
  readonly p95Ms: number | null;
  readonly resultBytesP95: number | null;
  /** The context tokens the tool's results added; null when none of its calls was measured. */
  readonly contextTokens: number | null;
  readonly contextCost: ToolRow["contextCost"];
  readonly attributed: AttributedCost | null;
  readonly wait: ToolRow["wait"];
  /** Calls per chart bucket over the last 7 days, oldest first. */
  readonly trend: ReadonlyArray<number | null>;
}

/** The rows of the tools an MCP server has, from their calls, their context and 7-day trend. */
export function serverToolRows(answers: {
  current: MetricResponseOutput;
  trend: MetricResponseOutput;
  context: MetricResponseOutput | undefined;
  contextCost: MetricResponseOutput | undefined;
  attributed: MetricResponseOutput | undefined;
  waits: MetricResponseOutput | undefined;
  server: string;
}): ServerToolRow[] {
  const countIndex = answers.trend.values.findIndex((value) => value.name === "call_count");
  const trends = new Map(
    seriesRows(answers.trend).map(({ dimensions }, index) => [
      dimensions.get("tool") ?? "",
      answers.trend.series[index]?.points.map((point) => point.values[countIndex] ?? null) ?? [],
    ]),
  );
  const contexts = new Map(
    answers.context === undefined
      ? []
      : seriesRows(answers.context)
          // A tool none of whose calls was measured has no context of its own.
          .filter(({ values }) => (values.get("measured_call_count") ?? 0) > 0)
          .map(({ dimensions, values }) => [
            dimensions.get("tool") ?? "",
            values.get("context_tokens") ?? 0,
          ]),
  );
  const costs = new Map<string, NonNullable<ToolRow["contextCost"]>>();
  if (answers.contextCost !== undefined) {
    for (const { dimensions, values } of seriesRows(answers.contextCost)) {
      const tool = dimensions.get("tool") ?? "";
      costs.set(
        tool,
        combinedContextCost(
          costs.get(tool),
          billingKindOf(answers.contextCost, dimensions),
          values,
        ),
      );
    }
  }
  const attributed = new Map<string, AttributedCost>();
  if (answers.attributed !== undefined) {
    for (const { dimensions, values } of seriesRows(answers.attributed)) {
      const tool = dimensions.get("mcp_tool");
      if (tool === null || tool === undefined) continue;
      // Claude Code's transcript names this tool mcp__<server>__<tool>; Codex's bare name stays separate.
      const name = `mcp__${answers.server}__${tool}`;
      const billingKind = billingKindOf(answers.attributed, dimensions);
      attributed.set(name, combinedAttributedCost(attributed.get(name), billingKind, values));
    }
  }
  const waits = new Map(
    answers.waits === undefined
      ? []
      : seriesRows(answers.waits).map(({ dimensions, values }) => [
          dimensions.get("tool") ?? "",
          {
            count: values.get("wait_count") ?? 0,
            ms: values.get("wait_ms") ?? 0,
            p95Ms: values.get("wait_ms_p95") ?? null,
          },
        ]),
  );
  const calls = new Map(
    seriesRows(answers.current).map((row) => [row.dimensions.get("tool") ?? "", row.values]),
  );
  const tools = new Set([
    ...calls.keys(),
    ...contexts.keys(),
    ...costs.keys(),
    ...attributed.keys(),
    ...waits.keys(),
  ]);
  return [...tools].map((tool) => {
    const values = calls.get(tool);
    return {
      id: tool,
      name: tool === "" ? "Unknown tool" : tool,
      calls: values?.get("call_count") ?? null,
      failures: values?.get("failure_count") ?? null,
      failureRate: values?.get("failure_rate") ?? null,
      p50Ms: values?.get("duration_ms_p50") ?? null,
      p95Ms: values?.get("duration_ms_p95") ?? null,
      resultBytesP95: values?.get("result_bytes_p95") ?? null,
      contextTokens: contexts.get(tool) ?? null,
      contextCost: costs.get(tool) ?? null,
      attributed: attributed.get(tool) ?? null,
      wait:
        answers.waits === undefined ? null : (waits.get(tool) ?? { count: 0, ms: 0, p95Ms: null }),
      trend: trends.get(tool) ?? [],
    };
  });
}
