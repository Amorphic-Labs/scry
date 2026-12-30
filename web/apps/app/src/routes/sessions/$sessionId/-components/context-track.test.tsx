import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import type { StepDetail } from "@scry/api/model";
import { ContextTrack } from "./context-track";
import { step } from "./session-fixtures";

afterEach(() => {
  cleanup();
});

const SPAN = { startMs: 0, endMs: 100_000 };

const COMPACTION: StepDetail = {
  kind: "compaction",
  trigger: "auto",
  tokens_before: 72_000,
  tokens_after: 31_000,
  is_tokens_after_estimated: false,
};

test("the Context window track names the peak of a session of 200,000 model calls", () => {
  const points = Array.from({ length: 200_000 }, (_, index) => ({
    startMs: index / 2,
    endMs: (index + 1) / 2,
    tokens: index === 7 ? 90_000 : 1000,
  }));
  render(
    <ContextTrack
      points={points}
      compactions={[]}
      windowTokens={null}
      modelColor="red"
      span={SPAN}
      drawn={SPAN}
    />,
  );
  expect(screen.getByText("peak 90.0K")).toBeDefined();
});

test("the Context window track draws a session of 200,000 model calls in at most one level per unit of its width", () => {
  const points = Array.from({ length: 200_000 }, (_, index) => ({
    startMs: index / 2,
    endMs: (index + 1) / 2,
    tokens: 1000 + index,
  }));
  const { container } = render(
    <ContextTrack
      points={points}
      compactions={[]}
      windowTokens={null}
      modelColor="red"
      span={SPAN}
      drawn={SPAN}
    />,
  );
  const path =
    container.querySelector("svg[preserveAspectRatio=none] path")?.getAttribute("d") ?? "";
  // Two points per level, plus the closing corner.
  expect(path.match(/L/g)?.length).toBe(2 * 1000 + 1);
});

test.each([
  { name: "under its peak", peak: 400_000, level: "50%" },
  { name: "at the top over a lower peak", peak: 100_000, level: "0%" },
])("the Context window track draws the model's window $name", ({ peak, level }) => {
  render(
    <ContextTrack
      points={[{ startMs: 0, endMs: 100_000, tokens: peak }]}
      compactions={[]}
      windowTokens={200_000}
      modelColor="red"
      span={SPAN}
      drawn={SPAN}
    />,
  );
  const line = screen.getByTestId("context-window-line");
  expect(line.style.getPropertyValue("--level")).toBe(level);
});

test("a zoomed Context window track draws only the calls and compactions inside it", () => {
  // The fixtures' steps start at 01:00:00 UTC on 2026-11-01.
  const startMs = Date.UTC(2026, 10, 1, 1, 0, 0);
  const { container } = render(
    <ContextTrack
      points={[
        { startMs, endMs: startMs + 10_000, tokens: 90_000 },
        { startMs: startMs + 60_000, endMs: startMs + 70_000, tokens: 1000 },
      ]}
      compactions={[
        step("early", COMPACTION, { startSecond: 20 }),
        step("late", COMPACTION, { startSecond: 65 }),
      ]}
      windowTokens={null}
      modelColor="red"
      span={{ startMs, endMs: startMs + 100_000 }}
      drawn={{ startMs: startMs + 50_000, endMs: startMs + 100_000 }}
    />,
  );
  const path =
    container.querySelector("svg[preserveAspectRatio=none] path")?.getAttribute("d") ?? "";
  // The later call's 10 s of the 50 s drawn, from 200 to 400 of the track's 1000 units.
  expect(path.startsWith("M200,")).toBe(true);
  expect(path.endsWith("L401,36 Z")).toBe(true);
  expect(screen.getAllByText(/^compacted/u)).toHaveLength(1);
});
