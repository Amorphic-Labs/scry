import type { MetricResponseOutput } from "@scry/api/model";
import type { ChartUnit } from "#/components/charts/format";
import { formatAxisMoment, formatWeekdayDay, hourOfDay } from "#/components/charts/format";
import type { StackedTimeData } from "#/components/charts/options";
import { BILLING_NAMES, MONEY_KIND_OF, basisKinds } from "#/lib/billing";
import type { BillingKind, SpendBasis } from "#/lib/billing";
import { dimensionOf } from "#/lib/metric-pages";
import { bucketedTimes, pointValue } from "#/lib/metric-reads";
import { BUCKET_COUNT_MAX, DAY_MS } from "#/lib/time-range";

// Pure transforms for Activity by hour and Tokens per day: per-hour and per-day sums of one usage
// metric, new tokens leaving cache reads out and money counting the top bar's basis alone.

/** What Activity by hour counts, in its switch's order. */
export const ACTIVITY_MEASURES = ["tokens", "spend", "calls"] as const;

/** One of Activity by hour's measures. */
export type ActivityMeasure = (typeof ACTIVITY_MEASURES)[number];

/** What the charts add up: spend's money toward the top bar's `basis`, or a count. */
export type ActivityQuantity =
  | { readonly measure: "spend"; readonly basis: SpendBasis }
  | { readonly measure: Exclude<ActivityMeasure, "spend"> };

/** A measure's metric, the value it sums, how it's grouped, and how it reads. */
interface ActivityMetric {
  readonly metricId: string;
  readonly value: string;
  /** Tokens keep their kind, so cache reads drop out; money keeps its billing kind. */
  readonly groupBy: readonly string[];
  readonly unit: ChartUnit;
  /** The switch's label. */
  readonly name: string;
  /** What a cell holds, such as "new tokens". */
  readonly valueLabel: string;
}

export const ACTIVITY_METRICS = {
  tokens: {
    metricId: "scry.tokens",
    value: "tokens",
    groupBy: ["kind"],
    unit: "count",
    name: "Tokens",
    valueLabel: "new tokens",
  },
  // The money toward the top bar's basis, by billing kind.
  spend: {
    metricId: "usage.cost_estimated",
    value: "cost_estimated",
    groupBy: ["billing_kind"],
    unit: "usd",
    name: "Cost",
    valueLabel: "cost",
  },
  calls: {
    metricId: "usage.calls",
    value: "calls",
    groupBy: [""],
    unit: "count",
    name: "Calls",
    valueLabel: "model calls",
  },
} as const satisfies Record<ActivityMeasure, ActivityMetric>;

/** How many days Activity by hour shows at most. */
export const ACTIVITY_DAYS = 7;

/** How many weeks the token calendar shows. */
export const CALENDAR_WEEKS = 12;

/**
 * `quantity`'s value over `response`'s series at bucket `index`: spend's billing kinds of its
 * basis, or a count's every series but cache reads, which track context length rather than work.
 */
function bucketSum(
  response: MetricResponseOutput,
  quantity: ActivityQuantity,
  index: number,
): number {
  const { value } = ACTIVITY_METRICS[quantity.measure];
  if (quantity.measure !== "spend") return kindSum(response, value, index, null);
  return basisKinds(quantity.basis).reduce(
    (sum, kind) => sum + kindSum(response, value, index, kind),
    0,
  );
}

/** What a bucket sum adds: every series but cache reads (null), or one billing kind. */
type SumKind = BillingKind | null;

/** `bucketSum`'s part from billing kind `kind`, or from every series when the answer has none. */
function kindSum(
  response: MetricResponseOutput,
  value: string,
  index: number,
  kind: SumKind,
): number {
  const hasKind = response.dimensions.includes("kind");
  const hasBilling = response.dimensions.includes("billing_kind");
  if ((kind === null) === hasBilling) return 0;
  let sum = 0;
  for (const series of response.series) {
    if (hasKind && dimensionOf(response, series, "kind") === "cache_read") continue;
    if (kind !== null && dimensionOf(response, series, "billing_kind") !== kind) continue;
    sum += pointValue(response, series.points[index], value) ?? 0;
  }
  return sum;
}

/**
 * Bars while the buckets stay wide enough to read (web/DESIGN.md "Charts"), else one line per
 * series: a week by the hour is 168 buckets, which bars draw as hairlines or less.
 */
export function activityShape(bucketCount: number): "bars" | "lines" {
  return bucketCount <= BUCKET_COUNT_MAX.bars ? "bars" : "lines";
}

/**
 * `quantity` per bucket as bars over time: spend's money toward its basis stacked by billing
 * kind, the tooltip naming that split; tokens and calls as one bar.
 */
export function activityBars(
  response: MetricResponseOutput,
  quantity: ActivityQuantity,
): StackedTimeData {
  const bucketed = bucketedTimes(response);
  const { value, name } = ACTIVITY_METRICS[quantity.measure];
  const valuesOf = (kind: SumKind) =>
    bucketed.times.map((_, index) => kindSum(response, value, index, kind));
  if (quantity.measure !== "spend") {
    return {
      ...bucketed,
      series: [
        {
          id: quantity.measure,
          name: quantity.measure === "tokens" ? "New tokens" : name,
          values: valuesOf(null),
        },
      ],
      totalSplit: null,
    };
  }
  const series = basisKinds(quantity.basis).map((kind) => ({
    id: kind,
    name: BILLING_NAMES[kind],
    moneyKind: MONEY_KIND_OF[kind],
    values: valuesOf(kind),
  }));
  return { ...bucketed, series, totalSplit: series };
}

/** One hour of a day: when it starts, in epoch milliseconds, and its sum. */
interface HourValue {
  readonly startMs: number;
  readonly value: number;
}

/** One day per hour: the day's name, and its sums by hour of the day. */
type HourlyDay = [day: string, hours: Array<HourValue | null>];

/** The last days of a measure per hour, which the busiest hours read. */
export interface HourlyDays {
  /** Each day's sums by hour of the day, in order. */
  readonly days: readonly HourlyDay[];
  /** The zone the days and hours are in, which the buckets were cut in. */
  readonly timeZone: string;
}

/**
 * The last `ACTIVITY_DAYS` days `response`, `quantity` per hour, covers, in order, each hour's
 * sum and the day both in the zone its buckets were cut in; null for an hour the answer has no
 * bucket for, such as one after now.
 */
export function hourlyDays(response: MetricResponseOutput, quantity: ActivityQuantity): HourlyDays {
  const { times, bucket } = bucketedTimes(response);
  // A day's hours by the day's name; days come in order, since the buckets do.
  const days = new Map<string, Array<HourValue | null>>();
  for (const [index, timeMs] of times.entries()) {
    const day = formatWeekdayDay(timeMs, bucket.time_zone);
    const hours = days.get(day) ?? Array.from({ length: 24 }, (): HourValue | null => null);
    const hour = hourOfDay(timeMs, bucket.time_zone);
    // When clocks fall back, the repeated hour adds into the first one's cell.
    const earlier = hours[hour];
    hours[hour] = {
      startMs: earlier?.startMs ?? timeMs,
      value: (earlier?.value ?? 0) + bucketSum(response, quantity, index),
    };
    days.set(day, hours);
  }
  // The read starts at the first day's midnight, so this cut only guards a longer answer.
  return { days: [...days].slice(-ACTIVITY_DAYS), timeZone: bucket.time_zone };
}

/** How many of the chart's busiest hours list under it. */
export const BUSY_HOUR_COUNT = 5;

/** One of the chart's busiest hours. */
export interface BusyHour {
  /** The hour as text beside a chart names a moment, such as "3 Tue, 14:00". */
  readonly label: string;
  readonly value: number;
}

/**
 * The `BUSY_HOUR_COUNT` hours with a nonzero sum in `days`, the largest first, then the earliest.
 */
export function busiestHours({ days, timeZone }: HourlyDays): BusyHour[] {
  const hours = days.flatMap(([, dayHours]) =>
    dayHours.flatMap((hour) =>
      hour === null || hour.value === 0
        ? []
        : [
            {
              label: formatAxisMoment(hour.startMs, ACTIVITY_DAYS * DAY_MS, { timeZone }),
              value: hour.value,
            },
          ],
    ),
  );
  // The hours run in time order and the sort is stable, so equal sums stay earliest first.
  hours.sort((a, b) => b.value - a.value);
  return hours.slice(0, BUSY_HOUR_COUNT);
}

/** The weekdays as `Intl` names them in English, Monday first. */
const WEEKDAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"] as const;

// Built once per zone.
const weekdayFormats = new Map<string, Intl.DateTimeFormat>();

/** The weekday `timeMs` falls on in `timeZone`, Monday 0 to Sunday 6. */
export function weekdayIndex(timeMs: number, timeZone: string): number {
  const format =
    weekdayFormats.get(timeZone) ??
    new Intl.DateTimeFormat("en-US", { weekday: "short", timeZone });
  weekdayFormats.set(timeZone, format);
  const name = format.format(timeMs);
  const index = WEEKDAYS.findIndex((weekday) => weekday === name);
  if (index === -1) throw new Error(`cannot read weekday ${name}`);
  return index;
}
