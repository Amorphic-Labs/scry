// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { parseToolId, toolId } from "./tool-ref";

test("a tool's id reads back as the tool it names", () => {
  expect(parseToolId(toolId({ kind: "builtin", name: "Bash" }))).toEqual({
    kind: "builtin",
    name: "Bash",
  });
  // A hook's name holds colons of its own; only the first one ends the kind.
  expect(parseToolId("hook:PreToolUse: scry hook --flag=a:b")).toEqual({
    kind: "hook",
    name: "PreToolUse: scry hook --flag=a:b",
  });
});

test("an id with an unknown kind or no name names no tool", () => {
  expect(parseToolId("bogus:Bash")).toBeNull();
  expect(parseToolId("builtin:")).toBeNull();
  expect(parseToolId("Bash")).toBeNull();
  // Without a colon, a kind plus one more character isn't a kind and a name.
  expect(parseToolId("mcpX")).toBeNull();
  expect(parseToolId("builtinX")).toBeNull();
  expect(parseToolId("")).toBeNull();
});
