// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { attributedFilter, scopeOf } from "./tool-page-queries";

test("a built-in tool and an MCP server filter their calls by kind and name, and have waits and context", () => {
  expect(scopeOf({ kind: "builtin", name: "Bash" })).toMatchObject({
    calls: { metricId: "tools.calls" },
    filter: ["kind:builtin", "tool:Bash"],
    hasWaits: true,
    hasContext: true,
  });
  expect(scopeOf({ kind: "mcp", name: "linear" })).toMatchObject({
    filter: ["kind:mcp", "mcp_server:linear"],
    hasWaits: true,
    hasContext: true,
  });
});

test("a skill and a subagent type have context but no permission waits", () => {
  expect(scopeOf({ kind: "skill", name: "pr" })).toMatchObject({
    filter: ["kind:skill", "skill:pr"],
    hasWaits: false,
    hasContext: true,
  });
  expect(scopeOf({ kind: "subagent", name: "Explore" })).toMatchObject({
    filter: ["kind:subagent", "subagent_type:Explore"],
    hasWaits: false,
    hasContext: true,
  });
});

test("a program filters by its name's first word and, when it has one, its subcommand", () => {
  expect(scopeOf({ kind: "shell", name: "git status" })).toMatchObject({
    calls: { metricId: "tools.shell_runs", countValue: "run_count" },
    filter: ["program:git", "subcommand:status"],
    hasWaits: false,
    hasContext: true,
  });
  expect(scopeOf({ kind: "shell", name: "rg" }).filter).toEqual(["program:rg"]);
});

test("a hook filters by its event and its command, which may hold colons", () => {
  expect(scopeOf({ kind: "hook", name: "PreToolUse: scry hook --a=b:c" })).toMatchObject({
    calls: { metricId: "tools.hook_runs" },
    filter: ["event:PreToolUse", "command:scry hook --a=b:c"],
    hasContext: false,
  });
});

test.each([
  [{ kind: "skill", name: "pr" }, "skill:pr"],
  [{ kind: "mcp", name: "linear" }, "mcp_server:linear"],
  [{ kind: "subagent", name: "Explore" }, "subagent_type:Explore"],
  [{ kind: "builtin", name: "Bash" }, null],
  [{ kind: "shell", name: "git status" }, null],
  [{ kind: "hook", name: "Stop" }, null],
] as const)("%j's attributed spend is read by %j", (ref, filter) => {
  expect(attributedFilter(ref)).toBe(filter);
});
