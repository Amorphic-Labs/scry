import type { CalendarBucketOutput } from "@scry/api/model";
import { DAY_MS, HOUR_MS, MINUTE_MS } from "#/lib/time-range";

/**
 * The units a chart value can carry. `percent` values run 0–100, `ms` values are milliseconds,
 * `usd` values are dollars, `multiple` values are plain factors (attempts per call, `1.08`),
 * `tokens-per-second` values are a rate of tokens, and `bytes` values are a size. A share of a
 * whole, such as a cache hit rate, is a `percent`.
 */
export type ChartUnit =
  | "usd"
  | "count"
  | "ms"
  | "percent"
  | "multiple"
  | "tokens-per-second"
  | "bytes";

/** What a figure, cell or tooltip shows in place of a value no source covers. */
export const NO_VALUE = "–";

const money = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  minimumFractionDigits: 2,
  maximumFractionDigits: 2,
});
const oneDecimal = new Intl.NumberFormat("en-US", { maximumFractionDigits: 1 });
const fixedDecimal = new Intl.NumberFormat("en-US", {
  minimumFractionDigits: 1,
  maximumFractionDigits: 1,
});
const integer = new Intl.NumberFormat("en-US", { maximumFractionDigits: 0 });
const fixedTwoDecimals = new Intl.NumberFormat("en-US", {
  minimumFractionDigits: 2,
  maximumFractionDigits: 2,
});
const twoDecimals = new Intl.NumberFormat("en-US", { maximumFractionDigits: 2 });

/** Dollars with cents (`$1.31`), or `<$0.01` for a positive amount that rounds to zero. */
export function formatMoney(dollars: number): string {
  if (dollars > 0 && dollars < 0.005) return "<$0.01";
  return money.format(dollars);
}

const compactMoney = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  notation: "compact",
  maximumSignificantDigits: 3,
});

/**
 * Dollars for a headline figure or legend, compact from $1,000 (`$9.94K`, `$1.28M`) and with
 * cents below it; tables and tooltips show the full amount with `formatMoney`.
 */
export function formatCompactMoney(dollars: number): string {
  if (Math.abs(dollars) < 1000) return formatMoney(dollars);
  return compactMoney.format(dollars);
}

const wholeMoney = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
  maximumFractionDigits: 0,
});

/**
 * Dollars for a y tick: compact from $1,000 (`$2K`, `$2.5K`); below it whole dollars on an axis
 * past $4, whose four steps are then whole (`$15`), else with cents.
 */
export function formatAxisMoney(dollars: number, axisMax: number): string {
  if (Math.abs(dollars) >= 1000) return compactMoney.format(dollars);
  return axisMax > 4 ? wholeMoney.format(dollars) : formatMoney(dollars);
}

/** A count in its short form for a y tick, in full below 10,000: `340`, `2,500`, `20M`, `1B`. */
export function formatCount(count: number): string {
  return compactCount(count, oneDecimal);
}

/**
 * A count in full below 10,000 (`3,021`), as money is in figures, and compact from there, with each step's
 * digits in `digits`.
 */
function compactCount(count: number, digits: Intl.NumberFormat): string {
  const magnitude = Math.abs(count);
  // Each step is chosen from the value rounded as the step below would show it, so 999,960 reads
  // `1.0M`, never `1,000.0K`.
  if (Math.round(magnitude / 1e5) >= 1e4) return `${digits.format(count / 1e9)}B`;
  if (Math.round(magnitude / 1e2) >= 1e4) return `${digits.format(count / 1e6)}M`;
  if (Math.round(magnitude) >= 1e4) return `${digits.format(count / 1e3)}K`;
  return integer.format(count);
}

/** A signed duration from milliseconds: `340 ms`, `1.2 s`, `2 m 05 s`, `-1 h 05 m`. */
export function formatDuration(ms: number): string {
  if (ms < 0) return `-${formatDuration(-ms)}`;
  if (Math.round(ms) < 1000) return `${integer.format(ms)} ms`;
  // Three significant digits under a minute; round once at the precision shown, so 9.996 s reads
  // `10.0 s` and 59.96 s reads `1 m 00 s`, never `60.0 s`.
  const hundredths = Math.round(ms / 10);
  if (hundredths < 1000) return `${fixedTwoDecimals.format(hundredths / 100)} s`;
  const tenths = Math.round(ms / 100);
  if (tenths < 600) return `${fixedDecimal.format(tenths / 10)} s`;
  const seconds = Math.round(ms / 1000);
  if (seconds < 3600) return `${Math.floor(seconds / 60)} m ${twoDigits(seconds % 60)} s`;
  const minutes = Math.round(ms / MINUTE_MS);
  return `${Math.floor(minutes / 60)} h ${twoDigits(minutes % 60)} m`;
}

/**
 * A duration inside a sentence: a whole number of hours or minutes reads in that unit alone, as
 * "over 1 h" or "in 15 min"; any other as `formatDuration` writes it.
 */
export function formatSentenceDuration(ms: number): string {
  // Whole at the precision `formatDuration` shows, seconds under an hour and minutes past it, so a
  // measured 39 m 00.4 s reads as "39 min" too.
  const sign = ms < 0 ? "-" : "";
  const seconds = Math.round(Math.abs(ms) / 1000);
  const minutes = seconds < 3600 ? seconds / 60 : Math.round(Math.abs(ms) / MINUTE_MS);
  if (seconds >= 60 && Number.isInteger(minutes)) {
    if (minutes % 60 === 0) return `${sign}${integer.format(minutes / 60)} h`;
    if (minutes < 60) return `${sign}${integer.format(minutes)} min`;
  }
  return formatDuration(ms);
}

/**
 * A duration as `formatDuration` writes it, the one duration format (web/DESIGN.md "Type"), with
 * one decimal under a minute for a table's column of durations: `340 ms`, `1.2 s`, `2 m 05 s`.
 */
export function formatCompactDuration(ms: number): string {
  const tenths = Math.round(Math.abs(ms) / 100);
  if (Math.round(Math.abs(ms)) >= 1000 && tenths < 600) {
    return `${ms < 0 ? "-" : ""}${fixedDecimal.format(tenths / 10)} s`;
  }
  return formatDuration(ms);
}

/** A 0–1 share of a whole in whole percent, `<1%` for a share too small to round to one: `13%`. */
export function formatShare(share: number): string {
  const percent = Math.round(share * 100);
  return share > 0 && percent === 0 ? "<1%" : `${percent}%`;
}

const BYTE_UNITS = ["B", "KiB", "MiB", "GiB", "TiB"] as const;

/** A size in binary units with one decimal, from bytes: `512 B`, `1.5 KiB`, `2 GiB`. */
export function formatBytes(bytes: number): string {
  const exponent = byteExponent(bytes);
  return `${oneDecimal.format(bytes / 1024 ** exponent)} ${BYTE_UNITS[exponent]}`;
}

/** The power of 1,024 whose binary unit `bytes` reads in: 0 for bytes, 3 for GiB, at most 4. */
export function byteExponent(bytes: number): number {
  return Math.min(
    Math.max(Math.floor(Math.log2(Math.abs(bytes) || 1) / 10), 0),
    BYTE_UNITS.length - 1,
  );
}

const AXIS_BYTE_UNITS = ["B", "Ki", "Mi", "Gi", "Ti"] as const;

/**
 * Bytes for a y tick, in the one binary unit the axis's largest value reads in, by its IEC prefix
 * alone (`512Mi`, `1.5Gi`): the tick gutter has no room for `GiB`.
 */
export function formatAxisBytes(bytes: number, axisMaxBytes: number): string {
  const exponent = byteExponent(axisMaxBytes);
  return `${oneDecimal.format(bytes / 1024 ** exponent)}${AXIS_BYTE_UNITS[exponent]}`;
}

/** A 0–100 percentage in its short form, for a tick or a meter: `82.1%`, `25%`. */
export function formatPercent(percent: number): string {
  return `${oneDecimal.format(percent)}%`;
}

/** Percentage points, the size of a gap between two percentages, with one decimal: `12.0 pts`. */
export function formatPoints(points: number): string {
  return `${fixedDecimal.format(points)} pts`;
}

/** A `multiple` for a y tick, with no trailing zeros: `1`, `1.5`, `1.25`. */
export function formatAxisMultiple(multiple: number): string {
  return twoDecimals.format(multiple);
}

/**
 * Tokens per second for a y tick, `40/s`: the tick gutter has no room for `tok/s`, so the chart's
 * y title names the tokens.
 */
export function formatAxisTokenRate(tokensPerSecond: number): string {
  return `${oneDecimal.format(tokensPerSecond)}/s`;
}

/**
 * A value in its unit, as every figure, table cell, tooltip and legend shows it. Compact counts,
 * percentages and token rates keep one decimal (`20.0M`, `84.0%`, `42.0 tok/s`) and multiples two
 * (`1.08`), so values in one column line up.
 */
export function formatValue(value: number, unit: ChartUnit): string {
  switch (unit) {
    case "usd":
      return formatMoney(value);
    case "count":
      return compactCount(value, fixedDecimal);
    case "ms":
      return formatDuration(value);
    case "percent":
      return `${fixedDecimal.format(value)}%`;
    case "multiple":
      return fixedTwoDecimals.format(value);
    case "tokens-per-second":
      return `${fixedDecimal.format(value)} tok/s`;
    case "bytes":
      return formatBytes(value);
    default: {
      const unknown: never = unit;
      throw new Error(`cannot format unit ${String(unknown)}`);
    }
  }
}

/** `count` and its noun, plural where it isn't one: "1 tool call", "6 tool calls". */
export function countOf(count: number, noun: string): string {
  return `${formatValue(count, "count")} ${noun}${count === 1 ? "" : "s"}`;
}

const DURATION_STEPS = [
  { ms: HOUR_MS, letter: "h" },
  { ms: MINUTE_MS, letter: "m" },
  { ms: 1000, letter: "s" },
] as const;

/**
 * A duration axis tick in the one unit the axis's largest magnitude reads in, so `0 s` sits beside
 * `2 s` rather than `0 ms`.
 */
export function formatAxisDuration(ms: number, axisMaxMs: number): string {
  const step = DURATION_STEPS.find((candidate) => Math.abs(axisMaxMs) >= candidate.ms);
  if (step === undefined) return `${integer.format(ms)} ms`;
  return `${oneDecimal.format(ms / step.ms)} ${step.letter}`;
}

/** Whether values in `unit` add up to a meaningful total (spend and counts do; latency doesn't). */
export function isAdditive(unit: ChartUnit): boolean {
  return unit === "usd" || unit === "count";
}

function twoDigits(n: number): string {
  return String(n).padStart(2, "0");
}

const CLOCK_OPTIONS = { hour: "2-digit", minute: "2-digit", hourCycle: "h23" } as const;
const clock = new Intl.DateTimeFormat("en-US", CLOCK_OPTIONS);
/**
 * A moment as a 24-hour clock time in the reader's time zone, such as `12:04`, for the time of the
 * data a failed refresh left on screen.
 */
export function formatClockTime(timeMs: number): string {
  return clock.format(timeMs);
}

const clockSeconds = new Intl.DateTimeFormat("en-US", { ...CLOCK_OPTIONS, second: "2-digit" });
/** A moment as a 24-hour clock time with seconds in the reader's time zone, such as `12:04:09`. */
export function formatClockSeconds(timeMs: number): string {
  return clockSeconds.format(timeMs);
}

/**
 * How a chart names a moment in one zone: its day by weekday, or past two weeks by month, its
 * clock time, and its hour of the day.
 */
interface MomentFormats {
  readonly weekdayDay: Intl.DateTimeFormat;
  readonly monthDay: Intl.DateTimeFormat;
  readonly clock: Intl.DateTimeFormat;
  readonly hour: Intl.DateTimeFormat;
}

// Built once per zone: the reader's under `undefined`, and each zone a bucket was cut in.
const momentFormatsByZone = new Map<string | undefined, MomentFormats>();

function momentFormatsIn(timeZone: string | undefined): MomentFormats {
  const cached = momentFormatsByZone.get(timeZone);
  if (cached !== undefined) return cached;
  const zone = timeZone === undefined ? {} : { timeZone };
  const formats = {
    weekdayDay: new Intl.DateTimeFormat("en-US", { weekday: "short", day: "numeric", ...zone }),
    monthDay: new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", ...zone }),
    clock: new Intl.DateTimeFormat("en-US", { ...CLOCK_OPTIONS, ...zone }),
    hour: new Intl.DateTimeFormat("en-US", { hour: "2-digit", hourCycle: "h23", ...zone }),
  };
  momentFormatsByZone.set(timeZone, formats);
  return formats;
}

/**
 * A time-axis tick in the reader's time zone: a tick at midnight names its day (`26 Mon`, or
 * `Oct 26` past two weeks), any other tick reads as a clock time.
 */
export function formatAxisTime(timeMs: number, spanMs: number): string {
  const time = new Date(timeMs);
  if (time.getHours() !== 0 || time.getMinutes() !== 0) return clock.format(timeMs);
  return axisDay(timeMs, spanMs);
}

/**
 * A moment on a time chart's axis named in words, as its ticks name days, with the clock time:
 * `29 Thu, 01:00`, or `Oct 29, 01:00` past two weeks; for text beside the chart, such as a gap.
 * In `timeZone`, such as the zone a chart's buckets were cut in, or the reader's when absent.
 */
export function formatAxisMoment(
  timeMs: number,
  spanMs: number,
  { timeZone }: { timeZone?: string } = {},
): string {
  return `${axisDay(timeMs, spanMs, { timeZone })}, ${momentFormatsIn(timeZone).clock.format(timeMs)}`;
}

/** A moment as its date and clock time in `timeZone`, such as `Nov 1, 18:42`, for a column of times. */
export function formatDateTime(timeMs: number, timeZone: string): string {
  return `${formatMonthDay(timeMs, timeZone)}, ${momentFormatsIn(timeZone).clock.format(timeMs)}`;
}

/**
 * A day as a time axis names it: `29 Thu`, or `Oct 29` past two weeks; in `timeZone`, or the
 * reader's when absent.
 */
function axisDay(
  timeMs: number,
  spanMs: number,
  { timeZone }: { timeZone?: string | undefined } = {},
): string {
  const { weekdayDay, monthDay } = momentFormatsIn(timeZone);
  return spanMs <= 14 * DAY_MS ? weekdayDay.format(timeMs) : monthDay.format(timeMs);
}

/** The hour of the day `timeMs` falls in, in `timeZone`, from 0 to 23. */
export function hourOfDay(timeMs: number, timeZone: string): number {
  return Number(momentFormatsIn(timeZone).hour.format(timeMs));
}

/** A day in `timeZone` as a time axis within two weeks names it, such as `29 Thu`. */
export function formatWeekdayDay(timeMs: number, timeZone: string): string {
  return momentFormatsIn(timeZone).weekdayDay.format(timeMs);
}

/** A day in `timeZone` as text names it, such as `Oct 13`. */
export function formatMonthDay(timeMs: number, timeZone: string): string {
  return momentFormatsIn(timeZone).monthDay.format(timeMs);
}

/**
 * The hovered bucket in a tooltip, its day named as the axis names it and its clock span after
 * it, to the bucket's end `endMs`: `29 Thu, 01:00–05:00`; a day or week bucket reads its day
 * alone, named in the zone that cut it, however many hours its day lasts. `spanMs` is the axis's.
 */
export function formatTooltipTime(
  startMs: number,
  { bucket, spanMs, endMs }: { bucket: CalendarBucketOutput; spanMs: number; endMs: number },
): string {
  switch (bucket.unit) {
    case "minute":
    case "hour":
      return `${formatAxisMoment(startMs, spanMs)}–${clock.format(endMs)}`;
    case "day":
    case "week":
      return axisDay(startMs, spanMs, { timeZone: bucket.time_zone });
    default: {
      const unknown: never = bucket.unit;
      throw new Error(`cannot name a bucket of unit ${String(unknown)}`);
    }
  }
}
