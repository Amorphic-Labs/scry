// @vitest-environment node
import { describe, expect, test } from "vite-plus/test";
import {
  formatAxisBytes,
  formatAxisDuration,
  formatBytes,
  formatAxisMoney,
  formatAxisMoment,
  formatAxisMultiple,
  formatAxisTime,
  formatAxisTokenRate,
  formatCompactDuration,
  formatCompactMoney,
  formatCount,
  formatDateTime,
  formatDuration,
  formatSentenceDuration,
  formatMoney,
  formatPercent,
  formatPoints,
  formatShare,
  formatTooltipTime,
  formatValue,
} from "./format";

test.each([
  [1.31, "$1.31"],
  [0, "$0.00"],
  [0.004, "<$0.01"],
  [0.005, "$0.01"],
  [1234.5, "$1,234.50"],
])("money %d reads %s", (dollars, shown) => {
  expect(formatMoney(dollars)).toBe(shown);
});

test.each([
  [341.71, "$341.71"],
  [999.99, "$999.99"],
  [9_999.99, "$10K"],
  [12_840, "$12.8K"],
  [128_400, "$128K"],
  [1_284_903.17, "$1.28M"],
  [2_500_000_000, "$2.5B"],
])("compact money %d reads %s", (dollars, shown) => {
  expect(formatCompactMoney(dollars)).toBe(shown);
});

test.each([
  [0, "0"],
  [340, "340"],
  [999.4, "999"],
  [999.6, "1,000"],
  [9_999.4, "9,999"],
  [9_999.6, "10K"],
  [13_400, "13.4K"],
  [2_150_000, "2.2M"],
  [999_960, "1M"],
  [999_999_000, "1B"],
  [1_000_000_000, "1B"],
])("count %d reads %s", (count, shown) => {
  expect(formatCount(count)).toBe(shown);
});

test.each([
  [9_999.6, "10.0K"],
  [999_940, "999.9K"],
  [999_960, "1.0M"],
  [999_940_000, "999.9M"],
  [999_999_000, "1.0B"],
])(
  "a count of %d in its unit reads %s, in the next step once it rounds up to it",
  (count, shown) => {
    expect(formatValue(count, "count")).toBe(shown);
  },
);

test.each([
  [340, "340 ms"],
  [-491_440_601, "-136 h 31 m"],
  [-125_000, "-2 m 05 s"],
  [-999.6, "-1.00 s"],
  [0, "0 ms"],
  [999.4, "999 ms"],
  [999.6, "1.00 s"],
  [1234, "1.23 s"],
  [1400, "1.40 s"],
  [9996, "10.0 s"],
  [38_000, "38.0 s"],
  [59_960, "1 m 00 s"],
  [125_000, "2 m 05 s"],
  [3_599_600, "1 h 00 m"],
  [3_900_000, "1 h 05 m"],
])("duration %d ms reads %s", (ms, shown) => {
  expect(formatDuration(ms)).toBe(shown);
});

test.each([
  [3_600_000, "1 h"],
  [86_400_000, "24 h"],
  [900_000, "15 min"],
  [-300_000, "-5 min"],
  [2_340_400, "39 min"],
  [3_599_600, "1 h"],
  [5_400_000, "1 h 30 m"],
  [125_000, "2 m 05 s"],
  [1234, "1.23 s"],
])("duration %d ms in a sentence reads %s", (ms, shown) => {
  expect(formatSentenceDuration(ms)).toBe(shown);
});

test.each([
  [340, "340 ms"],
  [1234, "1.2 s"],
  [26_000, "26.0 s"],
  [-1234, "-1.2 s"],
  [125_000, "2 m 05 s"],
  [531_198_284, "147 h 33 m"],
])("compact duration %d ms reads %s", (ms, shown) => {
  expect(formatCompactDuration(ms)).toBe(shown);
});

test.each([
  [82.14, "82.1%"],
  [25, "25%"],
  [0, "0%"],
])("percent %d reads %s", (percent, shown) => {
  expect(formatPercent(percent)).toBe(shown);
});

test.each([
  [12, "12.0 pts"],
  [3.46, "3.5 pts"],
])("percentage points %d read %s", (points, shown) => {
  expect(formatPoints(points)).toBe(shown);
});

test.each([
  [0, "0 B"],
  [512, "512 B"],
  [1536, "1.5 KiB"],
  [2 * 1024 ** 3, "2 GiB"],
  [3 * 1024 ** 5, "3,072 TiB"],
])("%d bytes read %s", (bytes, shown) => {
  expect(formatBytes(bytes)).toBe(shown);
});

test("formatValue picks the unit's format", () => {
  expect(formatValue(1.31, "usd")).toBe("$1.31");
  expect(formatValue(13_400, "count")).toBe("13.4K");
  expect(formatValue(1234, "ms")).toBe("1.23 s");
  expect(formatValue(82.1, "percent")).toBe("82.1%");
  expect(formatValue(1.08, "multiple")).toBe("1.08");
  expect(formatValue(42.3, "tokens-per-second")).toBe("42.3 tok/s");
  expect(formatValue(1536, "bytes")).toBe("1.5 KiB");
});

test.each([
  [20_000_000, "count", "20.0M"],
  [51_200_000, "count", "51.2M"],
  [3021, "count", "3,021"],
  [340, "count", "340"],
  [84, "percent", "84.0%"],
  [1, "multiple", "1.00"],
  [1.075, "multiple", "1.08"],
  [1234.5, "multiple", "1,234.50"],
  [42, "tokens-per-second", "42.0 tok/s"],
  [1234.56, "tokens-per-second", "1,234.6 tok/s"],
] as const)(
  "a shown value keeps its unit's one precision, so a column lines up: %d %s reads %s",
  (value, unit, shown) => {
    expect(formatValue(value, unit)).toBe(shown);
  },
);

test.each([
  [0, 15, "$0"],
  [15, 15, "$15"],
  [0.5, 2, "$0.50"],
  [60_000, 60_000, "$60K"],
  [0, 60_000, "$0"],
  [999, 1000, "$999"],
  [2000, 4000, "$2K"],
  [2500, 5000, "$2.5K"],
  [10_000, 12_000, "$10K"],
])("money tick %d on an axis up to %d reads %s", (dollars, axisMax, shown) => {
  expect(formatAxisMoney(dollars, axisMax)).toBe(shown);
});

// The 40px tick column cuts a label of 6 characters, such as `$2,000`; a tick falls on a step of
// the axis' nice interval, a multiple of $100 in this span.
test("every money tick from $1,000 to $9,999 fits in 5 characters", () => {
  const ticks = Array.from({ length: 90 }, (_, index) => 1000 + index * 100);
  expect(ticks.filter((dollars) => formatAxisMoney(dollars, 10_000).length > 5)).toEqual([]);
});

test.each([
  [0, "0"],
  [1, "1"],
  [1.5, "1.5"],
  [1.25, "1.25"],
])("multiple tick %d reads %s", (multiple, shown) => {
  expect(formatAxisMultiple(multiple)).toBe(shown);
});

test.each([
  [0, "0/s"],
  [40, "40/s"],
  [12.5, "12.5/s"],
  [1200, "1,200/s"],
])("token rate tick %d per second reads %s", (tokensPerSecond, shown) => {
  expect(formatAxisTokenRate(tokensPerSecond)).toBe(shown);
});

describe("time axis ticks", () => {
  const DAY = 86_400_000;
  const HOUR = 3_600_000;
  // Local times, so the test holds in any time zone.
  const midnight = new Date(2026, 9, 26).getTime();
  const sixAm = new Date(2026, 9, 26, 6).getTime();

  test("a two-day axis names each day at midnight and reads clock times between", () => {
    expect(formatAxisTime(midnight, 2 * DAY)).toBe("26 Mon");
    expect(formatAxisTime(sixAm, 2 * DAY)).toBe("06:00");
  });

  test("a week names days; a longer span names the month", () => {
    expect(formatAxisTime(midnight, 7 * DAY)).toBe("26 Mon");
    expect(formatAxisTime(midnight, 30 * DAY)).toBe("Oct 26");
  });

  test("a moment in text beside the chart names its day as the ticks do, with its time", () => {
    expect(formatAxisMoment(sixAm, 7 * DAY)).toBe("26 Mon, 06:00");
    expect(formatAxisMoment(sixAm, 30 * DAY)).toBe("Oct 26, 06:00");
  });

  test("a moment names its day and clock time in the zone it is given", () => {
    const utcMidnight = Date.parse("2026-10-26T00:00:00Z");
    expect(formatAxisMoment(utcMidnight, 7 * DAY, { timeZone: "Asia/Tokyo" })).toBe(
      "26 Mon, 09:00",
    );
    expect(formatAxisMoment(utcMidnight, 7 * DAY, { timeZone: "America/Los_Angeles" })).toBe(
      "25 Sun, 17:00",
    );
  });

  test("a date and time names the month and day with the clock time in the zone it is given", () => {
    const utcMidnight = Date.parse("2026-10-26T00:00:00Z");
    expect(formatDateTime(utcMidnight, "UTC")).toBe("Oct 26, 00:00");
    expect(formatDateTime(utcMidnight, "America/Los_Angeles")).toBe("Oct 25, 17:00");
  });

  test("a tooltip names its bucket as the axis names days, with the clock span to its end", () => {
    const span = (count: number, unit: "minute" | "hour", endMs: number) =>
      formatTooltipTime(sixAm, {
        bucket: { count, unit, time_zone: "UTC" },
        spanMs: 7 * DAY,
        endMs,
      });
    expect(span(4, "hour", sixAm + 4 * HOUR)).toBe("26 Mon, 06:00–10:00");
    expect(span(1, "hour", sixAm + HOUR)).toBe("26 Mon, 06:00–07:00");
    expect(span(15, "minute", sixAm + HOUR / 4)).toBe("26 Mon, 06:00–06:15");
  });
});

test("a tooltip names a day or week bucket's day in the zone that cut it, not the reader's", () => {
  // A reader in Los Angeles, where a UTC day's start falls on the evening before.
  const runnerZone = process.env["TZ"];
  process.env["TZ"] = "America/Los_Angeles";
  try {
    const start = Date.parse("2026-11-01T00:00:00Z");
    expect(new Date(start).getDate()).toBe(31);
    const DAY = 86_400_000;
    const tooltip = (unit: "day" | "week", zone: string, spanMs: number) =>
      formatTooltipTime(start, {
        bucket: { count: 1, unit, time_zone: zone },
        spanMs,
        endMs: start + DAY,
      });
    // A day or a week reads its day alone, however many hours its day lasts.
    expect(tooltip("day", "UTC", 7 * DAY)).toBe("1 Sun");
    expect(tooltip("day", "UTC", 30 * DAY)).toBe("Nov 1");
    expect(tooltip("week", "UTC", 30 * DAY)).toBe("Nov 1");
    expect(tooltip("day", "America/Los_Angeles", 7 * DAY)).toBe("31 Sat");
  } finally {
    if (runnerZone === undefined) {
      delete process.env["TZ"];
    } else {
      process.env["TZ"] = runnerZone;
    }
  }
});

test.each([
  [0, 2500, "0 s"],
  [-3_600_000, -491_440_601, "-1 h"],
  [1500, 2500, "1.5 s"],
  [250, 800, "250 ms"],
  [90_000, 120_000, "1.5 m"],
])("duration tick %d ms on an axis up to %d ms reads %s", (ms, axisMaxMs, shown) => {
  expect(formatAxisDuration(ms, axisMaxMs)).toBe(shown);
});

test.each([
  [0, 2 * 1024 ** 3, "0Gi"],
  [1.5 * 1024 ** 3, 2 * 1024 ** 3, "1.5Gi"],
  [512 * 1024 ** 2, 2 * 1024 ** 3, "0.5Gi"],
  [512 * 1024 ** 2, 800 * 1024 ** 2, "512Mi"],
  [300, 900, "300B"],
])("bytes tick %d on an axis up to %d bytes reads %s", (bytes, axisMaxBytes, shown) => {
  expect(formatAxisBytes(bytes, axisMaxBytes)).toBe(shown);
});

test.each([
  [0.75, "75%"],
  [0.125, "13%"],
  [1, "100%"],
  [0.004, "<1%"],
  [0, "0%"],
])("a share of %d reads %s", (share, shown) => {
  expect(formatShare(share)).toBe(shown);
});
