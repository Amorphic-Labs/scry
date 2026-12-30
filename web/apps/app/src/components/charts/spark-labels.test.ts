// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { sparkLine } from "./spark-labels";

const HOUR_MS = 3_600_000;

test("a line past 28 points averages neighbours, each point reading its mean", () => {
  const values = Array.from({ length: 56 }, (_, i) => (i % 2 === 0 ? 10 : 20));
  const times = values.map((_, i) => i * HOUR_MS);
  const { series, labels } = sparkLine([{ id: "rate", values }], times, {
    unit: "percent",
    spanMs: 56 * HOUR_MS,
  });
  expect(series[0]?.values).toEqual(Array.from({ length: 28 }, () => 15));
  expect(labels).toHaveLength(28);
  expect(labels[0]).toMatch(/ · 15\.0%$/);
});

test("a point of several series reads their range, and a point none reported says so", () => {
  const { labels } = sparkLine(
    [
      { id: "Read", values: [10, null] },
      { id: "Bash", values: [30, null] },
    ],
    [0, HOUR_MS],
    { unit: "percent", spanMs: 2 * HOUR_MS },
  );
  expect(labels[0]).toMatch(/ · 10\.0%–30\.0%$/);
  expect(labels[1]).toMatch(/ · no value$/);
});
