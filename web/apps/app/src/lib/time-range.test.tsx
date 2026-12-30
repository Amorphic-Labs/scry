import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { QueryClient, skipToken } from "@tanstack/react-query";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import {
  chartBucket,
  pairedWindowQueryOptions,
  searchRange,
  timeSearchSchema,
  useTimeWindow,
  windowQueryOptions,
  windowSpans,
} from "./time-range";
import type { ApiSpan, TimeWindow, WindowPeriod } from "./time-range";

function parsedSearch(search: Record<string, unknown>) {
  return timeSearchSchema.parse(search);
}

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const MINUTE_MS = 60_000;
const HOUR_MS = 3_600_000;

test("keeps a preset range and a known comparison", () => {
  expect(parsedSearch({ range: "24h", compare: "week" })).toEqual({
    range: "24h",
    compare: "week",
  });
  expect(parsedSearch({ range: "90d", compare: "previous" })).toEqual({
    range: "90d",
    compare: "previous",
  });
});

test("rewrites a typed range into its canonical form", () => {
  expect(parsedSearch({ range: "last 6 hours" })).toEqual({ range: "6h" });
  expect(parsedSearch({ range: "2 weeks" })).toEqual({ range: "14d" });
  expect(parsedSearch({ range: "90 minutes" })).toEqual({ range: "90m" });
  // Past four digits of days, whole weeks keep the value readable by the parser.
  expect(parsedSearch({ range: "9999w" })).toEqual({ range: "9999w" });
});

test("keeps a custom range as its two ends in UTC, which read back to the same range", () => {
  const { range } = parsedSearch({ range: "2026-10-26 22:00 to 2026-10-27T01:30+01:00" });

  expect(range).toBe("2026-10-26T22:00:00Z/2026-10-27T00:30:00Z");
  expect(searchRange({ range })).toEqual({
    kind: "absolute",
    startMs: Date.UTC(2026, 9, 26, 22),
    durationMs: 2.5 * HOUR_MS,
  });
});

test("drops a range or comparison it can't read, which falls back to the last 7 days", () => {
  const search = parsedSearch({ range: "yesterday-ish", compare: "yesterday" });

  expect(search).toEqual({});
  expect(searchRange(search)).toEqual({ kind: "relative", durationMs: 7 * 24 * HOUR_MS });
  expect(parsedSearch({ range: 24, compare: ["week"] })).toEqual({});
  expect(parsedSearch({ range: "2026-10-27 to 2026-10-26" })).toEqual({});
});

test("keeps a range up to now as its start in UTC and now", () => {
  const { range } = parsedSearch({ range: "2026-10-26 22:00 to now" });

  expect(range).toBe("2026-10-26T22:00:00Z/now");
  expect(searchRange({ range })).toEqual({ kind: "since", startMs: Date.UTC(2026, 9, 26, 22) });
});

const NOW_MS = Date.UTC(2026, 10, 3, 12);

function WindowProbe() {
  const timeWindow = useTimeWindow();
  return (
    <output>
      {JSON.stringify({
        ...timeWindow,
        spans: windowSpans(timeWindow, NOW_MS, chartBucket(timeWindow.range, NOW_MS), "UTC"),
      })}
    </output>
  );
}

async function windowAt(path: string) {
  const router = createRouter({
    routeTree: createRootRoute({ validateSearch: timeSearchSchema, component: WindowProbe }),
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  render(<RouterProvider router={router} />);
  return JSON.parse((await screen.findByRole("status")).textContent) as unknown;
}

test("a custom range reads as its own start and length, with the week before it to compare", async () => {
  const startMs = Date.UTC(2026, 9, 26, 22);

  expect(await windowAt("/?range=2026-10-26T22:00:00Z/2026-10-27T00:30:00Z&compare=week")).toEqual({
    range: { kind: "absolute", startMs, durationMs: 2.5 * HOUR_MS },
    compare: "week",
    spans: {
      startMs,
      durationMs: 2.5 * HOUR_MS,
      compare: "week",
      previous: { startMs: startMs - 7 * 24 * HOUR_MS, durationMs: 2.5 * HOUR_MS },
    },
  });
});

test("a link with a range or comparison it can't read shows the last 7 days against the previous period", async () => {
  expect(await windowAt("/?range=yesterday-ish&compare=sideways")).toEqual({
    range: { kind: "relative", durationMs: 7 * 24 * HOUR_MS },
    compare: "previous",
    spans: {
      startMs: NOW_MS - 7 * 24 * HOUR_MS,
      durationMs: 7 * 24 * HOUR_MS,
      compare: "previous",
      previous: { startMs: NOW_MS - 14 * 24 * HOUR_MS, durationMs: 7 * 24 * HOUR_MS },
    },
  });
});

test("no comparison leaves the window without a previous span", async () => {
  expect(await windowAt("/?range=2026-10-26T22:00:00Z/2026-10-27T00:30:00Z&compare=off")).toEqual({
    range: { kind: "absolute", startMs: Date.UTC(2026, 9, 26, 22), durationMs: 2.5 * HOUR_MS },
    compare: "off",
    spans: {
      startMs: Date.UTC(2026, 9, 26, 22),
      durationMs: 2.5 * HOUR_MS,
      compare: "off",
      previous: null,
    },
  });
});

test("a relative range ends at the moment it is resolved, and by default compares the period just before it", () => {
  const timeWindow = {
    range: { kind: "relative", durationMs: 6 * HOUR_MS },
    compare: "previous",
  } as const;

  const bucket = { count: 15, unit: "minute" } as const;

  expect(windowSpans(timeWindow, NOW_MS, bucket, "UTC")).toEqual({
    startMs: NOW_MS - 6 * HOUR_MS,
    durationMs: 6 * HOUR_MS,
    compare: "previous",
    previous: { startMs: NOW_MS - 12 * HOUR_MS, durationMs: 6 * HOUR_MS },
  });
  expect(windowSpans(timeWindow, NOW_MS + HOUR_MS, bucket, "UTC")).toMatchObject({
    startMs: NOW_MS - 5 * HOUR_MS,
  });
});

test("a range up to now runs from its start to the moment it is resolved", async () => {
  expect(await windowAt("/?range=2026-11-03T09:00:00Z/now&compare=off")).toMatchObject({
    spans: { startMs: Date.UTC(2026, 10, 3, 9), durationMs: 3 * HOUR_MS },
  });
});

/** An endpoint's query options in the generated client's shape, answering with the params it got. */
function spanQueryOptions(params: ApiSpan & { bucket: string; time_zone: string }) {
  return {
    queryKey: ["/api/v0/spans", params] as const,
    queryFn: () => Promise.resolve(params),
  };
}

/** Bucketed query options over `timeWindow`'s `period` at `NOW_MS`, cut in Los Angeles. */
function bucketedOptions(timeWindow: TimeWindow, period: WindowPeriod) {
  return windowQueryOptions(
    timeWindow,
    NOW_MS,
    (span, bucket) => spanQueryOptions({ ...span, bucket, time_zone: "America/Los_Angeles" }),
    { period, timeZone: "America/Los_Angeles" },
  );
}

/**
 * A total's query options over `timeWindow`'s `period` at `NOW_MS`, which send no bucket, compared
 * as a chart cut in Los Angeles.
 */
function totalOptions(timeWindow: TimeWindow, period: WindowPeriod) {
  return windowQueryOptions(
    timeWindow,
    NOW_MS,
    (span) => ({
      queryKey: ["/api/v0/total", span] as const,
      queryFn: () => Promise.resolve(span),
    }),
    { period, timeZone: "America/Los_Angeles" },
  );
}

test("the previous period's query is keyed apart from the range's and fetches the compared span", async () => {
  const timeWindow = { range: { kind: "relative", durationMs: HOUR_MS }, compare: "week" } as const;
  const options = bucketedOptions(timeWindow, "previous");
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);

  expect(options.queryKey).toEqual([
    "/api/v0/spans",
    {
      bucket: "5m",
      time_zone: "America/Los_Angeles",
      range: "1h",
      compare: "week",
      period: "previous",
      shift_time_zone: "America/Los_Angeles",
    },
  ]);
  // A week of Los Angeles clock time back, across the change on 2026-11-01: a week and an hour.
  expect(await new QueryClient().query(options)).toEqual({
    from: new Date(NOW_MS - 2 * HOUR_MS - 7 * 24 * HOUR_MS).toISOString(),
    to: new Date(NOW_MS - HOUR_MS - 7 * 24 * HOUR_MS).toISOString(),
    bucket: "5m",
    time_zone: "America/Los_Angeles",
  });
});

test("an endpoint that names its span otherwise is keyed on the window in place of that span", async () => {
  const timeWindow = { range: { kind: "relative", durationMs: HOUR_MS }, compare: "off" } as const;
  const options = windowQueryOptions(
    timeWindow,
    NOW_MS,
    (span) => {
      const request = { sql: "SELECT 1", range_start: span.from, range_end: span.to };
      return {
        queryKey: ["POST", "/api/v0/query", request] as const,
        queryFn: () => Promise.resolve(request),
      };
    },
    { spanParams: { from: "range_start", to: "range_end" } },
  );
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);

  expect(options.queryKey).toEqual([
    "POST",
    "/api/v0/query",
    { sql: "SELECT 1", range: "1h", bucket: "5m", period: "current" },
  ]);
  expect(await new QueryClient().query(options)).toEqual({
    sql: "SELECT 1",
    range_start: new Date(NOW_MS - HOUR_MS).toISOString(),
    range_end: new Date(NOW_MS).toISOString(),
  });
});

test("the range's key leaves out the comparison, and the compared period's key keeps it", () => {
  const range = { kind: "relative", durationMs: HOUR_MS } as const;
  const keyOf = (compare: "previous" | "week" | "off", period: WindowPeriod) =>
    JSON.stringify(bucketedOptions({ range, compare }, period).queryKey);

  expect(keyOf("previous", "current")).toBe(keyOf("week", "current"));
  expect(keyOf("previous", "current")).toBe(keyOf("off", "current"));
  expect(keyOf("previous", "previous")).not.toBe(keyOf("week", "previous"));
});

test("the key names the bucket and zone the fetch sends", async () => {
  const timeWindow = {
    range: { kind: "relative", durationMs: 50 * HOUR_MS },
    compare: "previous",
  } as const;
  const options = bucketedOptions(timeWindow, "previous");
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);

  const [, keyParams] = options.queryKey;
  const { from, to, ...fetchedParams } = await new QueryClient().query(options);
  expect(keyParams).toMatchObject(fetchedParams);
  expect(fetchedParams).toEqual({ bucket: "4h", time_zone: "America/Los_Angeles" });
  // The previous period starts 13 four-hour buckets of Los Angeles clock time back, 53 real hours
  // across the change on 2026-11-01.
  expect({ from, to }).toEqual({
    from: new Date(NOW_MS - 103 * HOUR_MS).toISOString(),
    to: new Date(NOW_MS - 53 * HOUR_MS).toISOString(),
  });
});

test("a total compares the same period as its chart over a range that isn't a whole number of buckets", async () => {
  const timeWindow = {
    range: { kind: "relative", durationMs: 50 * HOUR_MS },
    compare: "previous",
  } as const;
  const options = totalOptions(timeWindow, "previous");
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);

  // 13 four-hour buckets of Los Angeles clock time back, as the chart's previous period starts.
  expect(await new QueryClient().query(options)).toEqual({
    from: new Date(NOW_MS - 103 * HOUR_MS).toISOString(),
    to: new Date(NOW_MS - 53 * HOUR_MS).toISOString(),
  });
});

/** A range since 3 hours before `NOW_MS`, compared with the period before it. */
const SINCE_WINDOW = {
  range: { kind: "since", startMs: NOW_MS - 3 * HOUR_MS },
  compare: "previous",
} as const;

// Over 12 h 5 min, 12 hours later, a fresh pick would be 1-hour buckets, not the 5 minutes picked
// at NOW_MS.
const SINCE_FETCHED_MS = NOW_MS + 9 * HOUR_MS + 5 * MINUTE_MS;

test("a range since an instant fetches and shifts by the bucket picked at the options' instant, which its key names", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(SINCE_FETCHED_MS);
  const options = bucketedOptions(SINCE_WINDOW, "previous");

  const [, keyParams] = options.queryKey;
  const { from, to, ...fetchedParams } = await new QueryClient().query(options);
  expect(keyParams).toMatchObject({ bucket: "5m" });
  expect(fetchedParams).toEqual({ bucket: "5m", time_zone: "America/Los_Angeles" });
  // The range has grown to 12 h 5 min, a whole number of 5-minute buckets, so the previous period
  // ends where it starts.
  expect({ from, to }).toEqual({
    from: new Date(NOW_MS - 15 * HOUR_MS - 5 * MINUTE_MS).toISOString(),
    to: new Date(NOW_MS - 3 * HOUR_MS).toISOString(),
  });
});

test("a total's key names the chart bucket its compared span is shifted by", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(SINCE_FETCHED_MS);
  const total = totalOptions(SINCE_WINDOW, "previous");
  const buckets = bucketedOptions(SINCE_WINDOW, "previous");

  expect(total.queryKey[1]).toMatchObject({ bucket: "5m" });
  expect(buckets.queryKey[1]).toMatchObject({ bucket: "5m" });
  const queryClient = new QueryClient();
  const [totalSpan, bucketsSpan] = await Promise.all([
    queryClient.query(total),
    queryClient.query(buckets),
  ]);
  expect(totalSpan.from).toBe(bucketsSpan.from);
});

/** The period an absolute range from `startMs` is compared against, with the chart cut in `timeZone`. */
function comparedSpan(
  startMs: number,
  durationMs: number,
  compare: "previous" | "week",
  bucket: Parameters<typeof windowSpans>[2],
  timeZone = "America/Los_Angeles",
) {
  return windowSpans(
    { range: { kind: "absolute", startMs, durationMs }, compare },
    NOW_MS,
    bucket,
    timeZone,
  ).previous;
}

test("a compared period across a fall-back starts on its zone's bucket starts", () => {
  // 2026-11-03 00:00 in Los Angeles, two days after clocks fell back an hour.
  const startMs = Date.UTC(2026, 10, 3, 8);
  const fourHours = { count: 4, unit: "hour" } as const;

  // 52 hours of clock time back: 2026-10-31 20:00 PDT, 53 real hours, on the 4-hour grid, for 50
  // hours of clock time, to 2026-11-02 22:00 PST.
  expect(comparedSpan(startMs, 50 * HOUR_MS, "previous", fourHours)).toEqual({
    startMs: Date.UTC(2026, 10, 1, 3),
    durationMs: 51 * HOUR_MS,
  });
  // A week of clock time back: 2026-10-27 00:00 PDT, a week and an hour.
  expect(comparedSpan(startMs, 50 * HOUR_MS, "week", fourHours)).toEqual({
    startMs: Date.UTC(2026, 9, 27, 7),
    durationMs: 50 * HOUR_MS,
  });
});

test("a compared period across a fall-back ends where the range starts", () => {
  // A day from 2026-11-02 00:00 PST compares the 25-hour day from 2026-11-01 00:00 PDT.
  const startMs = Date.UTC(2026, 10, 2, 8);

  expect(comparedSpan(startMs, 24 * HOUR_MS, "previous", { count: 1, unit: "hour" })).toEqual({
    startMs: Date.UTC(2026, 10, 1, 7),
    durationMs: startMs - Date.UTC(2026, 10, 1, 7),
  });
});

test("a compared period across a spring-forward starts on its zone's bucket starts", () => {
  // 52 hours of clock time back from 2026-03-09 00:00 PDT: 2026-03-06 20:00 PST, 51 real hours, on
  // the 4-hour grid, where an elapsed shift gives 19:00.
  expect(
    comparedSpan(Date.UTC(2026, 2, 9, 7), 50 * HOUR_MS, "previous", { count: 4, unit: "hour" }),
  ).toEqual({ startMs: Date.UTC(2026, 2, 7, 4), durationMs: 49 * HOUR_MS });
});

test("a compared period across a spring-forward ends where the range starts", () => {
  // 2026-03-09 00:00 PDT, the day after clocks sprang forward an hour.
  const startMs = Date.UTC(2026, 2, 9, 7);

  // The day before is 23 hours long, from 2026-03-08 00:00 PST.
  expect(comparedSpan(startMs, 24 * HOUR_MS, "previous", { count: 1, unit: "hour" })).toEqual({
    startMs: Date.UTC(2026, 2, 8, 8),
    durationMs: 23 * HOUR_MS,
  });
  // The week before is an hour short of a week, from 2026-03-02 00:00 PST.
  expect(comparedSpan(startMs, 7 * 24 * HOUR_MS, "week", { count: 4, unit: "hour" })).toEqual({
    startMs: Date.UTC(2026, 2, 2, 8),
    durationMs: 7 * 24 * HOUR_MS - HOUR_MS,
  });
});

test("a compared start in the hour clocks spring past lands before that hour in buckets it skips", () => {
  // Clocks in Los Angeles skip from 02:00 to 03:00 PST on 2026-03-08 (10:00Z). These guard the
  // reading of a skipped start, not the clock shift: an elapsed shift lands on the same instants.

  // An hour from 03:30 PDT compares the hour from 01:30 PST, not the same hour again.
  expect(
    comparedSpan(Date.UTC(2026, 2, 8, 10, 30), HOUR_MS, "previous", { count: 5, unit: "minute" }),
  ).toEqual({ startMs: Date.UTC(2026, 2, 8, 9, 30), durationMs: HOUR_MS });
  // A day from 02:30 PDT the next day compares the day from 01:30 PST, whose first hour bucket
  // lines up with the range's as 03:30 PDT's would not.
  expect(
    comparedSpan(Date.UTC(2026, 2, 9, 9, 30), 24 * HOUR_MS, "previous", { count: 1, unit: "hour" }),
  ).toEqual({ startMs: Date.UTC(2026, 2, 8, 9, 30), durationMs: 24 * HOUR_MS });
});

test("a compared start at a skipped midnight lands at the change in buckets it opens", () => {
  // Clocks in Santiago skip from 2026-09-06 00:00 -04 to 01:00 -03, where its 4-hour bucket starts.
  const startMs = Date.UTC(2026, 8, 13, 3);

  expect(
    comparedSpan(startMs, 7 * 24 * HOUR_MS, "week", { count: 4, unit: "hour" }, "America/Santiago"),
  ).toEqual({ startMs: Date.UTC(2026, 8, 6, 4), durationMs: 7 * 24 * HOUR_MS - HOUR_MS });
});

test("a window with no comparison skips its previous period's query", () => {
  const timeWindow = { range: { kind: "relative", durationMs: HOUR_MS }, compare: "off" } as const;

  const options = bucketedOptions(timeWindow, "previous");

  expect(options.queryFn).toBe(skipToken);
});

/**
 * Query options reading both of `timeWindow`'s spans at `NOW_MS`, cut in `timeZone`, whose params
 * name the range as `from` and `to` and the compared span, if any, as `compared_from` and
 * `compared_to`.
 */
function pairedOptions(timeWindow: TimeWindow, timeZone: string | undefined) {
  return pairedWindowQueryOptions(timeWindow, NOW_MS, timeZone, ({ current, compared }, bucket) => {
    const params = {
      ...current,
      ...(compared === null ? {} : { compared_from: compared.from, compared_to: compared.to }),
      bucket,
    };
    return {
      queryKey: ["/api/v0/pair", params] as const,
      queryFn: () => Promise.resolve(params),
    };
  });
}

test.each(["week", "previous"] as const)(
  "a compact %s comparison includes the skipped hour's earlier start",
  async (compare) => {
    const range = {
      kind: "absolute",
      startMs: Date.parse("2026-03-15T09:30:00Z"),
      durationMs: 168 * HOUR_MS,
    } as const;
    const checkRange = async (mark: "lines" | "compact") => {
      const options = pairedWindowQueryOptions(
        { range, compare },
        NOW_MS,
        "America/Los_Angeles",
        ({ current, compared }, bucket) => ({
          queryKey: ["pair", { ...current, bucket }],
          queryFn: () => Promise.resolve(compared),
        }),
        { mark },
      );
      const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
      expect(await client.query(options)).toEqual({
        from: "2026-03-08T09:30:00.000Z",
        to: "2026-03-15T09:30:00.000Z",
      });
    };
    await Promise.all([checkRange("lines"), checkRange("compact")]);
  },
);

test("one query over both spans fetches the spans each period's own query fetches", async () => {
  const timeWindow = {
    range: { kind: "relative", durationMs: 50 * HOUR_MS },
    compare: "previous",
  } as const;
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);
  const options = pairedOptions(timeWindow, "America/Los_Angeles");

  expect(options.queryKey).toEqual([
    "/api/v0/pair",
    { bucket: "4h", range: "50h", compare: "previous", shift_time_zone: "America/Los_Angeles" },
  ]);
  const queryClient = new QueryClient();
  const current = await queryClient.query(bucketedOptions(timeWindow, "current"));
  const previous = await queryClient.query(bucketedOptions(timeWindow, "previous"));
  expect(await queryClient.query(options)).toEqual({
    from: current.from,
    to: current.to,
    compared_from: previous.from,
    compared_to: previous.to,
    bucket: "4h",
  });
});

test("one query over both spans fetches no compared span with no comparison, and waits for a zone", async () => {
  const timeWindow = { range: { kind: "relative", durationMs: HOUR_MS }, compare: "off" } as const;
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);

  expect(await new QueryClient().query(pairedOptions(timeWindow, "UTC"))).not.toHaveProperty(
    "compared_from",
  );
  expect(pairedOptions(timeWindow, undefined).queryFn).toBe(skipToken);
});

test("a relative range's keys hold no instant, so the same window keys the same later", () => {
  const timeWindow = {
    range: { kind: "relative", durationMs: 24 * HOUR_MS },
    compare: "previous",
  } as const;
  const keyAt = (nowMs: number, period: WindowPeriod) =>
    windowQueryOptions(
      timeWindow,
      nowMs,
      (span, bucket) => spanQueryOptions({ ...span, bucket, time_zone: "UTC" }),
      { period, timeZone: "UTC" },
    ).queryKey;

  for (const period of ["current", "previous"] as const) {
    expect(keyAt(NOW_MS + 7 * HOUR_MS + 13 * MINUTE_MS, period)).toEqual(keyAt(NOW_MS, period));
    expect(JSON.stringify(keyAt(NOW_MS, period))).not.toMatch(/\d{4}-\d{2}-\d{2}T/);
  }
});

test("a range up to now's key names its start and no moving end", () => {
  const timeWindow = {
    range: { kind: "since", startMs: NOW_MS - 3 * HOUR_MS },
    compare: "off",
  } as const;
  const { queryKey } = windowQueryOptions(
    timeWindow,
    NOW_MS,
    (span, bucket) => spanQueryOptions({ ...span, bucket, time_zone: "UTC" }),
    { timeZone: "UTC" },
  );

  expect(queryKey[1]).toMatchObject({ range: "2026-11-03T09:00:00Z/now" });
  expect(JSON.stringify(queryKey).match(/\d{4}-\d{2}-\d{2}T/g)).toHaveLength(1);
});
