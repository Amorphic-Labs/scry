// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { isHarness } from "./harness";

test.each([
  ["claude-code", true],
  ["codex", true],
  ["antigravity", true],
  ["grok-build", true],
  ["grok", false],
  ["cursor", false],
  ["gemini-cli", false],
  ["Codex", false],
  ["", false],
  ["__proto__", false],
])("%j is a harness scry reads: %s", (id, expected) => {
  expect(isHarness(id)).toBe(expected);
});
