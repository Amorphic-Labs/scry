// @vitest-environment node
import type { MetricResponseOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { exitCodesByProgram, programRows, serverToolRows } from "./tool-page-rows";

const FROM = "2026-11-01T00:00:00Z";

/** A table answer: one series per row, each its dimension values and the values named. */
function answer(
  dimensions: readonly string[],
  values: readonly string[],
  rows: ReadonlyArray<{
    dims: Array<string | null>;
    values: Array<number | null>;
    samples?: number;
  }>,
): MetricResponseOutput {
  return {
    metric: "tools.test",
    bucket: null,
    dimensions: [...dimensions],
    from: FROM,
    to: "2026-11-02T00:00:00Z",
    next_page_token: null,
    values: values.map((name) => ({
      name,
      description: name,
      unit: "count",
      empty_bucket: "zero",
      is_additive: true,
    })),
    series: rows.map((row) => ({
      dimensions: row.dims,
      points: [{ start: FROM, samples: row.samples ?? 1, values: row.values }],
    })),
  };
}

test("a program's exit codes are grouped by its name, the code with the most runs first, and no code is named", () => {
  const codes = exitCodesByProgram(
    answer(
      ["program", "subcommand", "exit_code"],
      ["run_count"],
      [
        { dims: ["git", "status", "128"], values: [3] },
        { dims: ["git", "status", null], values: [90] },
        { dims: ["git", "diff", "1"], values: [2] },
        { dims: ["rg", null, "1"], values: [7] },
        { dims: [null, null, "127"], values: [5] },
      ],
    ),
  );
  expect(codes.get("git status")).toEqual([
    { exitCode: "none", runCount: 90 },
    { exitCode: "128", runCount: 3 },
  ]);
  expect(codes.get("git diff")).toEqual([{ exitCode: "1", runCount: 2 }]);
  expect(codes.get("rg")).toEqual([{ exitCode: "1", runCount: 7 }]);
  // A command the parser could not read is named as its row names it.
  expect(codes.get("Unparsed command")).toEqual([{ exitCode: "127", runCount: 5 }]);
});

test("a server's tools retain measured cost, reported attribution and permission waits with native identities and unknown coverage", () => {
  const callValues = ["call_count", "failure_count", "failure_rate"];
  const rows = serverToolRows({
    current: answer(["tool"], callValues, [
      { dims: ["mcp__s__read"], values: [10, 1, 0.1] },
      { dims: ["mcp__s__write"], values: [4, 0, 0] },
      { dims: ["mcp__s__free"], values: [1, 0, 0] },
      { dims: ["mcp__s__unknown"], values: [1, 0, 0] },
      { dims: ["read"], values: [2, 0, 0] },
    ]),
    trend: {
      ...answer(["tool"], ["call_count"], []),
      bucket: { count: 1, unit: "day", time_zone: "UTC" },
      series: [
        {
          dimensions: ["mcp__s__read"],
          points: [3, 7].map((calls) => ({ start: FROM, samples: calls, values: [calls] })),
        },
      ],
    },
    context: answer(
      ["tool"],
      ["context_tokens", "measured_call_count"],
      [
        { dims: ["mcp__s__read"], values: [500, 8] },
        // A tool whose calls were all unmeasured adds nothing of its own.
        { dims: ["mcp__s__write"], values: [0, 0] },
        { dims: ["mcp__s__free"], values: [0, 1] },
        { dims: ["mcp__s__unknown"], values: [10, 1] },
      ],
    ),
    contextCost: answer(
      ["tool", "billing_kind"],
      ["cost_estimated", "unpriced_call_count", "measured_call_count"],
      [
        { dims: ["mcp__s__read", "included"], values: [2e9, 0, 8] },
        { dims: ["mcp__s__free", "included"], values: [0, 0, 1] },
        // Coverage comes from the explicit measure, never from unrelated sample metadata.
        { dims: ["mcp__s__unknown", "metered"], values: [0, 1, 1], samples: 50 },
      ],
    ),
    attributed: answer(
      ["mcp_tool", "billing_kind"],
      ["cost_estimated", "priced_line_count", "unpriced_line_count"],
      [
        { dims: ["read", "included"], values: [7.5e8, 2, 0] },
        { dims: ["attributed_only", "metered"], values: [1e9, 1, 1] },
        { dims: [null, "unknown"], values: [9e9, 1, 0] },
      ],
    ),
    waits: answer(
      ["tool"],
      ["wait_count", "wait_ms", "wait_ms_p95"],
      [{ dims: ["mcp__s__read"], values: [2, 3000, 2000] }],
    ),
    server: "s",
  });
  expect(rows).toMatchObject([
    {
      id: "mcp__s__read",
      calls: 10,
      failureRate: 0.1,
      contextTokens: 500,
      trend: [3, 7],
      contextCost: { amounts: { included: 2 } },
      attributed: { amounts: { included: 0.75 }, pricedLineCount: 2, unpricedLineCount: 0 },
      wait: { count: 2, ms: 3000, p95Ms: 2000 },
    },
    {
      id: "mcp__s__write",
      calls: 4,
      contextTokens: null,
      trend: [],
      contextCost: null,
      attributed: null,
      wait: { count: 0, ms: 0 },
    },
    {
      id: "mcp__s__free",
      contextTokens: 0,
      contextCost: { amounts: { included: 0 }, unpricedKinds: new Set() },
    },
    { id: "mcp__s__unknown", contextCost: { amounts: null, unpricedKinds: new Set(["metered"]) } },
    { id: "read", attributed: null },
    {
      id: "mcp__s__attributed_only",
      calls: null,
      attributed: { amounts: { metered: 1 }, pricedLineCount: 1, unpricedLineCount: 1 },
      contextTokens: null,
    },
  ]);
});

test("program rows retain overlapping shared measures and distinguish measured zero from unavailable context", () => {
  const rows = programRows({
    current: answer(
      ["program", "subcommand"],
      ["run_count"],
      [
        { dims: ["git", "status"], values: [2] },
        { dims: ["rg", null], values: [3] },
        { dims: ["zero", null], values: [1] },
        { dims: ["missing", null], values: [1] },
      ],
    ),
    previous: null,
    trend: answer(["program", "subcommand"], ["run_count"], []),
    context: {
      ...answer(
        ["program", "subcommand"],
        ["context_tokens", "measured_call_count"],
        [
          { dims: ["git", "status"], values: [120, 1] },
          { dims: ["rg", null], values: [120, 1] },
          { dims: ["zero", null], values: [0, 1] },
          { dims: ["missing", null], values: [0, 0] },
        ],
      ),
      metric: "tools.shell_context",
    },
    contextCost: {
      ...answer(
        ["billing_kind", "program", "subcommand"],
        ["cost_estimated", "unpriced_call_count", "measured_call_count"],
        [
          { dims: ["included", "git", "status"], values: [1000, 0, 1] },
          { dims: ["included", "rg", null], values: [1000, 0, 1] },
          { dims: ["unknown", "zero", null], values: [0, 1, 1] },
        ],
      ),
      metric: "tools.shell_context_cost",
    },
  });
  expect(rows.find((row) => row.name === "git status")).toMatchObject({
    calls: 2,
    contextTokens: 120,
    contextCost: { amounts: { included: 1e-6 } },
  });
  expect(rows.find((row) => row.name === "rg")).toMatchObject({
    calls: 3,
    contextTokens: 120,
    contextCost: { amounts: { included: 1e-6 } },
  });
  expect(rows.find((row) => row.name === "zero")).toMatchObject({
    contextTokens: 0,
    contextCost: { amounts: null, unpricedKinds: new Set(["unknown"]) },
  });
  expect(rows.find((row) => row.name === "missing")).toMatchObject({
    contextTokens: null,
    contextCost: null,
  });
});
