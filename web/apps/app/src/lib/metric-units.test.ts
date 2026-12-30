// @vitest-environment node
import { expect, test } from "vite-plus/test";
import type { MetricUnitOutput } from "@scry/api/model";
import { formatValue } from "#/components/charts/format";
import type { ChartUnit } from "#/components/charts/format";
import { chartScale, formatInUnit, kitValue, rawValue } from "./metric-units";

// A `ratio` is a 0–1 share, scaled to the percent its callers show it as; a `multiple` is a plain
// factor, unscaled, which shows with two decimals.
test.each<[number, MetricUnitOutput, ChartUnit, string]>([
  [0.45, "ratio", "percent", "45.0%"],
  [0.0123, "ratio", "percent", "1.2%"],
  [1, "ratio", "percent", "100.0%"],
  [1.075, "multiple", "multiple", "1.08"],
  [1, "multiple", "multiple", "1.00"],
  [2_500_000_000, "nano_usd", "usd", "$2.50"],
])("%s in %s shows in %s as %s", (value, unit, chartUnit, shown) => {
  expect(formatValue(kitValue(value, unit), chartUnit)).toBe(shown);
});

// `rawValue` undoes `kitValue`, without the float noise `0.45 * 100` leaves.
test.each<[number, MetricUnitOutput, number]>([
  [45, "ratio", 0.45],
  [12.3, "ratio", 0.123],
  [2.5, "nano_usd", 2_500_000_000],
  [1.08, "multiple", 1.08],
  [250, "milliseconds", 250],
])("%s in the kit's unit for %s is %s as the metric holds it", (kit, unit, raw) => {
  expect(rawValue(kit, unit)).toBe(raw);
  expect(kitValue(raw, unit)).toBeCloseTo(kit, 9);
});

// A chart draws a duration in milliseconds, which `kitValue` leaves in the metric's own unit.
test.each<[number, MetricUnitOutput, ChartUnit, number]>([
  [90, "seconds", "ms", 90_000],
  [2, "hours", "ms", 7_200_000],
  [250, "milliseconds", "ms", 250],
  [0.45, "ratio", "percent", 45],
  [2_500_000_000, "nano_usd", "usd", 2.5],
])("%s in %s charts in %s as %s", (value, unit, chartUnit, charted) => {
  const scale = chartScale(unit);
  expect(scale.chartUnit).toBe(chartUnit);
  expect(scale.toChart(value)).toBe(charted);
});

// A value shows as the chart's legend shows it, so a table and its chart read the same.
test.each<[number, MetricUnitOutput, string]>([
  [42.3, "tokens_per_second", "42.3 tok/s"],
  [0.5, "ratio", "50.0%"],
  [90, "seconds", "1 m 30 s"],
  [-90, "seconds", "-1 m 30 s"],
  [2_500_000_000, "nano_usd", "$2.50"],
  [1_073_741_824, "bytes", "1 GiB"],
  [1234, "count", "1,234"],
])("%s in %s shows as %s", (value, unit, shown) => {
  expect(formatInUnit(value, unit)).toBe(shown);
});
