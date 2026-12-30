import { formatAxisMoment, formatCount, formatValue } from "./format";
import type { ChartUnit } from "./format";
import type { ChartSeries } from "./series";

/** At most this many bars or points in a sparkline, so each stays wide enough to hover. */
const SPARK_MARKS_MAX = 28;

/** One series as a sparkline draws it: its id and its values. */
type SparkSeries = Pick<ChartSeries, "id" | "values">;

/** A sparkline's series and hover labels, `Spark`'s `series` and `labels`. */
interface LabelledSpark {
  series: SparkSeries[];
  labels: string[];
}

/**
 * `series` with neighbouring buckets merged into at most `SPARK_MARKS_MAX` marks by `merge`, which
 * takes a mark's reported values (never empty; a mark with none is null), and each mark's start in
 * `times`, or undefined past its end.
 */
function mergedMarks(
  series: readonly SparkSeries[],
  times: readonly number[],
  merge: (present: readonly number[]) => number,
): { series: SparkSeries[]; startsMs: Array<number | undefined> } {
  const length = Math.max(0, ...series.map((one) => one.values.length));
  const width = Math.max(1, Math.ceil(length / SPARK_MARKS_MAX));
  const markCount = Math.ceil(length / width);
  return {
    series: series.map((one) => ({
      id: one.id,
      values: Array.from({ length: markCount }, (_, mark) => {
        const present = one.values
          .slice(mark * width, (mark + 1) * width)
          .filter((value): value is number => value !== null);
        return present.length === 0 ? null : merge(present);
      }),
    })),
    startsMs: Array.from({ length: markCount }, (_, mark) => times[mark * width]),
  };
}

/** A point's values in `unit`: one value, the range of several, or "no value" for none. */
function readingOf(values: readonly number[], unit: ChartUnit): string {
  if (values.length === 0) return "no value";
  const low = Math.min(...values);
  const high = Math.max(...values);
  return low === high
    ? formatValue(low, unit)
    : `${formatValue(low, unit)}–${formatValue(high, unit)}`;
}

/**
 * A bars sparkline's series and hover labels: neighbouring buckets summed into at most
 * `SPARK_MARKS_MAX` bars, each labelled with when its stretch starts and its total, such as
 * "Nov 14, 13:00 · 1,234 records". `times` are the buckets' starts over `spanMs`.
 */
export function sparkBars(
  series: readonly SparkSeries[],
  times: readonly number[],
  { noun, spanMs }: { noun: string; spanMs: number },
): LabelledSpark {
  const merged = mergedMarks(series, times, (present) =>
    present.reduce((sum, value) => sum + value, 0),
  );
  const labels = merged.startsMs.map((startMs, bar) => {
    const total = merged.series.reduce((sum, one) => sum + (one.values[bar] ?? 0), 0);
    const when =
      startMs === undefined ? `Bar ${String(bar + 1)}` : formatAxisMoment(startMs, spanMs);
    return `${when} · ${formatCount(total)} ${noun}`;
  });
  return { series: merged.series, labels };
}

/**
 * A line sparkline's series and hover labels: neighbouring points averaged into at most
 * `SPARK_MARKS_MAX` points, as `Spark` merges an unlabelled line, each labelled with when its
 * stretch starts and its value in `unit`, or the range of its series' values, such as
 * "Nov 14, 13:00 · 84.0%" or "Nov 14, 13:00 · 62.0%–84.0%". `times` are the points' times over
 * `spanMs`.
 */
export function sparkLine(
  series: readonly SparkSeries[],
  times: readonly number[],
  { unit, spanMs }: { unit: ChartUnit; spanMs: number },
): LabelledSpark {
  const merged = mergedMarks(
    series,
    times,
    (present) => present.reduce((sum, value) => sum + value, 0) / present.length,
  );
  const labels = merged.startsMs.map((startMs, point) => {
    const values = merged.series
      .map((one) => one.values[point] ?? null)
      .filter((value) => value !== null);
    const when =
      startMs === undefined ? `Point ${String(point + 1)}` : formatAxisMoment(startMs, spanMs);
    return `${when} · ${readingOf(values, unit)}`;
  });
  return { series: merged.series, labels };
}
