// @vitest-environment node
import type { TimelineStep } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { BASH, TURN, step } from "./session-fixtures";
import { stepChildren } from "./session-steps";
import {
  OVERVIEW_COLUMNS,
  OVERVIEW_LANE_MAX,
  laneRuns,
  overviewLanes,
  stepAt,
} from "./timeline-overview";

// The fixtures' steps start at 01:00:00 UTC on 2026-11-01.
const START_MS = Date.UTC(2026, 10, 1, 1, 0, 0);

// A lane of 100 s from the fixtures' start.
const SPAN = { startMs: START_MS, endMs: START_MS + 100_000 };

const TOOL = { className: "bg-tool", color: "" };
const FAILED = { className: "bg-critical", color: "" };

test("each step's lane is its depth, and steps past the last lane share it", () => {
  const steps: TimelineStep[] = [
    step("turn", TURN, { durationSeconds: 10 }),
    step("a", BASH, { turnId: "turn" }),
    step("b", BASH, { turnId: "turn", parentId: "a" }),
    step("c", BASH, { turnId: "turn", parentId: "b" }),
    step("d", BASH, { turnId: "turn", parentId: "c" }),
    step("e", BASH, { turnId: "turn", parentId: "d" }),
  ];
  const lanes = overviewLanes(steps, stepChildren(steps));
  expect(lanes).toHaveLength(OVERVIEW_LANE_MAX);
  expect(lanes.map((lane) => lane.map((inLane) => inLane.id))).toEqual([
    ["turn"],
    ["a"],
    ["b"],
    ["c", "d", "e"],
  ]);
});

test("a lane draws one run per stretch of one fill, and a failure overwrites what it overlaps", () => {
  const steps = [
    step("first", BASH, { startSecond: 0, durationSeconds: 50 }),
    step("second", BASH, { startSecond: 50, durationSeconds: 25 }),
    step("failed", BASH, { startSecond: 10, durationSeconds: 10, status: "error" }),
  ];
  const runs = laneRuns(steps, SPAN, null, (inLane) => (inLane.status === "error" ? FAILED : TOOL));
  const column = (fraction: number) => fraction * OVERVIEW_COLUMNS;
  expect(runs).toEqual([
    { start: 0, end: column(0.1), fill: TOOL },
    { start: column(0.1), end: column(0.2), fill: FAILED },
    { start: column(0.2), end: column(0.75), fill: TOOL },
  ]);
});

test("a step shorter than a column, or with no end, still takes one column", () => {
  const runs = laneRuns(
    [step("open", BASH, { startSecond: 50, durationSeconds: null })],
    SPAN,
    null,
    () => TOOL,
  );
  expect(runs).toEqual([
    { start: OVERVIEW_COLUMNS / 2, end: OVERVIEW_COLUMNS / 2 + 1, fill: TOOL },
  ]);
});

test("a step that starts at the span's end takes the last column", () => {
  const runs = laneRuns(
    [step("stop", BASH, { startSecond: 100, durationSeconds: 0 })],
    SPAN,
    null,
    () => TOOL,
  );
  expect(runs).toEqual([{ start: OVERVIEW_COLUMNS - 1, end: OVERVIEW_COLUMNS, fill: TOOL }]);
});

test.each([
  { name: "the step running then", atSecond: 5, picked: "early" },
  { name: "the step starting nearest after a gap", atSecond: 60, picked: "late" },
  { name: "the step ending nearest after a gap", atSecond: 55, picked: "early" },
  { name: "a failure painted over the step it overlaps", atSecond: 25, picked: "failed" },
  { name: "the step beside a failure that has ended", atSecond: 35, picked: "early" },
])("a click jumps to $name", ({ atSecond, picked }) => {
  const lane = [
    step("early", BASH, { startSecond: 0, durationSeconds: 50 }),
    step("failed", BASH, { startSecond: 20, durationSeconds: 10, status: "error" }),
    step("late", BASH, { startSecond: 62, durationSeconds: 10 }),
  ];
  expect(stepAt(lane, SPAN, START_MS + atSecond * 1000, null)?.id).toBe(picked);
});

// A lane of 1,000 s, so a column is 2.5 s and a step of a second or two fills one.
const WIDE_SPAN = { startMs: START_MS, endMs: START_MS + 1_000_000 };

// A failure of a second between two steps: the strip paints column 32 (80-82.5 s) red.
const SHORT_FAILURE = [
  step("early", BASH, { startSecond: 0, durationSeconds: 80 }),
  step("failed", BASH, { startSecond: 81, durationSeconds: 1, status: "error" }),
  step("late", BASH, { startSecond: 82, durationSeconds: 118 }),
];

test.each([
  {
    name: "a later step painted over the one it overlaps",
    lane: [
      step("early", BASH, { startSecond: 0, durationSeconds: 50 }),
      step("later", BASH, { startSecond: 20, durationSeconds: 20 }),
    ],
    atMs: 30_000,
    picked: "later",
  },
  {
    name: "a failure shorter than a column, clicked in its column before it starts",
    lane: SHORT_FAILURE,
    atMs: 80_500,
    picked: "failed",
  },
  {
    name: "a failure shorter than a column, clicked in its column after it ends",
    lane: SHORT_FAILURE,
    atMs: 82_200,
    picked: "failed",
  },
  {
    name: "the step painted in the next column past a failure",
    lane: SHORT_FAILURE,
    atMs: 83_000,
    picked: "late",
  },
])("a click jumps to the step drawn in its column: $name", ({ lane, atMs, picked }) => {
  expect(stepAt(lane, WIDE_SPAN, START_MS + atMs, null)?.id).toBe(picked);
});

test("a click on an empty lane jumps nowhere", () => {
  expect(stepAt([], SPAN, START_MS, null)).toBeUndefined();
});
