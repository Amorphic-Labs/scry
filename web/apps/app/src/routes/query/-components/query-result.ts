import type { QueryResultOutput } from "@scry/api/model";
import { parseTimeRange } from "#/lib/time-range";

/** Longest SQL text accepted in Query links and browser history. */
export const QUERY_SQL_LENGTH_MAX = 100_000;

/** Available forms for charted query results, with their control labels. */
export const QUERY_SHAPES = [
  { shape: "line", label: "Line" },
  { shape: "bars", label: "Bars" },
  { shape: "stacked", label: "Stacked" },
] as const;

/** One of the chart forms offered for a query result. */
export type QueryShape = (typeof QUERY_SHAPES)[number]["shape"];

/** A cell as copied or exported, preserving quoted 64-bit integers and nested JSON. */
export function cellText(cell: unknown): string {
  if (cell === null || cell === undefined) return "null";
  return typeof cell === "string" ? cell : JSON.stringify(cell);
}

/** Leading characters a spreadsheet reads as the start of a formula. */
const FORMULA_START = /^[=+\-@\t\r]/u;

/** A plain signed number, which a spreadsheet reads as a value and never runs. */
const SIGNED_NUMBER = /^[+-]?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?$/u;

/**
 * RFC 4180 rows with quoted headers and cells; JSON numbers remain text without coercion.
 * NULL exports as an empty cell, and a cell a spreadsheet would run as a formula (not a signed
 * number) gets a `'` prefix.
 */
export function resultCsv(result: QueryResultOutput): string {
  const quote = (cell: unknown) => {
    const text = cell === null || cell === undefined ? "" : cellText(cell);
    const isFormula = FORMULA_START.test(text) && !SIGNED_NUMBER.test(text);
    return `"${(isFormula ? `'${text}` : text).replaceAll('"', '""')}"`;
  };
  return [result.columns, ...result.rows].map((row) => row.map(quote).join(",")).join("\r\n");
}

/** At most this many series draw, so the chart's key stays readable. */
export const QUERY_SERIES_MAX = 12;

/** At most this many categories draw along a category axis, so its labels stay readable. */
export const QUERY_CATEGORIES_MAX = 50;

/** One plotted series: x is a time in milliseconds or a category's place on the axis. */
interface QuerySeries {
  readonly id: string;
  /** The values of the dimensions that vary between series, and the value column when several. */
  readonly name: string;
  readonly points: ReadonlyArray<readonly [x: number, value: number | null]>;
}

/** The axis a query's points lie along: its first time column, else its first category column. */
type QueryAxis =
  | { readonly kind: "time"; readonly column: string }
  | { readonly kind: "category"; readonly column: string; readonly categories: readonly string[] };

/** What a query's chart draws, without changing the table's exact cells. */
export interface QueryPlot {
  readonly axis: QueryAxis;
  /** The numeric columns plotted. */
  readonly valueColumns: readonly string[];
  /** The other columns whose values vary between rows, which split the series. */
  readonly splitColumns: readonly string[];
  readonly series: readonly QuerySeries[];
}

/** Whether a result suits a chart: `chart` when it does, the count past the cap when too many to read, or `none`. */
export type QueryChartFit =
  | { readonly fit: "none" }
  | { readonly fit: "too-many"; readonly of: "series" | "categories"; readonly count: number }
  | { readonly fit: "chart"; readonly plot: QueryPlot };

/** Whether a ClickHouse type holds a number, including nullable and low-cardinality wrappers. */
export function isNumericType(type: string): boolean {
  return /^(?:(?:Nullable|LowCardinality)\()*(?:U?Int\d+|Float\d+|Decimal(?:\d+)?\()/u.test(type);
}

/** Whether a ClickHouse type holds a moment: a `DateTime` or `DateTime64`, possibly nullable. */
export function isInstantType(type: string): boolean {
  return /^(?:Nullable\()?DateTime/u.test(type);
}

/** Whether a ClickHouse type holds a single label a category axis can name, such as a `String` or an `Enum`. */
function isCategoryType(type: string): boolean {
  return /^(?:(?:Nullable|LowCardinality)\()*(?:String|FixedString|Enum|UUID|Bool|IPv|Date)/u.test(
    type,
  );
}

/** ClickHouse's date or datetime text in its declared zone, with milliseconds; null for any other cell. */
export function instantMs(cell: unknown, type: string): number | null {
  if (typeof cell !== "string") return null;
  const zone = /'([^']+)'/u.exec(type)?.[1] ?? "UTC";
  const seconds = cell.split(".")[0] ?? cell;
  const range = parseTimeRange(`${seconds}/now`, {
    nowMs: Number.POSITIVE_INFINITY,
    timeZone: zone,
  });
  if (range?.kind !== "since") return null;
  const fraction = /\.(\d+)/u.exec(cell)?.[1] ?? "";
  return range.startMs + Number(fraction.padEnd(3, "0").slice(0, 3));
}

/** A numeric cell as a number, null for SQL null, or undefined when it isn't an exact finite number. */
function plottedNumber(cell: unknown): number | null | undefined {
  if (cell === null) return null;
  if (
    typeof cell !== "number" &&
    (typeof cell !== "string" || !/^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$/u.test(cell))
  )
    return undefined;
  const number = Number(cell);
  if (!Number.isFinite(number)) return undefined;
  // The table preserves full precision; refuse to chart an integer that would round silently.
  if (Number.isInteger(number) && !Number.isSafeInteger(number)) return undefined;
  return number;
}

/** A series while its points are read, with the places it already has a point at. */
interface BuildingSeries extends QuerySeries {
  readonly points: Array<readonly [number, number | null]>;
  readonly xs: Set<number>;
}

// The results and the view toggle both read an answer's fit, so it is derived once per answer.
const chartFits = new WeakMap<QueryResultOutput, QueryChartFit>();

/**
 * The chart a result suits: numeric columns along its first time column, or else its first category
 * column, split by the other columns whose values vary. Ambiguous or imprecise data, such as two
 * points at one time in one series, stays in the table only.
 */
export function queryChartFit(result: QueryResultOutput): QueryChartFit {
  const known = chartFits.get(result);
  if (known !== undefined) return known;
  const fit = chartFitOf(result);
  chartFits.set(result, fit);
  return fit;
}

function chartFitOf(result: QueryResultOutput): QueryChartFit {
  const types = result.column_types;
  // A `Date` plots as its midnight, though the table shows it as written.
  const timeIndex = types.findIndex((type) => /^(?:Nullable\()?Date/u.test(type));
  const axisIndex = timeIndex >= 0 ? timeIndex : types.findIndex(isCategoryType);
  const valueIndexes = types.flatMap((type, index) =>
    index !== axisIndex && isNumericType(type) ? [index] : [],
  );
  if (axisIndex < 0 || valueIndexes.length === 0 || result.rows.length === 0) {
    return { fit: "none" };
  }

  // Only the dimensions that vary name a series: a constant one would repeat on every key.
  const splitIndexes = types.flatMap((_, index) =>
    index !== axisIndex &&
    !valueIndexes.includes(index) &&
    new Set(result.rows.map((row) => JSON.stringify(row[index] ?? null))).size > 1
      ? [index]
      : [],
  );
  const splitKey = (row: readonly unknown[]) =>
    JSON.stringify(splitIndexes.map((index) => row[index] ?? null));
  const seriesCount = new Set(result.rows.map(splitKey)).size * valueIndexes.length;
  if (seriesCount > QUERY_SERIES_MAX) return { fit: "too-many", of: "series", count: seriesCount };

  const axisType = types[axisIndex] ?? "";
  const categories = [...new Set(result.rows.map((row) => cellText(row[axisIndex])))];
  if (timeIndex < 0 && categories.length > QUERY_CATEGORIES_MAX) {
    return { fit: "too-many", of: "categories", count: categories.length };
  }
  const categoryPlaces = new Map(categories.map((category, place) => [category, place]));

  const series = new Map<string, BuildingSeries>();
  for (const row of result.rows) {
    const x =
      timeIndex >= 0
        ? instantMs(row[axisIndex], axisType)
        : (categoryPlaces.get(cellText(row[axisIndex])) ?? null);
    if (x === null) return { fit: "none" };
    const labels = splitIndexes.map((index) => cellText(row[index]));
    for (const valueIndex of valueIndexes) {
      const value = plottedNumber(row[valueIndex]);
      if (value === undefined) return { fit: "none" };
      const id = JSON.stringify([valueIndex, splitKey(row)]);
      const valueName = valueIndexes.length > 1 ? [result.columns[valueIndex] ?? ""] : [];
      const name = [...labels, ...valueName].join(", ") || (result.columns[valueIndex] ?? "");
      const found = series.get(id) ?? { id, name, points: [], xs: new Set<number>() };
      if (found.xs.has(x)) return { fit: "none" };
      found.points.push([x, value]);
      found.xs.add(x);
      series.set(id, found);
    }
  }
  for (const { points } of series.values()) {
    points.sort((a, b) => a[0] - b[0]);
  }
  const column = result.columns[axisIndex] ?? "";
  return {
    fit: "chart",
    plot: {
      axis: timeIndex >= 0 ? { kind: "time", column } : { kind: "category", column, categories },
      valueColumns: valueIndexes.map((index) => result.columns[index] ?? ""),
      splitColumns: splitIndexes.map((index) => result.columns[index] ?? ""),
      series: [...series.values()].map(({ id, name, points }) => ({ id, name, points })),
    },
  };
}
