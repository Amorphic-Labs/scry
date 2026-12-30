// @vitest-environment node
import type { MetricResponseOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { activityBars, activityShape, busiestHours, hourlyDays } from "./activity-data";

const START = "2026-11-05T00:00:00Z";
const HOUR_MS = 3_600_000;

/** `usage.calls` per hour from `startMs`, cut in `timeZone`, one count per hour of `counts`. */
function hourlyCalls(startMs: number, counts: readonly number[], timeZone: string) {
  const points = counts.map((count, index) => ({
    start: new Date(startMs + index * HOUR_MS).toISOString(),
    samples: 1,
    values: [count],
  }));
  return {
    metric: "usage.calls",
    from: new Date(startMs).toISOString(),
    to: new Date(startMs + counts.length * HOUR_MS).toISOString(),
    bucket: { count: 1, time_zone: timeZone, unit: "hour" },
    dimensions: [],
    values: [
      { name: "calls", description: "", unit: "count", is_additive: false, empty_bucket: "zero" },
    ],
    series: [{ dimensions: [], points }],
    next_page_token: null,
  } satisfies MetricResponseOutput;
}

test("the hourly days sum a measure per hour of the last 7 days, in the buckets' zone", () => {
  // Nine days of hourly counts in Los Angeles' zone, each hour's count its hour of the day.
  const calls = hourlyCalls(
    Date.parse("2026-11-01T07:00:00Z"),
    Array.from({ length: 9 * 24 }, (_, index) => index % 24),
    "America/Los_Angeles",
  );
  const { days, timeZone } = hourlyDays(calls, { measure: "calls" });
  expect(timeZone).toBe("America/Los_Angeles");
  expect(days.map(([day]) => day)).toEqual([
    "3 Tue",
    "4 Wed",
    "5 Thu",
    "6 Fri",
    "7 Sat",
    "8 Sun",
    "9 Mon",
  ]);
  expect(days.every(([, hours]) => hours.length === 24)).toBe(true);
  // Pacific time fell back an hour on Nov 1, so midnight there is 08:00 UTC from then.
  const [, tuesday] = days[0] ?? ["", []];
  expect(tuesday.map((hour) => hour?.value)).toEqual(
    Array.from({ length: 24 }, (_, hour) => (hour + 1) % 24),
  );
});

test("an hour outside the read has no value, which an hour without calls has as 0", () => {
  // The last 24 hours read at 10:00 UTC, the second of them with no call.
  const calls = hourlyCalls(
    Date.parse("2026-11-04T10:00:00Z"),
    Array.from({ length: 24 }, (_, index) => (index === 1 ? 0 : 3)),
    "UTC",
  );
  const { days } = hourlyDays(calls, { measure: "calls" });
  expect(days.map(([day]) => day)).toEqual(["4 Wed", "5 Thu"]);
  const wednesday = days[0]?.[1] ?? [];
  const thursday = days[1]?.[1] ?? [];
  expect(wednesday.map((hour) => hour?.value ?? null)).toEqual([
    ...Array.from({ length: 10 }, () => null),
    ...Array.from({ length: 14 }, (_, index) => (index === 1 ? 0 : 3)),
  ]);
  expect(thursday.map((hour) => hour?.value ?? null)).toEqual([
    ...Array.from({ length: 10 }, () => 3),
    ...Array.from({ length: 14 }, () => null),
  ]);
});

test("the busiest hours are the five with the most calls, the earlier first among equals", () => {
  const counts = [0, 4, 9, 2, 9, 0, 7, 1, 4, 0, 0, 0];
  const calls = hourlyCalls(Date.parse("2026-11-05T00:00:00Z"), counts, "UTC");
  expect(busiestHours(hourlyDays(calls, { measure: "calls" }))).toEqual([
    { label: "5 Thu, 02:00", value: 9 },
    { label: "5 Thu, 04:00", value: 9 },
    { label: "5 Thu, 06:00", value: 7 },
    { label: "5 Thu, 01:00", value: 4 },
    { label: "5 Thu, 08:00", value: 4 },
  ]);
  expect(
    busiestHours(hourlyDays(hourlyCalls(Date.parse(START), [0, 0], "UTC"), { measure: "calls" })),
  ).toEqual([]);
});

test("hourly tokens leave cache reads out", () => {
  const tokens: MetricResponseOutput = {
    metric: "scry.tokens",
    from: START,
    to: "2026-11-05T01:00:00Z",
    bucket: { count: 1, time_zone: "UTC", unit: "hour" },
    dimensions: ["kind"],
    values: [
      { name: "tokens", description: "", unit: "tokens", is_additive: true, empty_bucket: "zero" },
    ],
    series: [
      { dimensions: ["output"], points: [{ start: START, samples: 1, values: [5] }] },
      { dimensions: ["cache_read"], points: [{ start: START, samples: 1, values: [900] }] },
      { dimensions: ["input_uncached"], points: [{ start: START, samples: 1, values: [2] }] },
    ],
    next_page_token: null,
  };
  expect(busiestHours(hourlyDays(tokens, { measure: "tokens" }))).toEqual([
    { label: "5 Thu, 00:00", value: 7 },
  ]);
});

/** `usage.cost_estimated` for one hour, one series per billing kind of `dollars`. */
function hourlyCost(dollars: Readonly<Record<string, number>>): MetricResponseOutput {
  return {
    metric: "usage.cost_estimated",
    from: START,
    to: "2026-11-05T01:00:00Z",
    bucket: { count: 1, time_zone: "UTC", unit: "hour" },
    dimensions: ["billing_kind"],
    values: [
      {
        name: "cost_estimated",
        description: "",
        unit: "count",
        is_additive: true,
        empty_bucket: "zero",
      },
    ],
    series: Object.entries(dollars).map(([kind, value]) => ({
      dimensions: [kind],
      points: [{ start: START, samples: 1, values: [value] }],
    })),
    next_page_token: null,
  };
}

test.each([
  {
    basis: "total",
    value: 16,
    series: [
      ["metered", 1, "spent"],
      ["overflow", 2, "spent"],
      ["included", 4, "plan_value"],
      ["unknown", 9, "unknown"],
    ],
  },
  {
    basis: "spent",
    value: 3,
    series: [
      ["metered", 1, "spent"],
      ["overflow", 2, "spent"],
    ],
  },
  { basis: "plan_value", value: 4, series: [["included", 4, "plan_value"]] },
] as const)(
  "hourly money under $basis adds and stacks only the billing kinds it counts, each its kind of money",
  ({ basis, value, series }) => {
    const cost = hourlyCost({ metered: 1, overflow: 2, included: 4, unknown: 9 });
    const quantity = { measure: "spend", basis } as const;
    expect(busiestHours(hourlyDays(cost, quantity))).toEqual([{ label: "5 Thu, 00:00", value }]);
    expect(
      activityBars(cost, quantity).series.map((line) => [line.id, line.values[0], line.moneyKind]),
    ).toEqual(series);
  },
);

test("a week by the hour draws as lines, a day or two as bars", () => {
  expect(activityShape(7 * 24)).toBe("lines");
  expect(activityShape(48)).toBe("bars");
  expect(activityShape(49)).toBe("lines");
});
