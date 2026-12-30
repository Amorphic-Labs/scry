import { moneyText } from "#/lib/billing";
import type { MoneyKind } from "#/lib/billing";
import { formatValue } from "./format";
import type { ChartUnit } from "./format";

/** One named series of values, aligned with its chart's buckets; `null` is a bucket without data. */
export interface ChartSeries {
  /** The entity the series stands for: a harness or model id, or the caller's own key. */
  readonly id: string;
  readonly name: string;
  readonly values: ReadonlyArray<number | null>;
  /**
   * The series' value over the whole range, which its legend shows: the page's own query with no
   * bucket, never a combination of `values`, since a percentile, a ratio or a distinct count
   * doesn't add up. Without it the legend shows no overall value.
   */
  readonly overall?: number;
  /**
   * What the series' overall value is made of, shown when its legend value is hovered, such as spend by
   * billing kind ("API $212.40 · Plan value ≈$112.77").
   */
  readonly detail?: string;
  /**
   * The kind of money a `usd` series is, whose prefix every figure it shows carries in place of the
   * chart's: its key's, its tooltip rows' and its part in a total's split, such as one billing
   * kind's part of a spend.
   */
  readonly moneyKind?: MoneyKind;
}

/**
 * What a chart shows, in TanStack Query's status words: a skeleton of its axes while pending, the
 * message and a retry on error, and the data on success.
 */
export type ChartState<TData> =
  | { readonly status: "pending" }
  | {
      readonly status: "error";
      readonly message: string;
      readonly detail?: string | null;
      readonly onRetry: () => void;
    }
  | { readonly status: "success"; readonly data: TData };

/** Namespace a recorded series separately from totals, comparisons and annotations on the same plot. */
export function dataSeriesId(id: string): string {
  return `series:${id}`;
}

/** Whether any series holds at least one value. */
export function hasValues(
  series: ReadonlyArray<{ readonly values: ReadonlyArray<number | null> }>,
): boolean {
  return series.some((s) => s.values.some((value) => value !== null));
}

/**
 * The `keepCount` series with the largest totals, largest first, and the rest summed into one
 * "Other", which every color job paints grey; the table beside the chart lists every series. A
 * bucket stays null in "Other" when every folded series is null there.
 */
export function foldedSeries(series: readonly ChartSeries[], keepCount: number): ChartSeries[] {
  const ranked = [...series];
  ranked.sort((a, b) => sumOf(b.values) - sumOf(a.values) || a.id.localeCompare(b.id));
  if (ranked.length <= keepCount) return ranked;
  const rest = ranked.slice(keepCount);
  const values = bucketTotals(
    rest.map((s) => s.values),
    Math.max(...rest.map((s) => s.values.length)),
  );
  return [...ranked.slice(0, keepCount), { id: "other", name: "Other", values }];
}

/** The values that aren't null. */
export function presentValues(values: ReadonlyArray<number | null>): number[] {
  return values.filter((value) => value !== null);
}

/** The sum of the values that aren't null; 0 when there are none. */
export function sumOf(values: ReadonlyArray<number | null>): number {
  return presentValues(values).reduce((sum, value) => sum + value, 0);
}

/** The first `bucketCount` buckets' sums over `series`; null where no series has a value. */
export function bucketTotals(
  series: ReadonlyArray<ReadonlyArray<number | null>>,
  bucketCount: number,
): Array<number | null> {
  return Array.from({ length: bucketCount }, (_, k) => {
    const present = presentValues(series.map((values) => values[k] ?? null));
    return present.length === 0 ? null : sumOf(present);
  });
}

/**
 * `value` in a chart's `unit`: money with `kind`'s prefix, or bare, as money spent, without a kind.
 */
export function chartValueText(
  value: number,
  unit: ChartUnit,
  kind: MoneyKind | undefined,
): string {
  return unit === "usd" && kind !== undefined ? moneyText(kind, value) : formatValue(value, unit);
}

/**
 * A figure of `series` in its chart's `unit` (`chartValueText`): money with the series' own kind's
 * prefix, or else the chart's `moneyKind`'s.
 */
export function seriesValueText(
  series: Pick<ChartSeries, "moneyKind">,
  value: number,
  { unit, moneyKind }: { unit: ChartUnit; moneyKind: MoneyKind | undefined },
): string {
  return chartValueText(value, unit, series.moneyKind ?? moneyKind);
}
