// @vitest-environment node
import type { MetricResponseOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { callTree, outcomeCounts } from "./call-map";

const FROM = "2026-11-01T00:00:00Z";

/** A `tools.calls` answer with one series per kind, tool, lead program and status. */
function calls(
  rows: ReadonlyArray<
    readonly [kind: string, tool: string, program: string | null, status: string, count: number]
  >,
): MetricResponseOutput {
  return {
    metric: "tools.calls",
    bucket: null,
    dimensions: ["kind", "tool", "status", "lead_program"],
    from: FROM,
    to: "2026-11-02T00:00:00Z",
    next_page_token: null,
    values: [
      {
        name: "call_count",
        description: "Calls",
        unit: "count",
        empty_bucket: "zero",
        is_additive: true,
      },
    ],
    series: rows.map(([kind, tool, program, status, count]) => ({
      dimensions: [kind, tool, status, program],
      points: [{ start: FROM, samples: 1, values: [count] }],
    })),
  };
}

test("calls become kinds, tools and outcomes, a shell tool's through its lead programs", () => {
  const root = callTree(
    calls([
      ["builtin", "Read", null, "ok", 5],
      ["builtin", "Read", null, "error", 2],
      ["builtin", "Bash", "git", "ok", 3],
      ["builtin", "Bash", "git", "denied", 1],
      ["builtin", "Bash", "rg", "cancelled", 4],
      ["mcp", "linear", null, "other", 6],
    ]),
  );
  expect(root.label).toBe("Every call");
  const [builtin, mcp] = root.children ?? [];
  expect(builtin?.note).toBe("2 tools");
  const [read, bash] = builtin?.children ?? [];
  expect(read?.children?.map((leaf) => [leaf.label, leaf.value])).toEqual([
    ["Succeeded", 5],
    ["Failed", 2],
  ]);
  expect(bash?.children?.map((program) => program.label)).toEqual(["git", "rg"]);
  expect(bash?.children?.[0]?.children?.map((leaf) => [leaf.label, leaf.value])).toEqual([
    ["Succeeded", 3],
    ["Refused", 1],
  ]);
  // A status the table doesn't name reads as no outcome.
  expect(mcp?.children?.[0]?.children?.map((leaf) => [leaf.label, leaf.value])).toEqual([
    ["No outcome", 6],
  ]);
});

test("a call's outcomes add up under a tool, a program or the whole map", () => {
  const root = callTree(
    calls([
      ["builtin", "Read", null, "ok", 5],
      ["builtin", "Bash", "git", "ok", 3],
      ["builtin", "Bash", "git", "error", 2],
      ["builtin", "Bash", "rg", "ok", 4],
    ]),
  );
  expect([...outcomeCounts(root)]).toEqual([
    ["succeeded", 12],
    ["failed", 2],
  ]);
  const bash = root.children?.[0]?.children?.find((tool) => tool.label === "Bash");
  expect([...(bash === undefined ? [] : outcomeCounts(bash))]).toEqual([
    ["succeeded", 7],
    ["failed", 2],
  ]);
});
