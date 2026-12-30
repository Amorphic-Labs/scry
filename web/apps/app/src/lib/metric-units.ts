import type { MetricUnitOutput } from "@scry/api/model";
import type { ChartUnit } from "#/components/charts/format";
import {
  formatAxisMoment,
  formatDuration,
  formatValue,
  NO_VALUE,
} from "#/components/charts/format";
import { NANO_USD_PER_USD } from "./billing";
import { DAY_MS, HOUR_MS } from "./time-range";

/**
 * A metric's value scaled for display: nano-dollars to dollars, and a `ratio`, a 0–1 share, to a
 * `percent` (`0.45` to `45`, shown as `45.0%`). Every other unit passes through unchanged,
 * a duration in its own unit; `chartScale` gives the unit a chart draws it in.
 */
export function kitValue(value: number, unit: MetricUnitOutput): number {
  switch (unit) {
    case "nano_usd":
      return value / NANO_USD_PER_USD;
    case "ratio":
      return value * 100;
    case "multiple":
    case "tokens":
    case "tokens_per_second":
    case "milliseconds":
    case "seconds":
    case "hours":
    case "percent":
    case "count":
    case "unix_seconds":
    case "bytes":
      return value;
    default: {
      const unknown: never = unit;
      throw new Error(`cannot read unit ${String(unknown)}`);
    }
  }
}

/**
 * The inverse of `kitValue`: a scaled value as the metric holds it (`45` percent of a `ratio` is
 * `0.45`), rounded to 12 significant digits to drop the float noise of the scaling.
 */
export function rawValue(value: number, unit: MetricUnitOutput): number {
  switch (unit) {
    case "nano_usd":
      return Number((value * NANO_USD_PER_USD).toPrecision(12));
    case "ratio":
      return Number((value / 100).toPrecision(12));
    case "multiple":
    case "tokens":
    case "tokens_per_second":
    case "milliseconds":
    case "seconds":
    case "hours":
    case "percent":
    case "count":
    case "unix_seconds":
    case "bytes":
      return value;
    default: {
      const unknown: never = unit;
      throw new Error(`cannot read unit ${String(unknown)}`);
    }
  }
}

/** The chart kit's unit for a metric's unit, and the function that scales the metric's values to it. */
export interface ChartScale {
  readonly chartUnit: ChartUnit;
  readonly toChart: (value: number) => number;
}

/**
 * How a metric's unit charts. A null unit, a SQL query's value with no unit, charts as a plain
 * count, as do tokens and a timestamp, which have no kit unit.
 */
export function chartScale(unit: MetricUnitOutput | null): ChartScale {
  const same = (value: number) => value;
  switch (unit) {
    case "nano_usd":
      return { chartUnit: "usd", toChart: (value) => kitValue(value, "nano_usd") };
    case "ratio":
      return { chartUnit: "percent", toChart: (value) => kitValue(value, "ratio") };
    case "percent":
      return { chartUnit: "percent", toChart: same };
    case "multiple":
      return { chartUnit: "multiple", toChart: same };
    case "milliseconds":
      return { chartUnit: "ms", toChart: same };
    case "seconds":
      return { chartUnit: "ms", toChart: (value) => value * 1000 };
    case "hours":
      return { chartUnit: "ms", toChart: (value) => value * HOUR_MS };
    case "tokens_per_second":
      return { chartUnit: "tokens-per-second", toChart: same };
    case "bytes":
      return { chartUnit: "bytes", toChart: same };
    case "tokens":
    case "count":
    case "unix_seconds":
    case null:
      return { chartUnit: "count", toChart: same };
    default: {
      const unknown: never = unit;
      throw new Error(`cannot chart unit ${String(unknown)}`);
    }
  }
}

/**
 * A value in the kit's format for its unit, as a chart's legend shows it:
 * nano-dollars as dollars, durations as durations, shares and percents as percents, multiples with
 * two decimals, a token rate with one. A match monitor's alert has no value, and a SQL query's
 * value no unit, so it shows as a plain number, which may be a fraction.
 */
export function formatInUnit(value: number | null, unit: MetricUnitOutput | null): string {
  if (value === null) {
    return NO_VALUE;
  }
  if (unit === null) {
    return formatPlain(value);
  }
  if (unit === "unix_seconds") {
    // A week-wide span names the day beside the time.
    return formatAxisMoment(value * 1000, 7 * DAY_MS);
  }
  const { chartUnit, toChart } = chartScale(unit);
  const charted = toChart(value);
  return chartUnit === "ms" ? signedDuration(charted) : formatValue(charted, chartUnit);
}

const plainNumber = new Intl.NumberFormat("en-US", { maximumFractionDigits: 3 });
const plainFraction = new Intl.NumberFormat("en-US", { maximumSignificantDigits: 3 });

/**
 * A number of no known unit: three significant digits below 1, so a small share isn't 0, up to
 * three decimals from 1, and compact from 10,000 as a count is.
 */
function formatPlain(value: number): string {
  const magnitude = Math.abs(value);
  if (magnitude < 1) {
    // The API writes a negative zero as `-0.0`, which Intl would show as "-0".
    return plainFraction.format(value === 0 ? 0 : value);
  }
  return magnitude < 10_000 ? plainNumber.format(value) : formatValue(value, "count");
}

/** A duration that may be negative, such as a quota runway margin: `-10 m 00 s`. */
function signedDuration(ms: number): string {
  return ms < 0 ? `-${formatDuration(-ms)}` : formatDuration(ms);
}
