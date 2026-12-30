import type { QueryResultOutput } from "@scry/api/model";

/** The two breakdowns share one result grouped by billing kind and turn starter. */
export function compositionResult(rows: QueryResultOutput["rows"]): QueryResultOutput {
  return {
    columns: [
      "billing_kind",
      "input_uncached_usd",
      "cache_read_usd",
      "cache_write_usd",
      "output_usd",
      "cache_read_diff_usd",
      "cache_write_premium_usd",
      "unpriced_cache_lines",
      "started_by",
      "cost_nano_usd",
    ],
    column_types: ["String", ...Array<string>(7).fill("Float64"), "String", "Nullable(Float64)"],
    rows,
    is_truncated: false,
    read: null,
  };
}

export function starterResult(
  rows: ReadonlyArray<[string, string, number | null]>,
): QueryResultOutput {
  return compositionResult(
    rows.map(([starter, kind, cost]) => [
      kind,
      cost === null ? null : cost / 1e9,
      0,
      0,
      0,
      0,
      0,
      0,
      starter,
      cost,
    ]),
  );
}
