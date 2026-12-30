// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { OTHER_MODELS_ID, hasSeriesColor } from "./palette";

test.each([
  { colorBy: "harness", id: "claude-code", hasColor: true },
  { colorBy: "harness", id: "codex", hasColor: true },
  { colorBy: "harness", id: "Claude Code", hasColor: false },
  { colorBy: "harness", id: "opus", hasColor: false },
  { colorBy: "model", id: "claude-opus-4", hasColor: true },
  { colorBy: "model", id: "GPT-5", hasColor: true },
  { colorBy: "model", id: "codex", hasColor: true },
  { colorBy: "model", id: "unknown-model", hasColor: false },
  { colorBy: "model", id: "", hasColor: false },
  { colorBy: "model", id: "other", hasColor: false },
  { colorBy: "model", id: OTHER_MODELS_ID, hasColor: true },
] as const)("$colorBy $id has a color of its own: $hasColor", ({ colorBy, id, hasColor }) => {
  expect(hasSeriesColor(colorBy, id)).toBe(hasColor);
});
