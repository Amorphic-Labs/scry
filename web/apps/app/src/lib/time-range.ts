import type { CalendarBucketOutput } from "@scry/api/model";
import { skipToken } from "@tanstack/react-query";
import type {
  QueryFunction,
  QueryFunctionContext,
  QueryKey,
  SkipToken,
} from "@tanstack/react-query";
import { useMatches, useSearch } from "@tanstack/react-router";
import { z } from "zod";

// The one time range the whole app shows: it lives in the
// root route's search, so a link keeps it and switching pages keeps it.

/**
 * A time range: the last `durationMs` up to now, everything since `startMs` up to now, or a fixed
 * window from `startMs`.
 */
export type TimeRange =
  | { readonly kind: "relative"; readonly durationMs: number }
  | { readonly kind: "since"; readonly startMs: number }
  | { readonly kind: "absolute"; readonly startMs: number; readonly durationMs: number };

/** A minute, in milliseconds. */
export const MINUTE_MS = 60_000;
/** An hour, in milliseconds. */
export const HOUR_MS = 60 * MINUTE_MS;
/** A day, in milliseconds; a time range counts days of fixed length. */
export const DAY_MS = 24 * HOUR_MS;
const WEEK_MS = 7 * DAY_MS;

/** Each typed unit by its first letter: minutes, hours, days, weeks. */
const UNIT_MS: ReadonlyMap<string, number> = new Map([
  ["m", MINUTE_MS],
  ["h", HOUR_MS],
  ["d", DAY_MS],
  ["w", WEEK_MS],
]);

// Typed text is short; the cap keeps the patterns below cheap on pasted input.
const TYPED_LENGTH_MAX = 80;
const RELATIVE = /^(?:last\s+)?(\d{1,4})\s*(m|mins?|minutes?|h|hrs?|hours?|d|days?|w|wks?|weeks?)$/;
const INSTANT =
  /^(\d{4})-(\d{2})-(\d{2})(?:[t ](\d{2}):(\d{2})(?::(\d{2}))?)?(z|[+-](?:[01]\d|2[0-3]):?[0-5]\d)?$/;
const RANGE_SEPARATOR = /\s+to\s+|\s*\/\s*|\s+[–-]\s+/;

/**
 * The range a reader typed: a duration such as "last 6h", "90d" or "15 minutes", an instant up to
 * now such as "2026-10-26 22:00 to now", or two instants such as ISO 8601's
 * "2026-10-26T22:00Z/2026-10-27". An instant without an offset is read in `timeZone`, an IANA name.
 * Null when the text is none of these, or when the range is empty or ends before it starts.
 */
export function parseTimeRange(
  text: string,
  { nowMs, timeZone }: { nowMs: number; timeZone: string },
): TimeRange | null {
  const typed = text.trim().toLowerCase();
  if (typed.length > TYPED_LENGTH_MAX) {
    return null;
  }

  const relative = RELATIVE.exec(typed);
  if (relative !== null) {
    const [, count = "", unit = ""] = relative;
    const durationMs = Number(count) * (UNIT_MS.get(unit.charAt(0)) ?? Number.NaN);
    return durationMs > 0 ? { kind: "relative", durationMs } : null;
  }

  const ends = typed.split(RANGE_SEPARATOR);
  if (ends.length !== 2) {
    return null;
  }
  const [startText = "", endText = ""] = ends;
  const startMs = parseInstantMs(startText, timeZone);
  if (startMs === null) {
    return null;
  }
  if (endText === "now") {
    return startMs < nowMs ? { kind: "since", startMs } : null;
  }
  const endMs = parseInstantMs(endText, timeZone);
  if (endMs === null || endMs <= startMs) {
    return null;
  }
  return { kind: "absolute", startMs, durationMs: endMs - startMs };
}

/** The instant `text` names, a date with an optional time and offset; null if it names none. */
function parseInstantMs(text: string, timeZone: string): number | null {
  const instant = INSTANT.exec(text);
  if (instant === null) {
    return null;
  }

  // Date.UTC rolls over out-of-range fields (month 13, Feb 30), so a changed field means invalid.
  const [, year = "", month = "", day = "", hour = "00", minute = "00", second = "00", offset] =
    instant;
  const wallMs = Date.UTC(
    Number(year),
    Number(month) - 1,
    Number(day),
    Number(hour),
    Number(minute),
    Number(second),
  );
  const wall = new Date(wallMs);
  if (
    wall.getUTCFullYear() !== Number(year) ||
    wall.getUTCMonth() !== Number(month) - 1 ||
    wall.getUTCDate() !== Number(day) ||
    wall.getUTCHours() !== Number(hour) ||
    wall.getUTCMinutes() !== Number(minute)
  ) {
    return null;
  }

  if (offset === undefined) {
    return zonedWallTimeMs(wallMs, timeZone);
  }
  if (offset === "z") {
    return wallMs;
  }
  const sign = offset.startsWith("-") ? -1 : 1;
  const digits = offset.slice(1).replace(":", "");
  return (
    wallMs - sign * (Number(digits.slice(0, 2)) * HOUR_MS + Number(digits.slice(2)) * MINUTE_MS)
  );
}

/**
 * The instant at which clocks in `timeZone` show the wall time `wallMs` encodes as UTC. A wall time
 * a daylight-saving change skips is read with the offset before the change, so it lands as far past
 * the change as it was typed past the skipped hour's start (02:30 reads as 03:30), as Temporal's
 * "compatible" disambiguation does; with `skipped: "before"`, it is read with the offset after the
 * change and lands as far before it (02:30 reads as 01:30), as "earlier" does.
 */
function zonedWallTimeMs(
  wallMs: number,
  timeZone: string,
  { skipped = "after" }: { skipped?: "after" | "before" } = {},
): number {
  // The second pass corrects a guess that landed across a daylight-saving change.
  const firstOffsetMs = zoneOffsetMs(wallMs, timeZone);
  const secondOffsetMs = zoneOffsetMs(wallMs - firstOffsetMs, timeZone);
  const instantMs = wallMs - secondOffsetMs;
  if (instantMs + zoneOffsetMs(instantMs, timeZone) === wallMs) {
    return instantMs;
  }
  // Clocks move forward, so the smaller of the two offsets is the one before the change.
  const offsetMs =
    skipped === "after"
      ? Math.min(firstOffsetMs, secondOffsetMs)
      : Math.max(firstOffsetMs, secondOffsetMs);
  return wallMs - offsetMs;
}

// One formatter per zone: building one costs far more than formatting, and charts ask per bucket.
const zoneFormats = new Map<string, Intl.DateTimeFormat>();

// Offsets by zone and quarter hour: every zone's offset changes only on a quarter hour, so one
// reading holds for the whole quarter. Charts ask for thousands per frame.
const quarterOffsets = new Map<string, number>();
const QUARTER_MS = 15 * MINUTE_MS;

/** How far `timeZone`'s clocks run ahead of UTC at `instantMs`. */
function zoneOffsetMs(instantMs: number, timeZone: string): number {
  const key = `${timeZone} ${Math.floor(instantMs / QUARTER_MS)}`;
  const cached = quarterOffsets.get(key);
  if (cached !== undefined) return cached;
  if (quarterOffsets.size > 50_000) quarterOffsets.clear();
  const offsetMs = readZoneOffsetMs(instantMs, timeZone);
  quarterOffsets.set(key, offsetMs);
  return offsetMs;
}

function readZoneOffsetMs(instantMs: number, timeZone: string): number {
  let format = zoneFormats.get(timeZone);
  if (format === undefined) {
    format = new Intl.DateTimeFormat("en-US", {
      timeZone,
      hourCycle: "h23",
      year: "numeric",
      month: "numeric",
      day: "numeric",
      hour: "numeric",
      minute: "numeric",
      second: "numeric",
    });
    zoneFormats.set(timeZone, format);
  }
  const parts = format.formatToParts(instantMs);
  const part = (type: Intl.DateTimeFormatPartTypes) =>
    Number(parts.find((candidate) => candidate.type === type)?.value);
  const wallMs = Date.UTC(
    part("year"),
    part("month") - 1,
    part("day"),
    part("hour"),
    part("minute"),
    part("second"),
  );
  return wallMs - (instantMs - (instantMs % 1000));
}

// The units a duration is counted in, largest first.
const DURATION_UNITS = [
  { ms: DAY_MS, letter: "d", name: "day" },
  { ms: HOUR_MS, letter: "h", name: "hour" },
  { ms: MINUTE_MS, letter: "m", name: "minute" },
] as const;
const MINUTE_UNIT = DURATION_UNITS[2];
// Only a typed range's search value counts weeks, past four digits of days.
const WEEK_UNIT = { ms: WEEK_MS, letter: "w", name: "week" } as const;
type DurationUnit = (typeof DURATION_UNITS)[number] | typeof WEEK_UNIT;

/**
 * The largest unit that counts `durationMs` whole, days only from `dayCountMin` of them, and with
 * a count no larger than `countMax`; undefined when none does.
 */
function wholeUnit(
  durationMs: number,
  { dayCountMin, countMax = Number.POSITIVE_INFINITY }: { dayCountMin: number; countMax?: number },
): DurationUnit | undefined {
  return DURATION_UNITS.find((unit) => {
    const count = durationMs / unit.ms;
    const countMin = unit.ms === DAY_MS ? dayCountMin : 1;
    return Number.isInteger(count) && count >= countMin && count <= countMax;
  });
}

/** A duration as a count of its largest whole unit: days from two whole days, else hours, else minutes. */
function durationCount(durationMs: number): { count: number; unitName: string } {
  const unit = wholeUnit(durationMs, { dayCountMin: 2 });
  return unit === undefined
    ? { count: Math.round(durationMs / MINUTE_MS), unitName: MINUTE_UNIT.name }
    : { count: durationMs / unit.ms, unitName: unit.name };
}

function countedWords(count: number, unitName: string): string {
  return `${count} ${unitName}${count === 1 ? "" : "s"}`;
}

/** A duration in words: "15 minutes", "24 hours" or "7 days", in days from two whole days. */
function durationWords(durationMs: number): string {
  const { count, unitName } = durationCount(durationMs);
  return countedWords(count, unitName);
}

/** The range as a control shows it: "Last 6 hours", "Since Oct 26, 22:00", or its two ends in `timeZone`. */
export function rangeLabel(range: TimeRange, timeZone: string): string {
  switch (range.kind) {
    case "relative":
      return `Last ${durationWords(range.durationMs)}`;
    case "since":
      return `Since ${dayTimeFormat(timeZone).format(range.startMs)}`;
    case "absolute":
      return dayTimeFormat(timeZone).formatRange(range.startMs, range.startMs + range.durationMs);
    default: {
      const unknown: never = range;
      throw new Error(`cannot label time range ${JSON.stringify(unknown)}`);
    }
  }
}

function dayTimeFormat(timeZone: string): Intl.DateTimeFormat {
  return new Intl.DateTimeFormat("en-US", {
    timeZone,
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    hourCycle: "h23",
  });
}

/**
 * A range in words for text beside its data, such as a panel's sub line: "last 24 hours", "since
 * Oct 26, 22:00", or its two ends in `timeZone`.
 */
export function rangePhrase(range: TimeRange, timeZone: string): string {
  const label = rangeLabel(range, timeZone);
  return range.kind === "absolute" ? label : `${label.charAt(0).toLowerCase()}${label.slice(1)}`;
}

/**
 * A range in words that follow a noun, as in an empty state ("No calls in the last 7 days"): "in
 * the last 24 hours", "since Oct 26, 22:00", or "from" and its two ends in `timeZone`.
 */
export function inRangePhrase(range: TimeRange, timeZone: string): string {
  const phrase = rangePhrase(range, timeZone);
  switch (range.kind) {
    case "relative":
      return `in the ${phrase}`;
    case "since":
      return phrase;
    case "absolute":
      return `from ${phrase}`;
    default: {
      const unknown: never = range;
      throw new Error(`cannot word time range ${JSON.stringify(unknown)}`);
    }
  }
}

/** A chart bucket in words, for a y title such as "$ per 4 hours": "per hour", "per day". */
export function bucketPhrase(bucket: Pick<CalendarBucketOutput, "count" | "unit">): string {
  return bucket.count === 1
    ? `per ${bucket.unit}`
    : `per ${countedWords(bucket.count, bucket.unit)}`;
}

/**
 * The next point normally starts where this one ends. Resolve the calendar boundary only
 * at the end of the series or across a longer interval, which may be a gap or a clock change.
 */
export function pointEndMs(
  times: readonly number[],
  index: number,
  bucket: CalendarBucketOutput,
): number {
  const startMs = times[index] ?? 0;
  const next = times[index + 1];
  return next !== undefined && next - startMs <= nominalSpanMs(bucket)
    ? next
    : bucketEndMs(startMs, bucket);
}

/**
 * The end of the bucket that starts at `startMs`, for a point with no next one: the next start
 * ClickHouse cuts in the bucket's zone. A minute bucket lasts its count of minutes, and an hour
 * bucket ends at the next local hour that is a multiple of its count from local midnight, so a
 * daylight-saving change lengthens or shortens it; either ends at the next local midnight at the
 * latest where the zone's offset isn't whole minutes or hours. A day or week bucket ends at a
 * later local midnight, so a day lasts 23 to 25 hours across a change. Exact but across a change
 * of other than whole quarter hours (Africa/Monrovia, 1972), which ClickHouse rounds.
 */
export function bucketEndMs(startMs: number, bucket: CalendarBucketOutput): number {
  const { count, time_zone: timeZone } = bucket;
  switch (bucket.unit) {
    case "minute": {
      // ClickHouse counts minutes from local midnight only in a zone whose offset was once a
      // fraction of a minute; only there does a bucket start off the epoch's minutes.
      const spanMs = count * MINUTE_MS;
      return startMs % spanMs === 0
        ? startMs + spanMs
        : Math.min(startMs + spanMs, midnightDaysFromMs(startMs, 1, timeZone));
    }
    case "hour":
      return Math.min(
        nextHourStartMs(startMs, count, timeZone),
        midnightDaysFromMs(startMs, 1, timeZone),
      );
    case "day":
      return midnightDaysFromMs(startMs, count, timeZone);
    case "week":
      return midnightDaysFromMs(startMs, 7 * count, timeZone);
    default: {
      const unknown: never = bucket.unit;
      throw new Error(`cannot end a bucket of unit ${String(unknown)}`);
    }
  }
}

/**
 * The start after `startMs` of a bucket of `count` hours in `timeZone`, before the next local
 * midnight: an hour on, or for more hours the first instant that shows the next local hour that is
 * a multiple of `count` from midnight, as ClickHouse cuts them.
 */
function nextHourStartMs(startMs: number, count: number, timeZone: string): number {
  // ClickHouse cuts single hours an hour apart, so the hour a fall-back repeats is two buckets.
  if (count === 1) return startMs + HOUR_MS;
  const startOffsetMs = zoneOffsetMs(startMs, timeZone);
  const wallMs = startMs + startOffsetMs;
  const wallDayMs = Math.floor(wallMs / DAY_MS) * DAY_MS;
  const spanMs = count * HOUR_MS;
  const nextWallMs = wallDayMs + (Math.floor((wallMs - wallDayMs) / spanMs) + 1) * spanMs;
  // A fall-back shows the hour twice and the first showing ends the bucket.
  const endOffsetMs = zoneOffsetMs(midnightDaysFromMs(startMs, 1, timeZone) - 1, timeZone);
  const showings = [startOffsetMs, endOffsetMs]
    .map((offsetMs) => nextWallMs - offsetMs)
    .filter(
      (instantMs) =>
        instantMs > startMs && instantMs + zoneOffsetMs(instantMs, timeZone) === nextWallMs,
    );
  if (showings.length > 0) return Math.min(...showings);

  // A spring-forward skips the hour, and the bucket ends where the clocks jump: the change lies
  // between the hour read with the offset after it and with the offset before it, to the second.
  let beforeMs = nextWallMs - endOffsetMs;
  let afterMs = nextWallMs - startOffsetMs;
  while (afterMs - beforeMs > 1000) {
    const middleMs = beforeMs + Math.floor((afterMs - beforeMs) / 2000) * 1000;
    if (zoneOffsetMs(middleMs, timeZone) === endOffsetMs) afterMs = middleMs;
    else beforeMs = middleMs;
  }
  return afterMs;
}

const UNIT_SPAN_MS = {
  minute: MINUTE_MS,
  hour: HOUR_MS,
  day: DAY_MS,
  week: WEEK_MS,
} as const satisfies Record<CalendarBucketOutput["unit"], number>;

/** A calendar bucket's width: a count of minutes, hours, days or weeks. */
export type BucketSpan = Pick<CalendarBucketOutput, "count" | "unit">;

/**
 * A bucket's span outside a daylight-saving change: its count of minutes, hours, 24-hour days or
 * 7-day weeks.
 */
export function nominalSpanMs(bucket: BucketSpan): number {
  return bucket.count * UNIT_SPAN_MS[bucket.unit];
}

const BUCKET_WIDEST = { count: 1, unit: "week" } as const satisfies BucketSpan;
// The calendar buckets a chart picks from, the finest that keeps a range within `BUCKET_COUNT_MAX`.
const BUCKETS = [
  { count: 1, unit: "minute" },
  { count: 5, unit: "minute" },
  { count: 15, unit: "minute" },
  { count: 1, unit: "hour" },
  { count: 4, unit: "hour" },
  { count: 12, unit: "hour" },
  { count: 1, unit: "day" },
  BUCKET_WIDEST,
] as const satisfies readonly BucketSpan[];
/**
 * What a time chart draws its buckets as, which sets how many it reads (web/DESIGN.md "Charts"):
 * bars stay wide enough to read at 48 at most. A line keeps up to 180 points. Compact lines keep
 * 60 so a stack in a phone's plot has room for about five pixels per point.
 */
export type ChartMark = "bars" | "lines" | "compact";
/** The most buckets a chart draws for each mark. */
export const BUCKET_COUNT_MAX = { bars: 48, lines: 180, compact: 60 } as const satisfies Record<
  ChartMark,
  number
>;
// The letter the metric API's `bucket` parameter names each unit by.
const BUCKET_UNIT_LETTERS = {
  minute: "m",
  hour: "h",
  day: "d",
  week: "w",
} as const satisfies Record<CalendarBucketOutput["unit"], string>;

/**
 * The bucket a chart over `range` is cut into: the finest of 1m, 5m, 15m, 1h, 4h, 12h, 1d and 1w
 * that fits the bucket budget for the mark (`ChartMark`), else a week. A range since an instant
 * is measured at `nowMs`. Compact lines keep the regular resolution for partial intervals.
 */
export function chartBucket(
  range: TimeRange,
  nowMs: number,
  { mark = "bars" }: { mark?: ChartMark } = {},
): BucketSpan {
  const { durationMs } = rangeSpan(range, nowMs);
  const finest = (budget: number) =>
    BUCKETS.find((candidate) => durationMs / nominalSpanMs(candidate) <= budget) ?? BUCKET_WIDEST;
  const bucket = finest(BUCKET_COUNT_MAX[mark]);
  // The previous period shifts by whole buckets. Rounding a custom range up further on a
  // phone would compare different calls for the same link. A range since an instant grows.
  if (mark === "compact" && (range.kind === "since" || durationMs % nominalSpanMs(bucket) !== 0)) {
    return finest(BUCKET_COUNT_MAX.lines);
  }
  return bucket;
}

/** `bucket` as the metric API's `bucket` parameter spells it, such as `4h`. */
export function bucketParam(bucket: BucketSpan): string {
  return `${bucket.count}${BUCKET_UNIT_LETTERS[bucket.unit]}`;
}

/**
 * The local midnight in `timeZone` that falls `days` calendar days from the day of `timeMs`: after
 * it, or before it for a negative `days`.
 */
export function midnightDaysFromMs(timeMs: number, days: number, timeZone: string): number {
  const wallDay = Math.floor((timeMs + zoneOffsetMs(timeMs, timeZone)) / DAY_MS);
  return zonedWallTimeMs((wallDay + days) * DAY_MS, timeZone);
}

/** What the current period is compared against: the period before it (the default), the same one a week back, or nothing. */
export const COMPARES = ["previous", "week", "off"] as const;
export type Compare = (typeof COMPARES)[number];

/** Each comparison's name, as the compare menu lists it and a compared value's row is labelled. */
export const COMPARE_NAMES = {
  previous: "Previous period",
  week: "Same period last week",
  off: "No comparison",
} as const satisfies Record<Compare, string>;

const DEFAULT_COMPARE: Compare = "previous";
const DEFAULT_RANGE: TimeRange = { kind: "relative", durationMs: 7 * DAY_MS };

// The parser reads at most four digits of a count.
const TYPED_COUNT_MAX = 9999;

/** The search value for `range`: its duration in the largest whole unit, its start and `now`, or its two ends in UTC. */
export function rangeSearchValue(range: TimeRange): string {
  switch (range.kind) {
    case "relative": {
      // Days from two, so a day reads `24h` and two `2d`; weeks only for counts of days past the
      // parser's four digits.
      const weekCount = range.durationMs / WEEK_MS;
      const unit =
        wholeUnit(range.durationMs, { dayCountMin: 2, countMax: TYPED_COUNT_MAX }) ??
        (Number.isInteger(weekCount) && weekCount <= TYPED_COUNT_MAX ? WEEK_UNIT : MINUTE_UNIT);
      return `${range.durationMs / unit.ms}${unit.letter}`;
    }
    case "since":
      return `${utcSeconds(range.startMs)}/now`;
    case "absolute":
      return `${utcSeconds(range.startMs)}/${utcSeconds(range.startMs + range.durationMs)}`;
    default: {
      const unknown: never = range;
      throw new Error(`cannot write time range ${JSON.stringify(unknown)}`);
    }
  }
}

function utcSeconds(ms: number): string {
  return new Date(ms - (ms % 1000)).toISOString().replace(".000Z", "Z");
}

/** A range the picker's parser reads, in its canonical form; undefined when it reads none. */
function canonicalRange(text: string): string | undefined {
  const parsed = parseTimeRange(text, { nowMs: Date.now(), timeZone: "UTC" });
  return parsed === null ? undefined : rangeSearchValue(parsed);
}

/**
 * The root route's search: `range` is a duration such as `7d`, a start up to now such as
 * `2026-10-26T22:00:00Z/now`, or an ISO 8601 interval such as
 * `2026-10-26T22:00:00Z/2026-10-27T01:30:00Z`, rewritten to that canonical form; `compare` is
 * absent for the default, the previous period; `zone` is the IANA time zone the reader picked,
 * absent for the default (`metricTimeZone`). A value it can't read falls back to the default, so a
 * bad link shows the last 7 days against the previous period.
 */
// `.catch(undefined)` rather than leaving the key out: the router spreads the raw search under the
// validated one, so a bad value has to be overwritten.
export const timeSearchSchema = z.object({
  range: z.string().transform(canonicalRange).optional().catch(undefined),
  compare: z.enum(COMPARES).optional().catch(undefined),
  zone: z.string().optional().catch(undefined),
});

export type TimeSearch = z.output<typeof timeSearchSchema>;

/** Which global time controls a page uses. */
export type TimeUse = "compare" | "range" | "none";

declare module "@tanstack/react-router" {
  interface StaticDataRouteOption {
    /** The time controls this page reads (`useTimeWindow`): "compare", "range" (when unset) or "none", which greys them out. */
    time?: TimeUse;
  }
}

/** The range a validated search names; the last 7 days when it names none. */
export function searchRange(search: TimeSearch): TimeRange {
  // The value was validated into canonical form, which carries no local time, and a start before
  // now, so no clock is read here.
  return search.range === undefined
    ? DEFAULT_RANGE
    : (parseTimeRange(search.range, { nowMs: Number.POSITIVE_INFINITY, timeZone: "UTC" }) ??
        DEFAULT_RANGE);
}

/** The comparison a validated search names; the previous period when it names none. */
export function searchCompare(search: TimeSearch): Compare {
  return search.compare ?? DEFAULT_COMPARE;
}

/** The search value for `compare`: absent for the default, so the URL leaves it out. */
export function compareSearchValue(compare: Compare): Compare | undefined {
  return compare === DEFAULT_COMPARE ? undefined : compare;
}

/**
 * A half-open span of time, from `startMs` (included) for `durationMs`, in epoch milliseconds.
 *
 * @public for the helpers feature pages write over a window's spans.
 */
export interface TimeSpan {
  readonly startMs: number;
  readonly durationMs: number;
}

/** The window's spans compared against an earlier span of the same length. */
interface ComparedSpans extends TimeSpan {
  readonly compare: Exclude<Compare, "off">;
  /** The span `compare` names: the one just before, or the same one a week back. */
  readonly previous: TimeSpan;
}

/** The window's spans with no comparison. */
interface UncomparedSpans extends TimeSpan {
  readonly compare: "off";
  readonly previous: null;
}

/** The global time window as absolute times at one moment, with the span it is compared against. */
export type WindowSpans = ComparedSpans | UncomparedSpans;

/**
 * The global time range and comparison, as the URL names them. A refresh leaves it unchanged: a
 * range up to now gets its end only when a query resolves it with `windowSpans`.
 */
export interface TimeWindow {
  readonly range: TimeRange;
  readonly compare: Compare;
}

/** How often a read of the running sessions polls, so they come and go while a page is open. */
export const RUNNING_POLL_MS = 30 * 1000;

/** The window a URL that names none reads: the last 7 days against the previous period. */
export const DEFAULT_WINDOW: TimeWindow = { range: DEFAULT_RANGE, compare: DEFAULT_COMPARE };

/** The last hour, for a page's context line, whatever range the top bar shows. */
export const LAST_HOUR: TimeWindow = {
  range: { kind: "relative", durationMs: HOUR_MS },
  compare: "off",
};

/** `range` as absolute times, with a relative or open-ended range ending at `nowMs`. */
export function rangeSpan(range: TimeRange, nowMs: number): TimeSpan {
  switch (range.kind) {
    case "relative":
      return { startMs: nowMs - range.durationMs, durationMs: range.durationMs };
    case "since":
      return { startMs: range.startMs, durationMs: Math.max(0, nowMs - range.startMs) };
    case "absolute":
      return { startMs: range.startMs, durationMs: range.durationMs };
    default: {
      const unknown: never = range;
      throw new Error(`cannot resolve time range ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * `timeWindow` as absolute times, with a range up to now ending at `nowMs`. The previous period
 * starts the range's length back rounded up to a whole number of the chart's `bucket`s and lasts
 * the range's length, both taken on the clock of `timeZone`, the zone the chart's buckets are cut
 * in, so its buckets cut at the same phase as the range's and point i of each lines up, across a
 * daylight-saving change too, and it ends at or before the range starts; a week back is a whole
 * number of every chart bucket.
 */
export function windowSpans(
  timeWindow: TimeWindow,
  nowMs: number,
  bucket: BucketSpan,
  timeZone: string,
): WindowSpans {
  const span = rangeSpan(timeWindow.range, nowMs);
  const { compare } = timeWindow;
  if (compare === "off") {
    return { ...span, compare, previous: null };
  }
  const bucketMs = nominalSpanMs(bucket);
  const shiftMs = compare === "week" ? WEEK_MS : Math.ceil(span.durationMs / bucketMs) * bucketMs;
  const previousWallStartMs = span.startMs + zoneOffsetMs(span.startMs, timeZone) - shiftMs;
  const startMs = shiftedStartMs(previousWallStartMs, bucket, timeZone);
  // An end the zone skips lands before the change, which keeps it at or before the range's start.
  const endMs = zonedWallTimeMs(previousWallStartMs + span.durationMs, timeZone, {
    skipped: "before",
  });
  return { ...span, compare, previous: { startMs, durationMs: endMs - startMs } };
}

/**
 * The instant clocks in `timeZone` show a compared period's start `wallMs`. A start the zone skips
 * lands after the change when that is still in the chart `bucket` the start names, which the
 * change then opens (a 4-hour bucket from a skipped midnight starts at 01:00), and before the
 * change when the change skips that whole bucket, so the period starts in the bucket before it
 * rather than a bucket late (02:30 in hour buckets, where no 02:00 bucket is cut, lands at 01:30).
 */
function shiftedStartMs(wallMs: number, bucket: BucketSpan, timeZone: string): number {
  const afterMs = zonedWallTimeMs(wallMs, timeZone);
  const bucketMs = nominalSpanMs(bucket);
  // Weeks start on Monday, four days after the Thursday the epoch fell on.
  const originMs = bucket.unit === "week" ? 4 * DAY_MS : 0;
  const bucketOf = (bucketWallMs: number) => Math.floor((bucketWallMs - originMs) / bucketMs);
  return bucketOf(afterMs + zoneOffsetMs(afterMs, timeZone)) === bucketOf(wallMs)
    ? afterMs
    : zonedWallTimeMs(wallMs, timeZone, { skipped: "before" });
}

/**
 * The span `timeWindow`'s compared period covers at `nowMs`, shifted on the clock of `timeZone`
 * (`windowSpans`). Throws without a zone or a comparison, which a caller skips instead.
 */
function previousSpan(
  timeWindow: TimeWindow,
  nowMs: number,
  bucket: BucketSpan,
  timeZone: string | undefined,
): TimeSpan {
  if (timeZone === undefined) {
    throw new Error("cannot fetch a compared period without the time zone its chart is cut in");
  }
  const { previous } = windowSpans(timeWindow, nowMs, bucket, timeZone);
  if (previous === null) {
    throw new Error("cannot fetch the previous period of a window with no comparison");
  }
  return previous;
}

/** A span as the API's windowed endpoints take it: RFC 3339 instants, with `to` excluded. */
export interface ApiSpan {
  readonly from: string;
  readonly to: string;
}

/** The names an endpoint's params give a span's start and end, such as `range_start`. */
export interface SpanParams {
  readonly from: string;
  readonly to: string;
}

/** The span params of most windowed endpoints, `from` and `to`. */
const API_SPAN_PARAMS: SpanParams = { from: "from", to: "to" };

/** Which of a window's spans a query reads: the range, or the span it is compared against. */
export type WindowPeriod = "current" | "previous";

/** What `windowQueryOptions` reads of a generated endpoint's query options. */
interface EndpointQueryOptions {
  readonly queryKey: QueryKey;
  readonly queryFn?: QueryFunction | SkipToken | undefined;
}

/**
 * Query options for a generated endpoint over the global window, from `optionsFor`, which builds
 * the endpoint's generated options for a span and a bucket in the API's spelling (`bucketParam`):
 * `bucket` when given, else the window's chart bucket (`chartBucket`), picked for the window at
 * `nowMs`, which a page takes from its route's loader so the loader's prefetch and the page key the
 * same bucket. The key is the generated one with the span's params (`spanParams`) replaced by the
 * window's range, `period` and bucket, and for a `previous` read its comparison, so a refresh refetches the same key and a failed
 * one keeps the last data; any other parameter stays in it as the fetch sends it. A read that sends
 * no bucket, such as a total, still names it, since its compared span is shifted by it. A
 * `previous` read takes the `timeZone` its chart is cut in, since its span is shifted on that
 * zone's clock (`windowSpans`), and its key names it; the caller skips it until the zone is known.
 * The query function resolves the span when the fetch runs and passes Query's context, with its
 * `signal`, to the generated one. The previous period of a window with no comparison is skipped
 * (`skipToken`).
 *
 * ```ts
 * const timeWindow = useTimeWindow();
 * const { nowMs } = getRouteApi("/usage/").useLoaderData();
 * const spend = useQuery(
 *   windowQueryOptions(timeWindow, nowMs, (span, bucket) =>
 *     metricPagesQueryOptions("spend", { ...span, bucket, time_zone: timeZone }),
 *   ),
 * );
 * ```
 */
export function windowQueryOptions<TOptions extends EndpointQueryOptions>(
  timeWindow: TimeWindow,
  nowMs: number,
  optionsFor: (span: ApiSpan, bucket: string) => TOptions,
  {
    period = "current",
    timeZone,
    bucket,
    mark = "bars",
    spanParams = API_SPAN_PARAMS,
  }: {
    period?: WindowPeriod;
    timeZone?: string | undefined;
    bucket?: BucketSpan | undefined;
    /** What the read's chart draws, which sets its bucket when `bucket` is absent. */
    mark?: ChartMark;
    /**
     * The params the endpoint's key names the span by, which the window replaces; `from` and `to`
     * when absent.
     */
    spanParams?: SpanParams;
  } = {},
): TOptions {
  // A range since an instant grows, so its chart bucket is picked once, at `nowMs`.
  return windowKeyedOptions(timeWindow, bucket ?? chartBucket(timeWindow.range, nowMs, { mark }), {
    spanParams,
    keyParams: {
      period,
      // The range's own read doesn't depend on the comparison, so changing it keeps that read cached.
      ...(period === "previous" ? { compare: timeWindow.compare } : {}),
      // Apart from the API's `time_zone`, so a compared total's key never equals its chart's.
      ...(period === "previous" && timeZone !== undefined ? { shift_time_zone: timeZone } : {}),
    },
    isSkipped: period === "previous" && timeWindow.compare === "off",
    keyOptions: (param) => optionsFor({ from: "", to: "" }, param),
    optionsAt: (keyedBucket, param, fetchMs) => {
      const span =
        period === "current"
          ? rangeSpan(timeWindow.range, fetchMs)
          : previousSpan(timeWindow, fetchMs, keyedBucket, timeZone);
      return optionsFor(apiSpan(span), param);
    },
  });
}

/** A window's range and the span it is compared against, as the API's windowed endpoints take them. */
export interface ApiWindowSpans {
  readonly current: ApiSpan;
  /** The compared span; null when the window compares nothing. */
  readonly compared: ApiSpan | null;
}

/**
 * Query options for a generated endpoint that reads both of the global window's spans, its range
 * and the span it is compared against, in one request, from `optionsFor`, which builds the
 * endpoint's generated options for both spans and the chart bucket. Keyed and resolved as
 * `windowQueryOptions` keys and resolves each period: the key names the window's range,
 * comparison and bucket and `timeZone`, the zone the compared span is shifted on, and the query
 * function resolves both spans when the fetch runs. It is skipped while the zone is undefined,
 * until the install's zones load.
 */
export function pairedWindowQueryOptions<TOptions extends EndpointQueryOptions>(
  timeWindow: TimeWindow,
  nowMs: number,
  timeZone: string | undefined,
  optionsFor: (spans: ApiWindowSpans, bucket: string) => TOptions,
  {
    mark = "bars",
  }: {
    /** What the read's chart draws, which sets its bucket. */
    mark?: ChartMark;
  } = {},
): TOptions {
  const keyOptions = (param: string) =>
    optionsFor({ current: { from: "", to: "" }, compared: null }, param);
  // A range since an instant grows, so its chart bucket is picked once, at `nowMs`.
  const bucket = chartBucket(timeWindow.range, nowMs, { mark });
  // A skipped local hour can fall inside a compact bucket. Shift both displays by the
  // regular line interval so the same link compares the same calls on every screen.
  const shiftBucket =
    mark === "compact" ? chartBucket(timeWindow.range, nowMs, { mark: "lines" }) : bucket;
  return windowKeyedOptions(timeWindow, bucket, {
    spanParams: API_SPAN_PARAMS,
    keyParams: {
      compare: timeWindow.compare,
      ...(timeZone === undefined ? {} : { shift_time_zone: timeZone }),
    },
    isSkipped: timeZone === undefined,
    keyOptions,
    optionsAt: (_bucket, param, fetchMs) => {
      // No fetch runs while the zone is undefined: the query is skipped.
      if (timeZone === undefined) return keyOptions(param);
      const {
        previous,
        compare: _compare,
        ...current
      } = windowSpans(timeWindow, fetchMs, shiftBucket, timeZone);
      const spans = {
        current: apiSpan(current),
        compared: previous === null ? null : apiSpan(previous),
      };
      return optionsFor(spans, param);
    },
  });
}

/** A reader of the global window, as `windowKeyedOptions` keys and resolves it. */
interface WindowReader<TOptions> {
  /** The params its key names the span by, which the window's params replace. */
  readonly spanParams: SpanParams;
  /** What its key names beside the window's range and bucket, and its comparison when it reads a compared span. */
  readonly keyParams: Record<string, string>;
  /** Whether the query is skipped (`skipToken`). */
  readonly isSkipped: boolean;
  /** The endpoint's generated options for the bucket `param` over any spans, for the key. */
  readonly keyOptions: (param: string) => TOptions;
  /**
   * The endpoint's generated options for `bucket`, `param` in the API's spelling, over the spans
   * the window covers at `fetchMs`.
   */
  readonly optionsAt: (bucket: BucketSpan, param: string, fetchMs: number) => TOptions;
}

/**
 * The generated options a window reader builds for `timeWindow` in `bucket`s, keyed on the
 * window and resolving its spans when the fetch runs, as `windowQueryOptions` describes: the
 * keying and fetch-time resolution `windowQueryOptions` and `pairedWindowQueryOptions` share.
 */
function windowKeyedOptions<TOptions extends EndpointQueryOptions>(
  timeWindow: TimeWindow,
  bucket: BucketSpan,
  { spanParams, keyParams, isSkipped, keyOptions, optionsAt }: WindowReader<TOptions>,
): TOptions {
  // The fetch cuts and shifts by the bucket its key names.
  const param = bucketParam(bucket);
  // The spans are read only through the query function, so any spans build the key.
  const options = keyOptions(param);
  const windowParams = {
    range: rangeSearchValue(timeWindow.range),
    bucket: param,
    ...keyParams,
  };
  // The generated key with the window in its params keeps the key's data type.
  // oxlint-disable-next-line typescript/no-unsafe-type-assertion -- only the params' span changed
  const queryKey = options.queryKey.map((part) =>
    withWindowParams(part, spanParams, windowParams),
  ) as unknown as TOptions["queryKey"];
  if (isSkipped) {
    return { ...options, queryKey, queryFn: skipToken };
  }
  // oxlint-disable-next-line @tanstack/query/exhaustive-deps -- the key holds the window's range and comparison, the bucket and the reader's own params
  return {
    ...options,
    queryKey,
    queryFn: (context: QueryFunctionContext) => {
      const { queryFn } = optionsAt(bucket, param, Date.now());
      if (typeof queryFn !== "function") {
        throw new Error("cannot fetch a windowed query without its query function");
      }
      return queryFn(context);
    },
  };
}

/** `part` of a query key, with the window in place of the span's params if it has them. */
function withWindowParams(
  part: unknown,
  { from, to }: SpanParams,
  windowParams: Record<string, string>,
): unknown {
  if (typeof part !== "object" || part === null || !(from in part) || !(to in part)) {
    return part;
  }
  const params = Object.entries(part).filter(([name]) => name !== from && name !== to);
  return { ...Object.fromEntries(params), ...windowParams };
}

export function apiSpan({ startMs, durationMs }: TimeSpan): ApiSpan {
  return {
    from: new Date(startMs).toISOString(),
    to: new Date(startMs + durationMs).toISOString(),
  };
}

/**
 * The global time window. A page reads a generated endpoint over it with `windowQueryOptions`,
 * which resolves its times when each fetch runs, so the top bar's refresh refetches the same key:
 * a failed refetch keeps the last data, which then reads as stale.
 */
export function useTimeWindow(): TimeWindow {
  const search = useSearch({ from: "__root__" });
  return { range: searchRange(search), compare: searchCompare(search) };
}

/** The time controls the deepest matched route declares in its `staticData`. */
export function usePageTimeUse(): TimeUse {
  return useMatches({ select: (matches) => matches.at(-1)?.staticData.time ?? "range" });
}
