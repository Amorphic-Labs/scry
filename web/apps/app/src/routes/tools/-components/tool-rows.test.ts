// @vitest-environment node
import type { MetricResponseOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { NO_BILLING_AMOUNTS } from "#/lib/billing";
import {
  attributedByRow,
  contextByRow,
  contextCostByRow,
  deniedWaitsByRow,
  kindRows,
  outcomeOf,
  problemsFirst,
  problemsOf,
  waitShare,
  waitsByRow,
} from "./tool-rows";
import type { RowExtras, ToolRow } from "./tool-rows";

const FROM = "2026-11-01T00:00:00Z";

/**
 * A table answer of `metric`: one series per row of `rows`, each its dimension values, values and
 * samples (1 when it names none).
 */
function answer(
  metric: string,
  dimensions: readonly string[],
  values: readonly string[],
  rows: ReadonlyArray<{
    dims: Array<string | null>;
    values: Array<number | null>;
    samples?: number;
  }>,
): MetricResponseOutput {
  return {
    metric,
    bucket: null,
    dimensions: [...dimensions],
    from: FROM,
    to: "2026-11-02T00:00:00Z",
    next_page_token: null,
    values: values.map((name) => ({
      name,
      description: name,
      unit: name === "failure_rate" ? "ratio" : "count",
      empty_bucket: "zero",
      is_additive: true,
    })),
    series: rows.map((row) => ({
      dimensions: row.dims,
      points: [{ start: FROM, samples: row.samples ?? 1, values: row.values }],
    })),
  };
}

const CALL_VALUES = [
  "call_count",
  "failure_count",
  "failure_rate",
  "denied_count",
  "duration_ms_p50",
  "duration_ms_p95",
  "result_bytes_p95",
];

const NO_EXTRAS: RowExtras = {
  waits: new Map(),
  deniedWaits: new Map(),
  attributed: new Map(),
  contextTokens: new Map(),
  contextCost: new Map(),
  outcomes: null,
};

const ROW: ToolRow = {
  id: "builtin:claude-code/Read",
  kind: "builtin",
  name: "Read",
  ref: { kind: "builtin", name: "Read" },
  harness: "claude-code",
  calls: 100,
  failures: 0,
  failureRate: 0,
  denied: 0,
  totalMs: 100,
  p50Ms: 10,
  p95Ms: 20,
  p99Ms: 40,
  executionP50Ms: null,
  executionP95Ms: null,
  executionP99Ms: null,
  permissionCheckP95Ms: null,
  previousP95Ms: 20,
  resultBytesP95: 100,
  wait: { count: 0, ms: 0, p95Ms: null },
  decisions: null,
  outcome: null,
  attributed: null,
  contextTokens: null,
  contextCost: null,
  trend: [],
  problems: [],
};

test("a row fails at 10% of its calls with at least 5 failures, and only then", () => {
  expect(problemsOf({ ...ROW, failures: 10, failureRate: 0.1 })).toEqual([
    { label: "Failing", level: "critical" },
  ]);
  // One bad call of four isn't a pattern.
  expect(problemsOf({ ...ROW, calls: 4, failures: 1, failureRate: 0.25 })).toEqual([]);
  expect(problemsOf({ ...ROW, failures: 9, failureRate: 0.09 })).toEqual([]);
  // Half of the calls failing counts from the fifth failure.
  expect(problemsOf({ ...ROW, calls: 10, failures: 5, failureRate: 0.5 })).toEqual([
    { label: "Failing", level: "critical" },
  ]);
  expect(problemsOf({ ...ROW, calls: 8, failures: 4, failureRate: 0.5 })).toEqual([]);
});

test("a row is slower when its p95 rose by half over the compared period's", () => {
  expect(problemsOf({ ...ROW, p95Ms: 30, previousP95Ms: 20 })).toEqual([
    { label: "Slower", level: "warning" },
  ]);
  expect(problemsOf({ ...ROW, p95Ms: 29, previousP95Ms: 20 })).toEqual([]);
  // Nothing compared, nothing to be slower than.
  expect(problemsOf({ ...ROW, p95Ms: 90, previousP95Ms: null })).toEqual([]);
  // A p95 under a millisecond in both periods hasn't changed, nor has one that reached 1 ms.
  expect(problemsOf({ ...ROW, p95Ms: 0, previousP95Ms: 0 })).toEqual([]);
  expect(problemsOf({ ...ROW, p95Ms: 1, previousP95Ms: 0 })).toEqual([]);
  // One that reached seconds has.
  expect(problemsOf({ ...ROW, p95Ms: 5000, previousP95Ms: 0 })).toEqual([
    { label: "Slower", level: "warning" },
  ]);
  // A doubled p95 counts from the twentieth call.
  expect(problemsOf({ ...ROW, calls: 20, p95Ms: 40, previousP95Ms: 20 })).toEqual([
    { label: "Slower", level: "warning" },
  ]);
  expect(problemsOf({ ...ROW, calls: 19, p95Ms: 40, previousP95Ms: 20 })).toEqual([]);
});

test("denials and large results each flag a row", () => {
  expect(problemsOf({ ...ROW, denied: 10, resultBytesP95: 60_000 })).toEqual([
    { label: "Often denied", level: "warning" },
    { label: "Large results", level: "warning" },
  ]);
});

test("a row is often denied at 10% of its calls with at least 3 denials, and only then", () => {
  expect(problemsOf({ ...ROW, calls: 30, denied: 3 })).toEqual([
    { label: "Often denied", level: "warning" },
  ]);
  // Two denials of ten calls are too few to call a pattern.
  expect(problemsOf({ ...ROW, calls: 10, denied: 2 })).toEqual([]);
  // Three denials of a hundred calls are too small a share.
  expect(problemsOf({ ...ROW, calls: 100, denied: 3 })).toEqual([]);
});

test("rows with a problem come first, critical before warning, then by calls", () => {
  const healthy = { ...ROW, id: "a", calls: 1000 };
  const slower = {
    ...ROW,
    id: "b",
    calls: 50,
    problems: [{ label: "Slower", level: "warning" }],
  } as const;
  const failing = {
    ...ROW,
    id: "c",
    calls: 10,
    problems: [{ label: "Failing", level: "critical" }],
  } as const;
  const busyFailing = { ...failing, id: "d", calls: 20 };
  expect(problemsFirst([healthy, slower, failing, busyFailing]).map((row) => row.id)).toEqual([
    "d",
    "c",
    "b",
    "a",
  ]);
});

test("a kind's rows read their table, the compared period's p95, trend and extras", () => {
  const current = answer("tools.calls", ["harness", "tool"], CALL_VALUES, [
    { dims: ["claude-code", "Bash"], values: [40, 8, 0.2, 1, 100, 3000, 900] },
  ]);
  const previous = answer("tools.calls", ["harness", "tool"], CALL_VALUES, [
    { dims: ["claude-code", "Bash"], values: [30, 0, 0, 0, 100, 1000, 900] },
  ]);
  const trend: MetricResponseOutput = {
    ...answer("tools.calls", ["harness", "tool"], CALL_VALUES, []),
    series: [
      {
        dimensions: ["claude-code", "Bash"],
        points: [3, 5].map((calls) => ({ start: FROM, samples: calls, values: [calls] })),
      },
    ],
  };
  const waits = waitsByRow(
    answer(
      "tools.waits",
      ["harness", "tool", "kind", "mcp_server"],
      ["wait_count", "wait_ms"],
      [
        { dims: ["claude-code", "Bash", "builtin", null], values: [2, 5000] },
        { dims: ["claude-code", "mcp__linear__get", "mcp", "linear"], values: [1, 1000] },
      ],
    ),
  );
  const [bash] = kindRows({ kind: "builtin", current, previous, trend }, { ...NO_EXTRAS, waits });
  expect(bash).toMatchObject({
    id: "builtin:claude-code/Bash",
    name: "Bash",
    harness: "claude-code",
    calls: 40,
    failureRate: 0.2,
    p95Ms: 3000,
    previousP95Ms: 1000,
    wait: { count: 2, ms: 5000 },
    trend: [3, 5],
    problems: [
      { label: "Failing", level: "critical" },
      { label: "Slower", level: "warning" },
    ],
  });
  expect(waits.get("mcp")?.get("linear")).toEqual({ count: 1, ms: 1000, p95Ms: null });
});

test("a missing trend stays distinct from a loaded week without calls", () => {
  const current = answer("tools.calls", ["harness", "tool"], CALL_VALUES, [
    { dims: ["codex", "Read"], values: [10, 0, 0, 0, 10, 20, 30] },
  ]);
  const trendOf = (trend: MetricResponseOutput | null) =>
    kindRows({ kind: "builtin", current, previous: null, trend }, NO_EXTRAS)[0]?.trend;
  expect(trendOf(null)).toBeNull();
  expect(trendOf({ ...current, series: [] })).toEqual([]);
});

test("only built-in tools and MCP servers count waits; a row of another kind has none to show", () => {
  const waits = waitsByRow(
    answer(
      "tools.waits",
      ["harness", "tool", "kind", "mcp_server"],
      ["wait_count", "wait_ms"],
      // A wait on a Claude Code `Agent` call names its tool, not its subagent type.
      [{ dims: ["claude-code", "Agent", "subagent", null], values: [4, 9000] }],
    ),
  );
  const extras = { ...NO_EXTRAS, waits };
  const callRow = (dims: Array<string | null>) =>
    answer("tools.calls", ["subagent_type"], CALL_VALUES, [
      { dims, values: [5, 0, 0, 0, 1, 2, 3] },
    ]);
  const noTrend = answer("tools.calls", [], CALL_VALUES, []);

  const [explore] = kindRows(
    { kind: "subagent", current: callRow(["Explore"]), previous: null, trend: noTrend },
    extras,
  );
  expect(explore?.wait).toBeNull();
  const [read] = kindRows(
    {
      kind: "builtin",
      current: answer("tools.calls", ["harness", "tool"], CALL_VALUES, [
        { dims: ["claude-code", "Read"], values: [5, 0, 0, 0, 1, 2, 3] },
      ]),
      previous: null,
      trend: noTrend,
    },
    extras,
  );
  expect(read?.wait).toEqual({ count: 0, ms: 0, p95Ms: null });
});

test("shell runs name a program by its subcommand, and an unparsed command apart", () => {
  const runs = answer(
    "tools.shell_runs",
    ["program", "subcommand"],
    ["run_count", "call_count", "failure_count"],
    [
      { dims: ["git", "status"], values: [3, 3, 0] },
      { dims: ["jq", null], values: [2, 2, 1] },
      { dims: [null, null], values: [1, 1, 0] },
    ],
  );
  const rows = kindRows(
    { kind: "shell", current: runs, previous: null, trend: { ...runs, series: [] } },
    NO_EXTRAS,
  );
  expect(rows.map((row) => [row.name, row.calls])).toEqual([
    ["git status", 3],
    ["jq", 2],
    ["Unparsed command", 1],
  ]);
});

test("a program counts its runs, as its failures and trend do, not the calls that ran it", () => {
  // Five calls of `jq . a | jq . b` run jq ten times, and each failed run counts.
  const runs = answer(
    "tools.shell_runs",
    ["program", "subcommand"],
    ["run_count", "call_count", "failure_count"],
    [{ dims: ["jq", null], values: [10, 5, 10] }],
  );
  const trend: MetricResponseOutput = {
    ...runs,
    series: [
      {
        dimensions: ["jq", null],
        points: [{ start: FROM, samples: 1, values: [10, 5, 10] }],
      },
    ],
  };
  const [jq] = kindRows({ kind: "shell", current: runs, previous: null, trend }, NO_EXTRAS);
  expect(jq).toMatchObject({ calls: 10, failures: 10, trend: [10] });
});

test("attributed spend adds to each skill, server and subagent type a call names", () => {
  const spend = attributedByRow(
    answer(
      "tools.attributed_cost",
      ["billing_kind", "skill", "mcp_server", "subagent_type"],
      ["cost_estimated", "llm_call_count", "priced_line_count", "unpriced_line_count"],
      [
        { dims: ["metered", "pdf", null, "Explore"], values: [2e9, 1, 2, 0] },
        { dims: ["included", "pdf", null, null], values: [1e9, 1, 1, 0] },
      ],
    ),
  );
  expect(spend.get("skill")?.get("pdf")?.cost.amounts).toEqual({
    ...NO_BILLING_AMOUNTS,
    metered: 2,
    included: 1,
  });
  expect(spend.get("subagent")?.get("Explore")?.cost.amounts).toEqual({
    ...NO_BILLING_AMOUNTS,
    metered: 2,
  });

  const skills = kindRows(
    {
      kind: "skill",
      current: answer("tools.calls", ["skill"], CALL_VALUES, [
        { dims: ["pdf"], values: [5, 0, 0, 0, 1, 2, 3] },
        { dims: ["xlsx"], values: [2, 0, 0, 0, 1, 2, 3] },
        { dims: [null], values: [3, 0, 0, 0, 1, 2, 3] },
      ]),
      previous: null,
      trend: answer("tools.calls", ["skill"], CALL_VALUES, []),
    },
    {
      ...NO_EXTRAS,
      attributed: spend,
      contextTokens: contextByRow(
        answer(
          "tools.context",
          ["harness", "tool", "kind", "mcp_server", "skill", "subagent_type"],
          ["context_tokens", "measured_call_count"],
          [
            { dims: ["claude-code", "Skill", "skill", null, "pdf", null], values: [700, 2] },
            { dims: ["claude-code", "Skill", "skill", null, null, null], values: [0, 1] },
          ],
        ),
      ),
    },
  );
  // A skill's calls, the spend attributed to it and its context tokens are one row; calls naming
  // no skill are one more.
  expect(
    skills.map((row) => [
      row.name,
      row.calls,
      row.attributed?.amounts?.metered ?? null,
      row.contextTokens,
    ]),
  ).toEqual([
    ["pdf", 5, 2, 700],
    ["xlsx", 2, null, null],
    ["Unknown skill", 3, null, 0],
  ]);
});

test("attributed coverage keeps zero, unknown and mixed usage lines separate across billing groups", () => {
  const spend = attributedByRow(
    answer(
      "tools.attributed_cost",
      ["billing_kind", "mcp_server"],
      ["cost_estimated", "llm_call_count", "priced_line_count", "unpriced_line_count"],
      [
        { dims: ["included", "zero"], values: [0, 1, 1, 0] },
        { dims: ["metered", "unknown"], values: [0, 1, 0, 2] },
        // One call can have two priced lines; a second billing group remains unpriced.
        { dims: ["included", "partial"], values: [1e9, 1, 2, 0] },
        { dims: ["metered", "partial"], values: [0, 1, 0, 1] },
      ],
    ),
  ).get("mcp");
  expect(spend?.get("zero")?.cost).toEqual({
    amounts: NO_BILLING_AMOUNTS,
    pricedLineCount: 1,
    unpricedLineCount: 0,
    unpricedKinds: new Set(),
  });
  expect(spend?.get("unknown")?.cost).toEqual({
    amounts: null,
    pricedLineCount: 0,
    unpricedLineCount: 2,
    unpricedKinds: new Set(["metered"]),
  });
  expect(spend?.get("partial")?.cost).toEqual({
    amounts: { ...NO_BILLING_AMOUNTS, included: 1 },
    pricedLineCount: 2,
    unpricedLineCount: 1,
    unpricedKinds: new Set(["metered"]),
  });
});

test("spend attributed to a server or subagent type with no call in the range still shows", () => {
  const spend = attributedByRow(
    answer(
      "tools.attributed_cost",
      ["billing_kind", "skill", "mcp_server", "subagent_type"],
      ["cost_estimated", "llm_call_count", "priced_line_count", "unpriced_line_count"],
      [
        // The `Agent` call that spawned Explore started before the range.
        { dims: ["metered", null, null, "Explore"], values: [2e9, 1, 1, 0] },
        { dims: ["metered", null, "linear", null], values: [1e9, 1, 1, 0] },
        { dims: ["metered", null, "github", null], values: [3e9, 1, 1, 0] },
      ],
    ),
  );
  const noCalls = answer("tools.calls", ["subagent_type"], CALL_VALUES, []);
  const extras = { ...NO_EXTRAS, attributed: spend };

  const [explore] = kindRows(
    { kind: "subagent", current: noCalls, previous: null, trend: noCalls },
    extras,
  );
  expect(explore).toMatchObject({
    id: "subagent:Explore",
    name: "Explore",
    calls: null,
    attributed: {
      amounts: { ...NO_BILLING_AMOUNTS, metered: 2 },
      pricedLineCount: 1,
      unpricedLineCount: 0,
    },
  });

  // A server with calls keeps its one row; one without gets a row of its spend.
  const servers = kindRows(
    {
      kind: "mcp",
      current: answer("tools.calls", ["mcp_server"], CALL_VALUES, [
        { dims: ["github"], values: [5, 0, 0, 0, 1, 2, 3] },
      ]),
      previous: null,
      trend: noCalls,
    },
    extras,
  );
  expect(servers.map((row) => [row.name, row.calls, row.attributed?.amounts?.metered])).toEqual([
    ["github", 5, 3],
    ["linear", null, 1],
  ]);
});

test("context tokens add up per tool call row, and a program or hook row has none of its own", () => {
  const contextTokens = contextByRow(
    answer(
      "tools.context",
      ["harness", "tool", "kind", "mcp_server", "subagent_type"],
      ["context_tokens", "measured_call_count"],
      [
        { dims: ["claude-code", "Read", "builtin", null, null], values: [4000, 3] },
        { dims: ["claude-code", "Glob", "builtin", null, null], values: [0, 2] },
        { dims: ["codex", "exec_command", "builtin", null, null], values: [0, 0] },
        { dims: ["claude-code", "mcp__linear__get", "mcp", "linear", null], values: [300, 1] },
        { dims: ["claude-code", "mcp__linear__list", "mcp", "linear", null], values: [200, 2] },
      ],
    ),
  );
  const extras = { ...NO_EXTRAS, contextTokens };
  const noTrend = answer("tools.calls", [], CALL_VALUES, []);
  const rowOf = (
    kind: "builtin" | "mcp" | "shell" | "hook",
    dimensions: string[],
    dims: string[],
  ) =>
    kindRows(
      {
        kind,
        current: answer("tools.calls", dimensions, CALL_VALUES, [
          { dims, values: [5, 0, 0, 0, 1, 2, 3] },
        ]),
        previous: null,
        trend: noTrend,
      },
      extras,
    )[0];

  expect(rowOf("builtin", ["harness", "tool"], ["claude-code", "Read"])?.contextTokens).toBe(4000);
  // A tool with no measured result has none, unlike one whose results measured 0.
  expect(rowOf("builtin", ["harness", "tool"], ["claude-code", "Glob"])?.contextTokens).toBe(0);
  expect(
    rowOf("builtin", ["harness", "tool"], ["codex", "exec_command"])?.contextTokens,
  ).toBeNull();
  expect(rowOf("builtin", ["harness", "tool"], ["codex", "wait"])?.contextTokens).toBeNull();
  expect(rowOf("mcp", ["mcp_server"], ["linear"])?.contextTokens).toBe(500);
  expect(rowOf("shell", ["program", "subcommand"], ["git", "status"])?.contextTokens).toBeNull();
  expect(rowOf("hook", ["event", "command"], ["PreToolUse", "lint"])?.contextTokens).toBeNull();
});

test("context cost adds up per row and billing kind, and names the billing kinds with no price", () => {
  const contextCost = contextCostByRow(
    answer(
      "tools.context_cost",
      ["billing_kind", "harness", "tool", "kind", "mcp_server"],
      ["cost_estimated", "unpriced_call_count", "measured_call_count"],
      [
        { dims: ["metered", "claude-code", "Read", "builtin", null], values: [2e9, 0, 1] },
        {
          dims: ["included", "claude-code", "Read", "builtin", null],
          values: [5e8, 1, 2],
          samples: 2,
        },
        // One call whose result unpriced calls read before and after its session passed its plan's
        // limit: one record per billing kind.
        { dims: ["included", "codex", "exec", "builtin", null], values: [0, 1, 1] },
        { dims: ["overflow", "codex", "exec", "builtin", null], values: [0, 1, 1] },
        // A priced call whose result cost nothing, and an unpriced one.
        {
          dims: ["unknown", "claude-code", "Grep", "builtin", null],
          values: [0, 1, 2],
          samples: 2,
        },
        {
          dims: ["metered", "claude-code", "mcp__linear__get", "mcp", "linear"],
          values: [1e9, 0, 1],
        },
        {
          dims: ["metered", "claude-code", "mcp__linear__list", "mcp", "linear"],
          values: [5e8, 0, 1],
        },
      ],
    ),
  );
  const extras = { ...NO_EXTRAS, contextCost };
  const rowOf = (kind: "builtin" | "mcp" | "shell", dimensions: string[], dims: string[]) =>
    kindRows(
      {
        kind,
        current: answer("tools.calls", dimensions, CALL_VALUES, [
          { dims, values: [5, 0, 0, 0, 1, 2, 3] },
        ]),
        previous: null,
        trend: answer("tools.calls", [], CALL_VALUES, []),
      },
      extras,
    )[0]?.contextCost;

  expect(rowOf("builtin", ["harness", "tool"], ["claude-code", "Read"])).toEqual({
    amounts: { ...NO_BILLING_AMOUNTS, metered: 2, included: 0.5 },
    unpricedKinds: new Set(["included"]),
  });
  // Results only unpriced calls read cost nothing known: the row has no amounts rather than $0.
  expect(rowOf("builtin", ["harness", "tool"], ["codex", "exec"])).toEqual({
    amounts: null,
    unpricedKinds: new Set(["included", "overflow"]),
  });
  expect(rowOf("builtin", ["harness", "tool"], ["claude-code", "Grep"])).toEqual({
    amounts: NO_BILLING_AMOUNTS,
    unpricedKinds: new Set(["unknown"]),
  });
  expect(rowOf("mcp", ["mcp_server"], ["linear"])?.amounts?.metered).toBe(1.5);
  expect(rowOf("shell", ["program", "subcommand"], ["git", "status"])).toBeNull();
});

test("a built-in tool's waits carry their p95, and an MCP server has none, whether one tool of it waited or several", () => {
  const waits = waitsByRow(
    answer(
      "tools.waits",
      ["harness", "tool", "kind", "mcp_server"],
      ["wait_count", "wait_ms", "wait_ms_p95"],
      [
        { dims: ["claude-code", "Bash", "builtin", null], values: [2, 5000, 4000] },
        { dims: ["claude-code", "mcp__s__read", "mcp", "s"], values: [1, 1000, 1000] },
        { dims: ["claude-code", "mcp__s__write", "mcp", "s"], values: [1, 2000, 2000] },
        { dims: ["claude-code", "mcp__t__only", "mcp", "t"], values: [1, 500, 500] },
      ],
    ),
  );
  expect(waits.get("builtin")?.get("claude-code/Bash")).toEqual({
    count: 2,
    ms: 5000,
    p95Ms: 4000,
  });
  expect(waits.get("mcp")?.get("s")).toEqual({ count: 2, ms: 3000, p95Ms: null });
  // One tool's p95 is not the server's, so a server with a single waiting tool has none either.
  expect(waits.get("mcp")?.get("t")).toEqual({ count: 1, ms: 500, p95Ms: null });
});

test("the share of a row's p95 that is waiting is its waits' p95 over its own, capped at all of it", () => {
  const wait = (p95Ms: number | null, count = 3) => ({ count, ms: 9000, p95Ms });
  expect(waitShare({ wait: wait(2500), p95Ms: 10_000 })).toBe(0.25);
  expect(waitShare({ wait: wait(12_000), p95Ms: 10_000 })).toBe(1);
  expect(waitShare({ wait: wait(null), p95Ms: 10_000 })).toBeNull();
  expect(waitShare({ wait: wait(2500, 0), p95Ms: 10_000 })).toBeNull();
  expect(waitShare({ wait: wait(2500), p95Ms: 0 })).toBeNull();
  expect(waitShare({ wait: null, p95Ms: 10_000 })).toBeNull();
});

test("a row's decisions add up to its calls: unasked, asked and allowed, and denied, whoever denied", () => {
  const current = answer("tools.calls", ["harness", "tool"], CALL_VALUES, [
    // 100 calls, 10 denied: 6 by the person after asking, 4 by a rule.
    { dims: ["claude-code", "Bash"], values: [100, 0, 0, 10, 1, 2, 3] },
    { dims: ["claude-code", "Read"], values: [50, 0, 0, 0, 1, 2, 3] },
  ]);
  const noTrend = answer("tools.calls", [], CALL_VALUES, []);
  const waits = waitsByRow(
    answer(
      "tools.waits",
      ["harness", "tool", "kind", "mcp_server"],
      ["wait_count", "wait_ms", "wait_ms_p95"],
      [{ dims: ["claude-code", "Bash", "builtin", null], values: [26, 100, 10] }],
    ),
  );
  const deniedWaits = deniedWaitsByRow(
    answer(
      "tools.waits",
      ["harness", "tool", "kind", "mcp_server", "permission_decision"],
      ["wait_count"],
      [
        { dims: ["claude-code", "Bash", "builtin", null, "accept"], values: [20] },
        { dims: ["claude-code", "Bash", "builtin", null, "reject"], values: [6] },
      ],
    ),
  );
  const [bash, read] = kindRows(
    { kind: "builtin", current, previous: null, trend: noTrend },
    { ...NO_EXTRAS, waits, deniedWaits },
  );
  expect(bash?.decisions).toEqual({ unasked: 70, asked: 20, denied: 10 });
  expect(read?.decisions).toEqual({ unasked: 50, asked: 0, denied: 0 });
});

test("a wait that ended in a denial makes its call denied, though the harness gave the call another status", () => {
  // Codex's abort ends a wait in a denial, but its call's status is cancelled, not denied, so
  // `denied_count` doesn't hold it.
  const [shell] = kindRows(
    {
      kind: "builtin",
      current: answer("tools.calls", ["harness", "tool"], CALL_VALUES, [
        { dims: ["codex", "shell"], values: [10, 0, 0, 0, 1, 2, 3] },
      ]),
      previous: null,
      trend: answer("tools.calls", [], CALL_VALUES, []),
    },
    {
      ...NO_EXTRAS,
      waits: waitsByRow(
        answer(
          "tools.waits",
          ["harness", "tool", "kind", "mcp_server"],
          ["wait_count", "wait_ms", "wait_ms_p95"],
          [{ dims: ["codex", "shell", "builtin", null], values: [4, 100, 10] }],
        ),
      ),
      deniedWaits: deniedWaitsByRow(
        answer(
          "tools.waits",
          ["harness", "tool", "kind", "mcp_server", "permission_decision"],
          ["wait_count"],
          [
            { dims: ["codex", "shell", "builtin", null, "approved"], values: [3] },
            { dims: ["codex", "shell", "builtin", null, "abort"], values: [1] },
          ],
        ),
      ),
    },
  );
  expect(shell?.decisions).toEqual({ unasked: 6, asked: 3, denied: 1 });
});

test("an aborted wait's call adds to the denied calls a rule denied, as the abort leaves it cancelled", () => {
  // 2 calls denied by a rule, which no wait names, and 1 wait a person aborted (its call is cancelled).
  const [shell] = kindRows(
    {
      kind: "builtin",
      current: answer("tools.calls", ["harness", "tool"], CALL_VALUES, [
        { dims: ["codex", "shell"], values: [10, 0, 0, 2, 1, 2, 3] },
      ]),
      previous: null,
      trend: answer("tools.calls", [], CALL_VALUES, []),
    },
    {
      ...NO_EXTRAS,
      waits: waitsByRow(
        answer(
          "tools.waits",
          ["harness", "tool", "kind", "mcp_server"],
          ["wait_count", "wait_ms", "wait_ms_p95"],
          [{ dims: ["codex", "shell", "builtin", null], values: [1, 100, 10] }],
        ),
      ),
      deniedWaits: deniedWaitsByRow(
        answer(
          "tools.waits",
          ["harness", "tool", "kind", "mcp_server", "permission_decision"],
          ["wait_count"],
          [{ dims: ["codex", "shell", "builtin", null, "abort"], values: [1] }],
        ),
      ),
    },
  );
  expect(shell?.decisions).toEqual({ unasked: 7, asked: 0, denied: 3 });
});

test("a row of a kind whose waits aren't told apart has no decisions", () => {
  const [explore] = kindRows(
    {
      kind: "subagent",
      current: answer("tools.calls", ["subagent_type"], CALL_VALUES, [
        { dims: ["Explore"], values: [5, 0, 0, 2, 1, 2, 3] },
      ]),
      previous: null,
      trend: answer("tools.calls", [], CALL_VALUES, []),
    },
    NO_EXTRAS,
  );
  expect(explore?.decisions).toBeNull();
  expect(explore?.denied).toBe(2);
});

test("a row opens its tool's page unless a dimension that names the tool is missing", () => {
  const current = answer("tools.calls", ["harness", "tool"], CALL_VALUES, [
    { dims: ["claude-code", "Read"], values: [5, 0, 0, 0, 1, 2, 3] },
    { dims: ["claude-code", null], values: [1, 0, 0, 0, 1, 2, 3] },
  ]);
  const rows = kindRows(
    { kind: "builtin", current, previous: null, trend: answer("tools.calls", [], CALL_VALUES, []) },
    NO_EXTRAS,
  );
  expect(rows.map((row) => row.ref)).toEqual([{ kind: "builtin", name: "Read" }, null]);
});

test("subagent rows format raw tags for display while preserving raw ids and page refs", () => {
  const current = answer("tools.calls", ["subagent_type"], CALL_VALUES, [
    { dims: ["general-purpose"], values: [8, 0, 0, 0, 1, 2, 3] },
    { dims: ["code-reviewer"], values: [4, 0, 0, 0, 1, 2, 3] },
    { dims: ["Explore"], values: [3, 0, 0, 0, 1, 2, 3] },
    { dims: [null], values: [1, 0, 0, 0, 1, 2, 3] },
    { dims: [""], values: [1, 0, 0, 0, 1, 2, 3] },
  ]);
  const rows = kindRows(
    {
      kind: "subagent",
      current,
      previous: null,
      trend: answer("tools.calls", [], CALL_VALUES, []),
    },
    NO_EXTRAS,
  );
  expect(rows.map((row) => ({ id: row.id, name: row.name, ref: row.ref }))).toEqual([
    {
      id: "subagent:general-purpose",
      name: "General purpose",
      ref: { kind: "subagent", name: "general-purpose" },
    },
    {
      id: "subagent:code-reviewer",
      name: "Code reviewer",
      ref: { kind: "subagent", name: "code-reviewer" },
    },
    { id: "subagent:Explore", name: "Explore", ref: { kind: "subagent", name: "Explore" } },
    { id: "subagent:", name: "Unknown type", ref: null },
    { id: "subagent:", name: "Unknown type", ref: null },
  ]);
});

test.each([
  ["ok", "succeeded"],
  ["error", "failed"],
  ["denied", "refused"],
  ["cancelled", "cancelled"],
  ["unknown", "unknown"],
  ["timeout", "unknown"],
  ["", "unknown"],
  [null, "unknown"],
] as const)("a call with status %j ended as %s", (status, outcome) => {
  expect(outcomeOf(status)).toBe(outcome);
});
