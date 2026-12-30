// @vitest-environment node
import { windowLabel, windowMinutes } from "#/lib/quota-window";
import type {
  MetricResponseOutput,
  RouteOptionOutput,
  TightnessOutput,
  WindowOutlookOutput,
} from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import {
  accountLabel,
  earlierWindowPeriods,
  latestExtraUsages,
  loginCharts,
  loginMeters,
  nominalWindowStartMs,
  periodHistoryDays,
  quotaLogins,
  windowModelBreakdown,
} from "./quota-data";

const START = "2026-11-05T00:00:00Z";
const NOW_MS = Date.parse("2026-11-05T12:00:00Z");
const HOUR_MS = 3_600_000;

/** `hours` after `NOW_MS`, as the API sends a time. */
function inHours(hours: number): string {
  return new Date(NOW_MS + hours * HOUR_MS).toISOString();
}

/** A window `used` percent used, as the route hint judges it at `NOW_MS`. */
function outlook(
  window: string,
  used: number | null,
  tightness: TightnessOutput,
): WindowOutlookOutput {
  return { window, used_percent: used, tightness };
}

/** A window not being used up, resetting `resetsInHours` after `NOW_MS`. */
function idle(resetsInHours: number): TightnessOutput {
  return { kind: "lasts", runway_hours: null, resets_at: inHours(resetsInHours) };
}

/** One login of the route hint, its first window the tightest. */
function option(
  harness: string,
  account: string | null,
  email: string | null,
  windows: readonly [WindowOutlookOutput, ...WindowOutlookOutput[]],
): RouteOptionOutput {
  return { harness, account, email, tightest: windows[0], windows: [...windows], reason: "" };
}

/** A login's window in a metric answer: its dimensions, and its value at each point. */
interface LoginWindowSeries {
  readonly dimensions: ReadonlyArray<string | null>;
  readonly values: ReadonlyArray<number | null>;
}

/** An answer of `metric` keeping `dimensions`, with one value `name` in `unit`, hourly or totals. */
function answer(
  metric: string,
  { name, unit }: Pick<MetricResponseOutput["values"][number], "name" | "unit">,
  dimensions: readonly string[],
  series: readonly LoginWindowSeries[],
  { isBucketed }: { isBucketed: boolean },
): MetricResponseOutput {
  return {
    metric,
    from: START,
    to: "2026-11-06T00:00:00Z",
    bucket: isBucketed ? { count: 1, time_zone: "UTC", unit: "hour" } : null,
    dimensions: [...dimensions],
    values: [{ name, description: "", unit, is_additive: false, empty_bucket: "gap" }],
    series: series.map((one) => ({
      dimensions: [...one.dimensions],
      points: one.values.map((value, index) => ({
        start: new Date(Date.parse(START) + index * HOUR_MS).toISOString(),
        samples: 1,
        values: [value],
      })),
    })),
    next_page_token: null,
  };
}

test("a window's length comes from its name, and a name with none has no length", () => {
  expect(
    [
      "five_hour",
      "seven_day",
      "seven_day_opus",
      "minutes_4320",
      "primary",
      "added_window",
      "minutes_x",
    ].map(windowMinutes),
  ).toEqual([300, 10_080, 10_080, 4_320, null, null, null]);
});

test("a window reads by its length, what it narrows to, or its own name", () => {
  expect(
    ["five_hour", "seven_day_opus", "minutes_4320", "minutes_90", "added_window"].map(windowLabel),
  ).toEqual(["5-hour", "7-day Opus", "3-day", "90-minute", "added window"]);
});

test("an account reads by its email, else its id's first 8 characters", () => {
  expect([
    accountLabel("0123456789abcdef", "dev@example.com"),
    accountLabel("0123456789abcdef", null),
    accountLabel(null, null),
  ]).toEqual(["dev@example.com", "01234567", "Account unknown"]);
});

test("each login is one row of its own windows, shortest first, never two accounts pooled", () => {
  const logins = loginMeters(
    {
      options: [
        option("claude-code", "b", "b@example.com", [outlook("five_hour", 20, idle(2))]),
        option("claude-code", "a", "a@example.com", [
          outlook("seven_day", 20, idle(72)),
          outlook("five_hour", 20, idle(2)),
        ]),
      ],
      readings_days: 8,
    },
    NOW_MS,
  );
  expect(logins.map((login) => [login.name, login.windows.map((window) => window.label)])).toEqual([
    ["a@example.com", ["5-hour", "7-day"]],
    ["b@example.com", ["5-hour"]],
  ]);
});

test("a meter shows the server's judgment as of now, with pace and projection to its reset", () => {
  const [login] = loginMeters(
    {
      options: [
        option("codex", "c", null, [
          // Read at 10:00 at 70% with 3 h of runway, so at 12:00 it runs out in 1 h, before its
          // reset at 14:00.
          outlook("five_hour", 70, {
            kind: "runs_out_before_reset",
            runway_hours: 1,
            resets_at: inHours(2),
          }),
          outlook("seven_day", 100, { kind: "used_up", resets_at: inHours(24) }),
          // A reset that has passed: the window starts over.
          outlook("one_day", 0, { kind: "lasts", runway_hours: null, resets_at: null }),
          outlook("thirty_day", 10, { kind: "lasts", runway_hours: 900, resets_at: inHours(240) }),
          // No length in its name: no pace tick.
          outlook("primary", 10, idle(5)),
          // Its reading projected it runs out by now, and no newer reading shows whether it did.
          outlook("one_year", 95, { kind: "runway_unknown", resets_at: inHours(5) }),
          outlook("minutes_90", 95, { kind: "runway_unknown", resets_at: null }),
          outlook("added_window", null, idle(5)),
        ]),
      ],
      readings_days: 8,
    },
    NOW_MS,
  );
  const byWindow = new Map(login?.windows.map((window) => [window.window, window]));
  expect(byWindow.get("five_hour")).toMatchObject({
    share: { usedPercent: 70, projectedPercent: 130 },
    pacePercent: 60,
  });
  expect(byWindow.get("five_hour")).toMatchObject({
    outlook: "runs out in 1 h",
    isOutBeforeReset: true,
  });
  expect(byWindow.get("five_hour")?.resetLabel).not.toBeNull();
  expect(byWindow.get("seven_day")?.share).toEqual({ usedPercent: 100, projectedPercent: 100 });
  expect(byWindow.get("seven_day")).toMatchObject({ outlook: "used up", isOutBeforeReset: true });
  expect(byWindow.get("one_day")).toMatchObject({
    share: { usedPercent: 0, projectedPercent: 0 },
    pacePercent: null,
    outlook: "not being used up",
    isOutBeforeReset: false,
    resetLabel: null,
  });
  expect(byWindow.get("thirty_day")).toMatchObject({
    outlook: "lasts at the current rate",
    isOutBeforeReset: false,
  });
  expect(byWindow.get("primary")).toMatchObject({
    pacePercent: null,
    outlook: "not being used up",
  });
  expect(byWindow.get("primary")?.resetLabel).not.toBeNull();
  expect(byWindow.get("one_year")).toMatchObject({
    outlook: "rate unknown since its last reading",
    isOutBeforeReset: false,
  });
  expect(byWindow.get("minutes_90")).toMatchObject({
    share: { usedPercent: 95, projectedPercent: 95 },
    outlook: "rate unknown since its last reading",
    resetLabel: null,
  });
  expect(byWindow.get("added_window")).toMatchObject({
    share: null,
    outlook: "no used share in the reading",
  });
});

test("a window's reset reads as the wait until it and its weekday and time, in the reader's zone", () => {
  const nowMs = new Date(2026, 10, 5, 10, 57).getTime();
  const [login] = loginMeters(
    {
      options: [
        option("codex", "c", null, [
          outlook("five_hour", 10, {
            ...idle(2),
            resets_at: new Date(2026, 10, 5, 14).toISOString(),
          }),
          outlook("seven_day", 10, {
            ...idle(2),
            resets_at: new Date(2026, 10, 9, 18).toISOString(),
          }),
        ]),
      ],
      readings_days: 8,
    },
    nowMs,
  );
  expect(login?.windows.map((window) => window.resetLabel)).toEqual([
    "in 3 h 3 min · Thu 14:00",
    "in 4 d 7 h · Mon 18:00",
  ]);
});

test("an extra-usage counter reads per login at its latest reading, in dollars", () => {
  const spent = answer(
    "quota.extra_usage_spent",
    { name: "spent", unit: "nano_usd" },
    ["harness", "account", "email", "billing_kind"],
    [
      { dimensions: ["claude-code", "a", null, "overflow"], values: [5e9, 12e9, null] },
      { dimensions: ["codex", "b", null, "overflow"], values: [null, null, null] },
    ],
    { isBucketed: true },
  );
  expect(latestExtraUsages(spent)).toEqual([
    {
      id: "claude-code\u0000a",
      harness: "claude-code",
      name: "a",
      spentUsd: 12,
      readingHourMs: Date.parse(START) + HOUR_MS,
    },
  ]);
});

test("each login's chart holds its own windows' lines, keyed as its meters", () => {
  const dimensions = ["harness", "account", "email", "window"];
  const used = answer(
    "quota.used_percent",
    { name: "used_percent", unit: "percent" },
    dimensions,
    [
      { dimensions: ["claude-code", "a", null, "five_hour"], values: [10, 20] },
      { dimensions: ["claude-code", "a", null, "seven_day"], values: [1, 2] },
      { dimensions: ["claude-code", "b", null, "five_hour"], values: [30, 40] },
      { dimensions: ["claude-code", "b", null, "seven_day"], values: [3, 4] },
    ],
    { isBucketed: true },
  );
  const meters = loginMeters(
    {
      options: ["a", "b"].map((account) =>
        option("claude-code", account, null, [
          outlook("five_hour", 10, idle(2)),
          outlook("seven_day", 10, idle(2)),
        ]),
      ),
      readings_days: 8,
    },
    NOW_MS,
  );
  const charts = loginCharts(used, undefined, NOW_MS);
  expect([...charts.keys()]).toEqual(meters.map((login) => login.id));
  expect(
    meters.map((login) =>
      charts.get(login.id)?.lines.series.map((series) => [series.name, series.values]),
    ),
  ).toEqual([
    [
      ["5-hour", [10, 20]],
      ["7-day", [1, 2]],
    ],
    [
      ["5-hour", [30, 40]],
      ["7-day", [3, 4]],
    ],
  ]);
});

test("a login with samples in the range but no recent reading has its chart and no windows", () => {
  const used = answer(
    "quota.used_percent",
    { name: "used_percent", unit: "percent" },
    ["harness", "account", "email", "window"],
    [
      { dimensions: ["codex", "x", "x@example.com", "seven_day"], values: [50, 60] },
      { dimensions: ["claude-code", "a", null, "five_hour"], values: [10, 20] },
    ],
    { isBucketed: true },
  );
  const meters = loginMeters(
    {
      options: [
        option("claude-code", "a", null, [outlook("five_hour", 10, idle(2))]),
        // Only the route hint names this one: its range has no sample yet.
        option("claude-code", "b", null, [outlook("five_hour", 10, idle(2))]),
      ],
      readings_days: 8,
    },
    NOW_MS,
  );
  const logins = quotaLogins(meters, loginCharts(used, undefined, NOW_MS));
  expect(logins.map((login) => [login.harness, login.name, login.windows?.length ?? null])).toEqual(
    [
      ["claude-code", "a", 1],
      ["claude-code", "b", 1],
      ["codex", "x@example.com", null],
    ],
  );
});

test("a window's line marks each reset in the range and draws an even pace through each period", () => {
  const dimensions = ["harness", "account", "email", "window"];
  const login = ["claude-code", "a", null] as const;
  // Hourly from 00:00 to 11:00; a 5-hour window resets at 03:00 and 08:00 (its readings a second
  // apart), and next at 13:00, after the range.
  const at = (hour: number) => Date.parse(START) / 1000 + hour * 3600;
  const resetsAt = [at(3), at(3) + 1, null, at(8), at(8), at(8) - 1, null, at(13), at(13)];
  const resets = answer(
    "quota.resets_at",
    { name: "resets_at", unit: "unix_seconds" },
    dimensions,
    [{ dimensions: [...login, "five_hour"], values: [...resetsAt, null, null, null] }],
    { isBucketed: true },
  );
  const used = answer(
    "quota.used_percent",
    { name: "used_percent", unit: "percent" },
    dimensions,
    [{ dimensions: [...login, "five_hour"], values: Array.from({ length: 12 }, () => 10) }],
    { isBucketed: true },
  );
  const [chart] = loginCharts(used, resets, NOW_MS).values();
  expect(chart?.resets.map((reset) => new Date(reset.timeMs).toISOString())).toEqual([
    "2026-11-05T03:00:00.000Z",
    "2026-11-05T08:00:00.000Z",
  ]);
  const pace = chart?.lines.series.find((series) => series.id === "five_hour pace");
  expect(pace).toMatchObject({ name: "5-hour even pace", reference: { seriesId: "five_hour" } });
  // Each bucket's pace is taken at its end: 100% for the hour that ends at a reset, then 20% for
  // the first hour of the next period.
  expect(pace?.values.map((value) => (value === null ? null : Math.round(value)))).toEqual([
    60, 80, 100, 20, 40, 60, 80, 100, 20, 40, 60, 80,
  ]);
});

test("a window reset before its named reset is marked when its readings name the next one", () => {
  const dimensions = ["harness", "account", "email", "window"];
  const login = ["claude-code", "a", null] as const;
  // Hourly from 00:00 to 11:00; a 5-hour window's readings name a reset at 06:00 until the
  // 04:00 bucket's names 09:00, so its limit was reset within that bucket.
  const at = (hour: number) => Date.parse(START) / 1000 + hour * 3600;
  const resetsAt = [at(6), at(6), at(6), at(6), at(9), at(9), at(9), at(9), at(9)];
  const resets = answer(
    "quota.resets_at",
    { name: "resets_at", unit: "unix_seconds" },
    dimensions,
    [{ dimensions: [...login, "five_hour"], values: [...resetsAt, at(14), at(14), at(14)] }],
    { isBucketed: true },
  );
  const used = answer(
    "quota.used_percent",
    { name: "used_percent", unit: "percent" },
    dimensions,
    [{ dimensions: [...login, "five_hour"], values: Array.from({ length: 12 }, () => 10) }],
    { isBucketed: true },
  );
  const [chart] = loginCharts(used, resets, NOW_MS).values();
  expect(chart?.resets.map((reset) => new Date(reset.timeMs).toISOString())).toEqual([
    "2026-11-05T04:00:00.000Z",
    "2026-11-05T09:00:00.000Z",
  ]);
  // The 04:00 bucket's share is its reading's, the new period's, so the mark sits at its start,
  // where the share drops, and the bucket takes the new period's pace: up to 04:00 the pace runs
  // to the named reset at 06:00, and from there to 09:00, as at an ordinary reset.
  const pace = chart?.lines.series.find((series) => series.id === "five_hour pace");
  expect(pace?.values.map((value) => (value === null ? null : Math.round(value)))).toEqual([
    0, 20, 40, 60, 20, 40, 60, 80, 100, 20, 40, 60,
  ]);
});

test("a window whose next period is first read after its named reset is marked at that reset", () => {
  const dimensions = ["harness", "account", "email", "window"];
  const login = ["claude-code", "a", null] as const;
  // A 5-hour window names 06:00 until the 07:00 bucket, whose reading names 10:00: the next
  // period started at 05:00 from use scry has no reading of, so the reset falls in a gap.
  const at = (hour: number) => Date.parse(START) / 1000 + hour * 3600;
  const values = [
    ...Array.from({ length: 5 }, () => at(6)),
    null,
    null,
    ...Array.from({ length: 5 }, () => at(10)),
  ];
  const resets = answer(
    "quota.resets_at",
    { name: "resets_at", unit: "unix_seconds" },
    dimensions,
    [{ dimensions: [...login, "five_hour"], values }],
    { isBucketed: true },
  );
  const used = answer(
    "quota.used_percent",
    { name: "used_percent", unit: "percent" },
    dimensions,
    [{ dimensions: [...login, "five_hour"], values: Array.from({ length: 12 }, () => 10) }],
    { isBucketed: true },
  );
  const [chart] = loginCharts(used, resets, NOW_MS).values();
  expect(chart?.resets.map((reset) => new Date(reset.timeMs).toISOString())).toEqual([
    "2026-11-05T06:00:00.000Z",
    "2026-11-05T10:00:00.000Z",
  ]);
});

test("a window reset early in the bucket that ends at its named reset is marked at that bucket's start", () => {
  const dimensions = ["harness", "account", "email", "window"];
  const login = ["claude-code", "a", null] as const;
  // Hourly from 00:00 to 11:00; a 5-hour window's readings name a reset at 06:00 until the
  // 05:00 bucket's, all taken before 06:00, name 10:00.
  const at = (hour: number) => Date.parse(START) / 1000 + hour * 3600;
  const resets = answer(
    "quota.resets_at",
    { name: "resets_at", unit: "unix_seconds" },
    dimensions,
    [
      {
        dimensions: [...login, "five_hour"],
        values: [
          ...Array.from({ length: 5 }, () => at(6)),
          ...Array.from({ length: 7 }, () => at(10)),
        ],
      },
    ],
    { isBucketed: true },
  );
  const used = answer(
    "quota.used_percent",
    { name: "used_percent", unit: "percent" },
    dimensions,
    [{ dimensions: [...login, "five_hour"], values: Array.from({ length: 12 }, () => 10) }],
    { isBucketed: true },
  );
  const [chart] = loginCharts(used, resets, NOW_MS).values();
  expect(chart?.resets.map((reset) => new Date(reset.timeMs).toISOString())).toEqual([
    "2026-11-05T05:00:00.000Z",
    "2026-11-05T10:00:00.000Z",
  ]);
  const pace = chart?.lines.series.find((series) => series.id === "five_hour pace");
  expect(pace?.values.map((value) => (value === null ? null : Math.round(value)))).toEqual([
    0,
    20,
    40,
    60,
    80,
    20,
    40,
    60,
    80,
    100,
    null,
    null,
  ]);
});

test("a window's even pace breaks where no known period covers a bucket, under every reading", () => {
  const dimensions = ["harness", "account", "email", "window"];
  const login = ["claude-code", "a", null] as const;
  // Hourly from 00:00 to 11:00; a 5-hour window's readings name a reset at 06:00, then none until
  // the 09:00 bucket's name 14:00, so its next period starts at 09:00.
  const at = (hour: number) => Date.parse(START) / 1000 + hour * 3600;
  const resets = answer(
    "quota.resets_at",
    { name: "resets_at", unit: "unix_seconds" },
    dimensions,
    [
      {
        dimensions: [...login, "five_hour"],
        values: [
          ...Array.from({ length: 5 }, () => at(6)),
          null,
          null,
          null,
          null,
          ...Array.from({ length: 3 }, () => at(14)),
        ],
      },
    ],
    { isBucketed: true },
  );
  const usedValues = [4, 12, 25, 40, 55, 70, null, null, null, 3, 9, 16];
  const used = answer(
    "quota.used_percent",
    { name: "used_percent", unit: "percent" },
    dimensions,
    [{ dimensions: [...login, "five_hour"], values: usedValues }],
    { isBucketed: true },
  );
  const [chart] = loginCharts(used, resets, NOW_MS).values();
  const share = chart?.lines.series.find((series) => series.id === "five_hour");
  expect(share?.values).toEqual(usedValues);
  const pace = chart?.lines.series.find((series) => series.id === "five_hour pace");
  expect(pace?.isBrokenAtGaps).toBe(true);
  // From 06:00 to 08:00 no period applies, so those buckets have no pace.
  expect(pace?.values.map((value) => (value === null ? null : Math.round(value)))).toEqual([
    0,
    20,
    40,
    60,
    80,
    100,
    null,
    null,
    0,
    20,
    40,
    60,
  ]);
});

test("a window draws no even pace when its period spans fewer than four buckets", () => {
  const dimensions = ["harness", "account", "email", "window"];
  const series = { dimensions: ["claude-code", "a", null, "five_hour"], values: [3, 4] };
  const coarse = (response: MetricResponseOutput): MetricResponseOutput => ({
    ...response,
    bucket: { count: 4, time_zone: "UTC", unit: "hour" },
  });
  const used = coarse(
    answer("quota.used_percent", { name: "used_percent", unit: "percent" }, dimensions, [series], {
      isBucketed: true,
    }),
  );
  const resets = coarse(
    answer("quota.resets_at", { name: "resets_at", unit: "unix_seconds" }, dimensions, [series], {
      isBucketed: true,
    }),
  );
  const [chart] = loginCharts(used, resets, NOW_MS).values();
  expect(chart?.lines.series.map((line) => line.id)).toEqual(["five_hour"]);
});

test("earlierWindowPeriods returns the last 3 completed periods' final readings, excluding current and handling early resets", () => {
  const startMs = Date.parse("2026-11-04T00:00:00Z");
  const nowMs = Date.parse("2026-11-05T12:00:00Z");
  const atHour = (hour: number) => startMs / 1000 + hour * 3600;
  // Five periods over 36 hourly buckets:
  // 1) resets at +5h (used: 15, 22 -> last 22)
  // 2) resets at +10h (used: 30, 48 -> last 48)
  // 3) resets at +16h, reset early at +14h when next period names +19h (used: 55, 71 -> last 71)
  // 4) resets at +26h (used: 0, null -> last 0, preserving 0%!)
  // 5) current period resets at +39h (3h after nowMs), jittered +20s -> excluded!
  const resetValues: Array<number | null> = Array.from({ length: 36 }, () => null);
  const usedValues: Array<number | null> = Array.from({ length: 36 }, () => null);

  resetValues[1] = atHour(5);
  usedValues[1] = 15;
  resetValues[4] = atHour(5) + 10;
  usedValues[4] = 22;

  resetValues[6] = atHour(10);
  usedValues[6] = 30;
  resetValues[9] = atHour(10);
  usedValues[9] = 48;

  resetValues[12] = atHour(16);
  usedValues[12] = 55;
  resetValues[13] = atHour(16);
  usedValues[13] = 71;
  // Early reset at +14h naming +19h, but no used_percent readings in that short period -> skipped.
  resetValues[14] = atHour(19);
  usedValues[14] = null;

  resetValues[22] = atHour(26);
  usedValues[22] = 0;
  resetValues[24] = atHour(26);
  usedValues[24] = null;

  resetValues[34] = atHour(39);
  usedValues[34] = 64;
  resetValues[35] = atHour(39) + 20;
  usedValues[35] = 80;

  const readings = resetValues.flatMap((reset, index) =>
    reset === null
      ? []
      : [
          {
            firstMs: startMs + index * HOUR_MS,
            lastUsedMs: startMs + index * HOUR_MS,
            resetMs: reset * 1000,
            usedPercent: usedValues[index] ?? null,
          },
        ],
  );
  const periods = earlierWindowPeriods(readings, "five_hour", {
    currentResetMs: atHour(39) * 1000,
    nowMs,
  });

  expect(periods).toEqual([
    {
      startMs: atHour(21) * 1000,
      resetMs: atHour(26) * 1000,
      endMs: atHour(26) * 1000,
      isEarlyReset: false,
      usedPercent: 0,
    },
    {
      startMs: atHour(11) * 1000,
      resetMs: atHour(16) * 1000,
      endMs: atHour(14) * 1000,
      isEarlyReset: true,
      usedPercent: 71,
    },
    {
      startMs: atHour(5) * 1000,
      resetMs: atHour(10) * 1000,
      endMs: atHour(10) * 1000,
      isEarlyReset: false,
      usedPercent: 48,
    },
  ]);
});

test("a reset inside one half-hour retains the previous period's last reading", () => {
  const resetMs = Date.parse("2026-11-04T10:15:00Z");
  const currentResetMs = resetMs + 5 * HOUR_MS;
  const periods = earlierWindowPeriods(
    [
      {
        firstMs: resetMs + 1_000,
        lastUsedMs: resetMs + 1_000,
        resetMs: currentResetMs,
        usedPercent: 1,
      },
      { firstMs: resetMs - 3_000, lastUsedMs: resetMs - 1_000, resetMs, usedPercent: 97 },
      {
        firstMs: resetMs - 2_000,
        lastUsedMs: resetMs - 2_000,
        resetMs: resetMs + 500,
        usedPercent: 93,
      },
    ],
    "five_hour",
    { currentResetMs, nowMs: resetMs + 2_000 },
  );
  expect(periods).toEqual([
    {
      startMs: resetMs - 5 * HOUR_MS,
      resetMs,
      endMs: resetMs,
      isEarlyReset: false,
      usedPercent: 97,
    },
  ]);
});

test("history spans at least three earlier windows without a chart bucket limit", () => {
  for (const window of [
    "minutes_90",
    "five_hour",
    "one_day",
    "minutes_4320",
    "seven_day",
    "thirty_day",
    "one_year",
  ]) {
    expect(periodHistoryDays(window) * 1_440).toBeGreaterThanOrEqual(
      4 * (windowMinutes(window) ?? 0),
    );
  }
  expect(periodHistoryDays("added_window")).toBe(30);
});

test("nominalWindowStartMs subtracts known window lengths and returns null when length or reset is unknown", () => {
  expect(nominalWindowStartMs("five_hour", "2026-11-05T14:00:00Z")).toBe(
    Date.parse("2026-11-05T09:00:00Z"),
  );
  expect(nominalWindowStartMs("five_hour", null)).toBeNull();
  expect(nominalWindowStartMs("primary", "2026-11-05T14:00:00Z")).toBeNull();
});

test("windowModelBreakdown groups by model on the selected basis and never attributes missing accounts", () => {
  const response = answer(
    "usage.cost_estimated",
    { name: "cost_estimated", unit: "nano_usd" },
    ["account", "harness", "model", "billing_kind"],
    [
      { dimensions: ["acct-1", "claude-code", "claude-opus-5-5", "included"], values: [12e9] },
      { dimensions: ["acct-1", "claude-code", "claude-opus-5-5", "overflow"], values: [3e9] },
      { dimensions: ["acct-1", "claude-code", "claude-sonnet-5-5", "metered"], values: [4e9] },
      // Missing account and other account must never be attributed to acct-1 or a null-account login.
      { dimensions: [null, "claude-code", "claude-opus-5-5", "included"], values: [50e9] },
      { dimensions: ["acct-2", "claude-code", "claude-haiku-5-5", "included"], values: [9e9] },
      { dimensions: ["acct-1", "codex", "gpt-6.1-sol", "included"], values: [8e9] },
    ],
    { isBucketed: false },
  );

  const total = windowModelBreakdown(
    response,
    { harness: "claude-code", account: "acct-1" },
    "total",
  );
  expect(total.hasAnySpend).toBe(true);
  expect(total.models.map((row) => [row.label, row.amounts])).toEqual([
    ["Opus 5.5", { metered: 0, overflow: 3, included: 12, unknown: 0 }],
    ["Sonnet 5.5", { metered: 4, overflow: 0, included: 0, unknown: 0 }],
  ]);

  const spent = windowModelBreakdown(
    response,
    { harness: "claude-code", account: "acct-1" },
    "spent",
  );
  expect(spent.models.map((row) => row.label)).toEqual(["Sonnet 5.5", "Opus 5.5"]);

  const plan = windowModelBreakdown(
    response,
    { harness: "claude-code", account: "acct-1" },
    "plan_value",
  );
  expect(plan.models.map((row) => row.label)).toEqual(["Opus 5.5"]);

  // A login with a missing account never attributes even null-account rows.
  expect(
    windowModelBreakdown(response, { harness: "claude-code", account: null }, "total"),
  ).toEqual({ models: [], hasAnySpend: false });
});
