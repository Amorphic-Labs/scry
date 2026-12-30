// @vitest-environment node
import { expect, test } from "vite-plus/test";
import {
  bucketEndMs,
  bucketParam,
  bucketPhrase,
  chartBucket,
  inRangePhrase,
  nominalSpanMs,
  parseTimeRange,
  pointEndMs,
  rangePhrase,
  windowSpans,
} from "./time-range";
import type { Compare, TimeRange } from "./time-range";

const NOW_MS = Date.UTC(2026, 9, 27, 12, 0);
const HOUR_MS = 3_600_000;
const inUtc = { nowMs: NOW_MS, timeZone: "UTC" };

test("reads a typed duration in any of its spellings", () => {
  expect(parseTimeRange("last 6h", inUtc)).toEqual({ kind: "relative", durationMs: 6 * HOUR_MS });
  expect(parseTimeRange("  Last 6 hours ", inUtc)).toEqual({
    kind: "relative",
    durationMs: 6 * HOUR_MS,
  });
  expect(parseTimeRange("15m", inUtc)).toEqual({ kind: "relative", durationMs: 15 * 60_000 });
  expect(parseTimeRange("90d", inUtc)).toEqual({ kind: "relative", durationMs: 90 * 24 * HOUR_MS });
  expect(parseTimeRange("2 weeks", inUtc)).toEqual({
    kind: "relative",
    durationMs: 14 * 24 * HOUR_MS,
  });
});

test("reads two dates as a fixed range, in the reader's time zone when they carry no offset", () => {
  expect(parseTimeRange("2026-10-26 22:00 to 2026-10-27 01:30", inUtc)).toEqual({
    kind: "absolute",
    startMs: Date.UTC(2026, 9, 26, 22, 0),
    durationMs: 3.5 * HOUR_MS,
  });
  // Los Angeles keeps daylight time (UTC-7) until November 1, 2026.
  expect(
    parseTimeRange("2026-10-26 to 2026-10-27", { nowMs: NOW_MS, timeZone: "America/Los_Angeles" }),
  ).toEqual({ kind: "absolute", startMs: Date.UTC(2026, 9, 26, 7, 0), durationMs: 24 * HOUR_MS });
});

test("reads a date up to now as a range that keeps following now", () => {
  expect(parseTimeRange("2026-10-27T10:00Z/now", inUtc)).toEqual({
    kind: "since",
    startMs: Date.UTC(2026, 9, 27, 10, 0),
  });
  expect(parseTimeRange("2026-10-27 10:00 to now", inUtc)).toEqual({
    kind: "since",
    startMs: Date.UTC(2026, 9, 27, 10, 0),
  });
  // A start after now names nothing yet.
  expect(parseTimeRange("2026-10-27 13:00 to now", inUtc)).toBeNull();
});

test("reads a wall time a daylight-saving change skips as the same time past the change", () => {
  // New York's clocks jump from 02:00 EST to 03:00 EDT on March 8, 2026, so 02:30 never shows;
  // it reads as 03:30 EDT, 07:30 UTC.
  const inNewYork = { nowMs: NOW_MS, timeZone: "America/New_York" };
  expect(parseTimeRange("2026-03-08 02:30 to 2026-03-08 05:00", inNewYork)).toEqual({
    kind: "absolute",
    startMs: Date.UTC(2026, 2, 8, 7, 30),
    durationMs: 1.5 * HOUR_MS,
  });
  // Berlin's clocks jump from 02:00 CET to 03:00 CEST on March 29, 2026.
  const inBerlin = { nowMs: NOW_MS, timeZone: "Europe/Berlin" };
  expect(parseTimeRange("2026-03-29 02:30 to 2026-03-29 04:00", inBerlin)).toEqual({
    kind: "absolute",
    startMs: Date.UTC(2026, 2, 29, 1, 30),
    durationMs: 0.5 * HOUR_MS,
  });
});

test("reads an ISO 8601 interval with offsets", () => {
  expect(parseTimeRange("2026-10-27T10:00+02:00/2026-10-27T10:00Z", inUtc)).toEqual({
    kind: "absolute",
    startMs: Date.UTC(2026, 9, 27, 8, 0),
    durationMs: 2 * HOUR_MS,
  });
});

test("rejects text that names no range, or a range that is empty or runs backwards", () => {
  for (const text of [
    "",
    "last",
    "0h",
    "6y",
    "2026-13-01 to 2026-13-02",
    "2026-02-30 to 2026-03-01",
    "2026-10-27 25:00 to now",
    "2026-10-27 to 2026-10-26",
    "now to now",
    "now to 2026-10-28",
    "2026-10-27T00:00+25:00/2026-10-28",
    "2026-10-27T00:00+01:99/2026-10-28",
    "2026-10-27T00:00-24:00/2026-10-28",
    "2026-10-26 to 2026-10-27 to 2026-10-28",
  ]) {
    expect(parseTimeRange(text, inUtc), text).toBeNull();
  }
});

test("names a range in words for text beside its data", () => {
  expect(rangePhrase({ kind: "relative", durationMs: 7 * 24 * HOUR_MS }, "UTC")).toBe(
    "last 7 days",
  );
  expect(rangePhrase({ kind: "relative", durationMs: 24 * HOUR_MS }, "UTC")).toBe("last 24 hours");
  expect(rangePhrase({ kind: "relative", durationMs: 15 * 60_000 }, "UTC")).toBe("last 15 minutes");
  expect(rangePhrase({ kind: "since", startMs: NOW_MS }, "UTC")).toBe("since Oct 27, 12:00");
  expect(rangePhrase({ kind: "absolute", startMs: NOW_MS, durationMs: 2 * HOUR_MS }, "UTC")).toBe(
    "Oct 27, 12:00\u2009–\u200914:00",
  );
});

test("names a range in words that follow a noun, for each kind of range", () => {
  expect(inRangePhrase({ kind: "relative", durationMs: 24 * HOUR_MS }, "UTC")).toBe(
    "in the last 24 hours",
  );
  expect(inRangePhrase({ kind: "since", startMs: NOW_MS }, "UTC")).toBe("since Oct 27, 12:00");
  expect(inRangePhrase({ kind: "absolute", startMs: NOW_MS, durationMs: 2 * HOUR_MS }, "UTC")).toBe(
    "from Oct 27, 12:00\u2009–\u200914:00",
  );
});

test("names a bucket in words, singular for one unit", () => {
  expect(bucketPhrase({ count: 4, unit: "hour" })).toBe("per 4 hours");
  expect(bucketPhrase({ count: 1, unit: "hour" })).toBe("per hour");
  expect(bucketPhrase({ count: 1, unit: "day" })).toBe("per day");
  expect(bucketPhrase({ count: 1, unit: "week" })).toBe("per week");
  expect(bucketPhrase({ count: 15, unit: "minute" })).toBe("per 15 minutes");
});

test("ends a day or week bucket at a later midnight in the bucket's zone, across daylight saving", () => {
  const end = (start: string, count: number, unit: "day" | "week", timeZone: string) =>
    new Date(bucketEndMs(Date.parse(start), { count, unit, time_zone: timeZone })).toISOString();
  // Los Angeles falls back on 2026-11-01, so that day lasts 25 hours.
  expect(end("2026-11-01T07:00:00Z", 1, "day", "America/Los_Angeles")).toBe(
    "2026-11-02T08:00:00.000Z",
  );
  // New York springs forward on 2026-03-08, so that day lasts 23 hours.
  expect(end("2026-03-08T05:00:00Z", 1, "day", "America/New_York")).toBe(
    "2026-03-09T04:00:00.000Z",
  );
  expect(end("2026-11-01T00:00:00Z", 1, "day", "UTC")).toBe("2026-11-02T00:00:00.000Z");
  expect(end("2026-10-26T07:00:00Z", 2, "week", "America/Los_Angeles")).toBe(
    "2026-11-09T08:00:00.000Z",
  );
});

// Each end is the next start ClickHouse 26.3's `toStartOfInterval` cuts after the bucket's own.
test.each([
  // Single hours an hour apart, the hour a fall-back repeats included, and minutes from the epoch.
  ["2026-11-01T08:00:00Z", 1, "hour", "America/Los_Angeles", "2026-11-01T09:00:00Z"],
  ["2026-11-01T05:00:00Z", 1, "hour", "America/New_York", "2026-11-01T06:00:00Z"],
  ["2026-11-01T06:15:00Z", 15, "minute", "America/New_York", "2026-11-01T06:30:00Z"],
  ["2026-11-01T08:45:00Z", 15, "minute", "America/Los_Angeles", "2026-11-01T09:00:00Z"],
  ["2026-01-01T18:00:00Z", 30, "minute", "Asia/Kathmandu", "2026-01-01T18:30:00Z"],
  ["2026-11-01T00:00:00Z", 4, "hour", "UTC", "2026-11-01T04:00:00Z"],
  // Hours of a count from local midnight, in a zone 45 minutes off the hour.
  ["2026-01-01T18:15:00Z", 3, "hour", "Asia/Kathmandu", "2026-01-01T21:15:00Z"],
  // A fall-back lengthens a bucket to the hour's one showing, or its first showing.
  ["2026-11-01T07:00:00Z", 2, "hour", "America/Los_Angeles", "2026-11-01T10:00:00Z"],
  ["2026-10-24T22:00:00Z", 2, "hour", "Europe/Berlin", "2026-10-25T00:00:00Z"],
  ["2026-10-25T00:00:00Z", 2, "hour", "Europe/Berlin", "2026-10-25T03:00:00Z"],
  ["2026-04-04T13:00:00Z", 2, "hour", "Australia/Lord_Howe", "2026-04-04T15:30:00Z"],
  // A spring-forward ends a bucket where the clocks jump, by one hour or by two past the next.
  ["2026-03-08T08:00:00Z", 2, "hour", "America/Los_Angeles", "2026-03-08T10:00:00Z"],
  ["2026-03-29T00:00:00Z", 2, "hour", "Antarctica/Troll", "2026-03-29T01:00:00Z"],
  // Hours and minutes counted from local midnight end there: Lord Howe after its 30-minute
  // fall-back, and Monrovia on 1972-01-07, whose day ended 44.5 minutes short.
  ["2026-04-05T13:00:00Z", 1, "hour", "Australia/Lord_Howe", "2026-04-05T13:30:00Z"],
  ["1972-01-07T23:44:30Z", 1, "hour", "Africa/Monrovia", "1972-01-08T00:00:00Z"],
  ["1972-01-07T23:59:30Z", 1, "minute", "Africa/Monrovia", "1972-01-08T00:00:00Z"],
] as const)(
  "ends the bucket from %s of %d %s in %s at %s, whatever zone the runner is in",
  (start, count, unit, timeZone, end) => {
    // The runner's own zone repeats an hour on 2026-11-01, where a wall-clock sum would go wrong.
    const runnerZone = process.env["TZ"];
    process.env["TZ"] = "America/New_York";
    try {
      expect(new Date("2026-11-01T06:15:00Z").getHours()).toBe(1);
      const endMs = bucketEndMs(Date.parse(start), { count, unit, time_zone: timeZone });
      expect(new Date(endMs).toISOString()).toBe(new Date(end).toISOString());
    } finally {
      if (runnerZone === undefined) {
        delete process.env["TZ"];
      } else {
        process.env["TZ"] = runnerZone;
      }
    }
  },
);

test("measures a bucket's span outside a change by its count of fixed units", () => {
  const span = (count: number, unit: "minute" | "hour" | "day" | "week") =>
    nominalSpanMs({ count, unit });
  expect(span(15, "minute")).toBe(15 * 60_000);
  expect(span(2, "hour")).toBe(2 * HOUR_MS);
  expect(span(1, "day")).toBe(24 * HOUR_MS);
  expect(span(2, "week")).toBe(14 * 24 * HOUR_MS);
});

test("ends a point at the next point's start, and the last at its bucket's end", () => {
  // Los Angeles falls back on 2026-11-01: its 2h buckets start at 00:00 PDT, then 02:00 PST,
  // three hours later.
  const bucket = { count: 2, unit: "hour", time_zone: "America/Los_Angeles" } as const;
  const times = ["2026-11-01T07:00:00Z", "2026-11-01T10:00:00Z", "2026-11-01T12:00:00Z"].map(
    (time) => Date.parse(time),
  );
  const ends = times.map((_, i) => new Date(pointEndMs(times, i, bucket)).toISOString());
  expect(ends).toEqual([
    "2026-11-01T10:00:00.000Z",
    "2026-11-01T12:00:00.000Z",
    "2026-11-01T14:00:00.000Z",
  ]);
  const day = { count: 1, unit: "day", time_zone: "America/Los_Angeles" } as const;
  const only = (start: string, onlyBucket: typeof bucket | typeof day) =>
    new Date(pointEndMs([Date.parse(start)], 0, onlyBucket)).toISOString();
  expect(only("2026-11-01T07:00:00Z", day)).toBe("2026-11-02T08:00:00.000Z");
  // A series over 07:00Z to 09:30Z has one point, whose bucket ClickHouse ends at 02:00 PST.
  expect(only("2026-11-01T07:00:00Z", bucket)).toBe("2026-11-01T10:00:00.000Z");
});

test.each<{ range: TimeRange; nowMs: number; bucket: string }>([
  { range: { kind: "relative", durationMs: 30 * 60_000 }, nowMs: NOW_MS, bucket: "1m" },
  { range: { kind: "relative", durationMs: HOUR_MS }, nowMs: NOW_MS, bucket: "5m" },
  { range: { kind: "relative", durationMs: 24 * HOUR_MS }, nowMs: NOW_MS, bucket: "1h" },
  { range: { kind: "relative", durationMs: 7 * 24 * HOUR_MS }, nowMs: NOW_MS, bucket: "4h" },
  { range: { kind: "relative", durationMs: 30 * 24 * HOUR_MS }, nowMs: NOW_MS, bucket: "1d" },
  { range: { kind: "relative", durationMs: 365 * 24 * HOUR_MS }, nowMs: NOW_MS, bucket: "1w" },
  {
    range: { kind: "absolute", startMs: NOW_MS - 100 * HOUR_MS, durationMs: 50 * HOUR_MS },
    nowMs: NOW_MS,
    bucket: "4h",
  },
  { range: { kind: "since", startMs: NOW_MS - 3 * HOUR_MS }, nowMs: NOW_MS, bucket: "5m" },
  {
    range: { kind: "since", startMs: NOW_MS - 3 * HOUR_MS },
    nowMs: NOW_MS + 9 * HOUR_MS,
    bucket: "15m",
  },
])(
  "cuts a $range.kind range into at most 48 of the finest calendar buckets: $bucket",
  ({ range, nowMs, bucket }) => {
    expect(bucketParam(chartBucket(range, nowMs))).toBe(bucket);
  },
);

test("compact model charts leave room for each point while a one-hour view still reads by minute", () => {
  const week: TimeRange = { kind: "relative", durationMs: 7 * 24 * HOUR_MS };
  const hour: TimeRange = { kind: "relative", durationMs: HOUR_MS };
  expect(bucketParam(chartBucket(week, NOW_MS, { mark: "lines" }))).toBe("1h");
  expect(bucketParam(chartBucket(week, NOW_MS, { mark: "compact" }))).toBe("4h");
  expect(bucketParam(chartBucket(hour, NOW_MS, { mark: "compact" }))).toBe("1m");
});

test("a custom chart link compares the same period on a phone and a desktop", () => {
  // Rounding 61 hours up to a four-hour boundary would move the comparison three hours earlier.
  const timeWindow = {
    range: { kind: "relative", durationMs: 61 * HOUR_MS },
    compare: "previous",
  } as const;
  const previous = (mark: "compact" | "lines") =>
    windowSpans(timeWindow, NOW_MS, chartBucket(timeWindow.range, NOW_MS, { mark }), "UTC")
      .previous;
  expect(previous("compact")).toEqual(previous("lines"));
});

test.each<{ hours: number; compare: Compare; shiftHours: number | null }>([
  // 13 four-hour buckets, two hours past the range's own 50.
  { hours: 50, compare: "previous", shiftHours: 52 },
  // 48 one-hour buckets: a whole number, so the length itself.
  { hours: 48, compare: "previous", shiftHours: 48 },
  { hours: 50, compare: "week", shiftHours: 7 * 24 },
  { hours: 50, compare: "off", shiftHours: null },
])(
  "compares $hours hours against the period $shiftHours hours back ($compare)",
  ({ hours, compare, shiftHours }) => {
    const timeWindow = {
      range: { kind: "relative", durationMs: hours * HOUR_MS },
      compare,
    } as const;
    const spans = windowSpans(timeWindow, NOW_MS, chartBucket(timeWindow.range, NOW_MS), "UTC");
    expect(spans.previous).toEqual(
      shiftHours === null
        ? null
        : { startMs: spans.startMs - shiftHours * HOUR_MS, durationMs: hours * HOUR_MS },
    );
  },
);
