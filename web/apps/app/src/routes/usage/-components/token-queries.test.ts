// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { bucketsOptions } from "#/lib/metric-reads";
import { DAY_MS, HOUR_MS } from "#/lib/time-range";
import type { TimeRange, TimeWindow } from "#/lib/time-range";
import { activityOptions, calendarRange, lastDaysRange } from "./token-queries";

/** The last 7 calendar days of `range` in the zone, as Activity by hour reads them. */
function heatmapRange(range: TimeRange, nowMs: number, timeZone: string): TimeRange {
  return lastDaysRange(range, nowMs, { days: 7, timeZone });
}

// 04:00 on Sunday Nov 8 in Los Angeles, a week after its clocks fell back.
const NOW_MS = Date.parse("2026-11-08T12:00:00Z");
const ZONE = "America/Los_Angeles";
// Midnight there six days before today, which starts the heatmap's seven days.
const FIRST_DAY_MS = Date.parse("2026-11-02T08:00:00Z");

test("the heatmap reads 7 whole days in the zone up to now, or the whole range when shorter", () => {
  expect(heatmapRange({ kind: "relative", durationMs: 30 * DAY_MS }, NOW_MS, ZONE)).toEqual({
    kind: "since",
    startMs: FIRST_DAY_MS,
  });
  // A week back from now starts partway through a day, which the heatmap's rows would drop.
  expect(heatmapRange({ kind: "relative", durationMs: 7 * DAY_MS }, NOW_MS, ZONE)).toEqual({
    kind: "since",
    startMs: FIRST_DAY_MS,
  });
  expect(heatmapRange({ kind: "relative", durationMs: DAY_MS }, NOW_MS, ZONE)).toEqual({
    kind: "relative",
    durationMs: DAY_MS,
  });
  expect(heatmapRange({ kind: "since", startMs: NOW_MS - 10 * DAY_MS }, NOW_MS, ZONE)).toEqual({
    kind: "since",
    startMs: FIRST_DAY_MS,
  });
  const recent = { kind: "since", startMs: NOW_MS - 2 * DAY_MS } as const;
  expect(heatmapRange(recent, NOW_MS, ZONE)).toEqual(recent);
});

test("a past range's heatmap reads its last 7 whole days in the zone", () => {
  // The range ends at 05:00 on Oct 29 in Los Angeles, so its days start at midnight on Oct 23.
  const endMs = NOW_MS - 10 * DAY_MS;
  const firstDayMs = Date.parse("2026-10-23T07:00:00Z");
  expect(
    heatmapRange(
      { kind: "absolute", startMs: NOW_MS - 20 * DAY_MS, durationMs: 10 * DAY_MS },
      NOW_MS,
      ZONE,
    ),
  ).toEqual({ kind: "absolute", startMs: firstDayMs, durationMs: endMs - firstDayMs });
});

test("a range that ends after now has its heatmap end now", () => {
  const startMs = Date.parse("2026-11-01T07:00:00Z");
  expect(
    heatmapRange({ kind: "absolute", startMs, durationMs: 30 * DAY_MS }, NOW_MS, ZONE),
  ).toEqual({ kind: "absolute", startMs: FIRST_DAY_MS, durationMs: 6 * DAY_MS + 4 * HOUR_MS });
});

test("the heatmap's hourly read keys apart from a read of its span in the chart's bucket", () => {
  const timeWindow: TimeWindow = {
    range: { kind: "relative", durationMs: 30 * DAY_MS },
    compare: "off",
  };
  const at = { nowMs: NOW_MS, timeZone: ZONE };
  const callsByHour = activityOptions(timeWindow, at, "calls");
  // The heatmap's 7 days are cut into 4-hour buckets on a chart.
  const charted = bucketsOptions(
    { ...timeWindow, range: { kind: "since", startMs: FIRST_DAY_MS } },
    at,
    "usage.calls",
    { groupBy: [""], filter: [], period: "current" },
  );
  expect(callsByHour.queryKey).toContainEqual(expect.objectContaining({ bucket: "1h" }));
  expect(charted.queryKey).toContainEqual(expect.objectContaining({ bucket: "4h" }));
  expect(callsByHour.queryKey).not.toEqual(charted.queryKey);
});

test("the token calendar reads 12 whole weeks from Monday up to now, whatever the range's start", () => {
  // Sunday Nov 8 in Los Angeles: its week began on Monday Nov 2, eleven weeks after Aug 17.
  expect(calendarRange({ kind: "relative", durationMs: DAY_MS }, NOW_MS, ZONE)).toEqual({
    kind: "since",
    startMs: Date.parse("2026-08-17T07:00:00Z"),
  });
});
