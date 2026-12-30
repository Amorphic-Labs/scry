import { getRunQueryQueryOptions } from "@scry/api/endpoints/monitors/monitors";
import type { RunQueryQueryResult } from "@scry/api/endpoints/monitors/monitors";
import type { MetricResponseOutput, QueryRequest, QueryResultOutput } from "@scry/api/model";
import { z } from "zod";
import { isBasisKind, isBillingKind } from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import { dimensionOf } from "#/lib/metric-pages";
import { seriesTotal } from "#/lib/metric-reads";
import type { ApiSpan, TimeWindow } from "#/lib/time-range";
import { basisResponse, tokenMix } from "#/routes/usage/-components/usage-data";

type RunQueryOptions = ReturnType<typeof getRunQueryQueryOptions<RunQueryQueryResult>>;

/** One part of a composition breakdown bar and its aligned key row. */
export interface CompositionSegment {
  readonly key: string;
  readonly label: string;
  readonly amount: number;
  /** CSS colour or variable for both the bar slice and its swatch. */
  readonly color: string;
}

/** Token-type costs toward one basis and the optional net API-price difference for prompt caching. */
export interface TokenTypeCostBreakdown {
  readonly segments: readonly CompositionSegment[];
  readonly total: number;
  /**
   * Net API-price reduction from prompt caching (cache-read discount vs. uncached input minus the
   * cache-write premium), in dollars; null when any line with cache activity lacked prices or the
   * net difference is below half a cent.
   */
  readonly cachePriceDifferenceUsd: number | null;
}

/** Cache reads out of all processed tokens (uncached input, cache reads, cache writes and output). */
export interface CacheReadSummary {
  readonly cacheReadTokens: number;
  readonly processedTokens: number;
  /** 0–1 share of processed tokens served from cache, or null when no tokens were processed. */
  readonly share: number | null;
}

/**
 * Each token bucket's cost and prompt-caching API-price difference by billing kind and turn starter, computed
 * directly from priced `llm_usage_lines` at each line's own per-bucket prices so dollars are never
 * inferred from aggregate token counts. Every numeric aggregate is cast to `Float64` so ClickHouse
 * JSON serialization keeps it as a number.
 */
export const COMPOSITION_SQL = `SELECT
  billing_kind,
  sum(if(cost_estimated_nano_usd IS NOT NULL, toFloat64(ifNull(input_uncached, 0)) * toFloat64(ifNull(price_input_uncached_nano_usd_per_mtok, 0)), 0.0)) / 1e15 AS input_uncached_usd,
  sum(if(cost_estimated_nano_usd IS NOT NULL, toFloat64(ifNull(cache_read, 0)) * toFloat64(ifNull(price_cache_read_nano_usd_per_mtok, 0)), 0.0)) / 1e15 AS cache_read_usd,
  sum(if(
    cost_estimated_nano_usd IS NOT NULL,
    toFloat64(ifNull(cache_write_5m, 0)) * toFloat64(ifNull(price_cache_write_5m_nano_usd_per_mtok, 0))
      + toFloat64(ifNull(cache_write_1h, 0)) * toFloat64(ifNull(price_cache_write_1h_nano_usd_per_mtok, 0)),
    0.0
  )) / 1e15 AS cache_write_usd,
  sum(if(cost_estimated_nano_usd IS NOT NULL, toFloat64(ifNull(output, 0)) * toFloat64(ifNull(price_output_nano_usd_per_mtok, 0)), 0.0)) / 1e15 AS output_usd,
  sum(if(
    cost_estimated_nano_usd IS NOT NULL AND isNotNull(price_input_uncached_nano_usd_per_mtok),
    toFloat64(ifNull(cache_read, 0)) * (toFloat64(ifNull(price_input_uncached_nano_usd_per_mtok, 0)) - toFloat64(ifNull(price_cache_read_nano_usd_per_mtok, 0))),
    0.0
  )) / 1e15 AS cache_read_diff_usd,
  sum(if(
    cost_estimated_nano_usd IS NOT NULL AND isNotNull(price_input_uncached_nano_usd_per_mtok),
    toFloat64(ifNull(cache_write_5m, 0)) * greatest(0.0, toFloat64(ifNull(price_cache_write_5m_nano_usd_per_mtok, 0)) - toFloat64(ifNull(price_input_uncached_nano_usd_per_mtok, 0)))
      + toFloat64(ifNull(cache_write_1h, 0)) * greatest(0.0, toFloat64(ifNull(price_cache_write_1h_nano_usd_per_mtok, 0)) - toFloat64(ifNull(price_input_uncached_nano_usd_per_mtok, 0))),
    0.0
  )) / 1e15 AS cache_write_premium_usd,
  toFloat64(countIf(
    (ifNull(cache_read, 0) > 0 OR ifNull(cache_write_5m, 0) > 0 OR ifNull(cache_write_1h, 0) > 0
      OR ifNull(cache_write_unspecified, 0) > 0)
      AND (cost_estimated_nano_usd IS NULL OR isNull(price_input_uncached_nano_usd_per_mtok))
  )) AS unpriced_cache_lines,
  started_by,
  toFloat64(sum(cost_estimated_nano_usd)) AS cost_nano_usd
FROM llm_usage_lines
GROUP BY billing_kind, started_by`;

const TOKEN_COST_COLUMNS = [
  "billing_kind",
  "input_uncached_usd",
  "cache_read_usd",
  "cache_write_usd",
  "output_usd",
  "cache_read_diff_usd",
  "cache_write_premium_usd",
  "unpriced_cache_lines",
] as const;

/** Token prices and cache adjustments occupy the first eight columns of the shared query. */
const TokenTypeCostRow = z.tuple([
  z.string(),
  z.number().nullable(),
  z.number().nullable(),
  z.number().nullable(),
  z.number().nullable(),
  z.number().nullable(),
  z.number().nullable(),
  z.number().nullable(),
]);

/** Minimum net API-price difference in dollars worth showing (half a cent, matching `formatMoney`). */
const MIN_VISIBLE_PRICE_DIFF_USD = 0.005;

/** Token types in display order, sharing the app's token-kind palette (`styles.css`). */
const TOKEN_TYPE_SPEC = [
  { key: "input_uncached", label: "Uncached input", color: "var(--tok-uncached)" },
  { key: "cache_read", label: "Cache reads", color: "var(--tok-read)" },
  { key: "cache_write", label: "Cache writes", color: "var(--tok-write)" },
  { key: "output", label: "Output", color: "var(--tok-output)" },
] as const;

/** Neutral ramp for speed splits (web/DESIGN.md "Colour": splits take the neutral ramp, never series colours). */
const SPEED_COLORS = [
  "var(--neutral-2)",
  "var(--neutral-3)",
  "var(--neutral-4)",
  "var(--neutral-1)",
] as const;

const UNASSIGNED_SPEED_KEY = "";
const UNASSIGNED_SPEED_COLOR = "var(--fg-3)";

/** Display names for canonical speed values (`crates/schema/src/entity/llm_call.rs`). */
const SPEEDS = new Map([
  ["standard", { label: "Standard", order: 0 }],
  ["fast", { label: "Fast", order: 1 }],
  ["ultrafast", { label: "Ultrafast", order: 2 }],
]);

/**
 * Token costs, cache price differences and turn starter totals share one scan of the exact
 * span the figures returned, even when the reader scrolls to the breakdown much later.
 */
export function compositionOptions(
  timeWindow: TimeWindow,
  span: ApiSpan | undefined,
): RunQueryOptions {
  const query: QueryRequest["query"] = {
    source: "sql",
    sql: COMPOSITION_SQL,
    parameters: [],
  };
  return getRunQueryQueryOptions(
    { query, range_start: span?.from ?? "", range_end: span?.to ?? "" },
    // Refreshing a rolling range gives us new bounds. Don't also rescan the old ones.
    timeWindow.range.kind === "absolute" ? {} : { query: { staleTime: "static" } },
  );
}

/**
 * Sums the token-type cost rows of `result` toward `basis`, returning the four token-type segments
 * and an estimated net API-price difference for prompt caching when every cached line was priced.
 */
export function tokenTypeCosts(
  result: QueryResultOutput,
  basis: SpendBasis,
): TokenTypeCostBreakdown {
  if (result.is_truncated || TOKEN_COST_COLUMNS.some((name, i) => result.columns[i] !== name))
    throw new Error("incomplete token cost breakdown");
  let inputUncached = 0;
  let cacheRead = 0;
  let cacheWrite = 0;
  let output = 0;
  let cacheReadDiff = 0;
  let cacheWritePremium = 0;
  let unpricedCacheLines = 0;

  for (const row of result.rows) {
    const [
      kind,
      rowInputUncached,
      rowCacheRead,
      rowCacheWrite,
      rowOutput,
      rowCacheReadDiff,
      rowCacheWritePremium,
      rowUnpricedCacheLines,
    ] = TokenTypeCostRow.parse(row.slice(0, TOKEN_COST_COLUMNS.length));
    if (!isBillingKind(kind) || !isBasisKind(kind, basis)) continue;
    inputUncached += Math.max(0, rowInputUncached ?? 0);
    cacheRead += Math.max(0, rowCacheRead ?? 0);
    cacheWrite += Math.max(0, rowCacheWrite ?? 0);
    output += Math.max(0, rowOutput ?? 0);
    cacheReadDiff += rowCacheReadDiff ?? 0;
    cacheWritePremium += Math.max(0, rowCacheWritePremium ?? 0);
    unpricedCacheLines += Math.max(0, rowUnpricedCacheLines ?? 0);
  }

  const amounts = {
    input_uncached: inputUncached,
    cache_read: cacheRead,
    cache_write: cacheWrite,
    output,
  } as const;

  const segments: CompositionSegment[] = TOKEN_TYPE_SPEC.map((spec) => ({
    key: spec.key,
    label: spec.label,
    amount: amounts[spec.key],
    color: spec.color,
  }));

  const netDiff = cacheReadDiff - cacheWritePremium;
  const cachePriceDifferenceUsd =
    unpricedCacheLines === 0 && netDiff >= MIN_VISIBLE_PRICE_DIFF_USD ? netDiff : null;

  return {
    segments,
    total: inputUncached + cacheRead + cacheWrite + output,
    cachePriceDifferenceUsd,
  };
}

/** All processed tokens in `total` (`scry.tokens` totals), split into the four token types. */
export function tokenTypeCounts(total: MetricResponseOutput): readonly CompositionSegment[] {
  const counts = tokenMix(total);
  const amounts = {
    input_uncached: counts.inputUncached,
    cache_read: counts.cacheRead,
    cache_write: counts.cacheWrite,
    output: counts.output,
  } as const;
  return TOKEN_TYPE_SPEC.map((spec) => ({
    key: spec.key,
    label: spec.label,
    amount: amounts[spec.key],
    color: spec.color,
  }));
}

/** Cache reads out of all processed tokens in `total` (`scry.tokens` totals). */
export function cacheReadSummary(total: MetricResponseOutput): CacheReadSummary {
  const counts = tokenMix(total);
  const processedTokens =
    counts.inputUncached + counts.cacheRead + counts.cacheWrite + counts.output;
  return {
    cacheReadTokens: counts.cacheRead,
    processedTokens,
    share: processedTokens > 0 ? counts.cacheRead / processedTokens : null,
  };
}

/** Human-readable name for a `speed` dimension value; empty or null reads as "Unassigned". */
export function speedLabel(key: string): string {
  if (key === UNASSIGNED_SPEED_KEY) return "Unassigned";
  const known = SPEEDS.get(key)?.label;
  if (known !== undefined) return known;
  return `${key.slice(0, 1).toUpperCase()}${key.slice(1)}`;
}

/** Ranks positive speed totals largest first, keeping "Unassigned" last as a muted remainder. */
function rankedSpeedSegments(totals: ReadonlyMap<string, number>): readonly CompositionSegment[] {
  const entries = [...totals.entries()]
    .filter(([, amount]) => amount > 0)
    .toSorted(([keyA, amountA], [keyB, amountB]) => {
      if (keyA === UNASSIGNED_SPEED_KEY) return 1;
      if (keyB === UNASSIGNED_SPEED_KEY) return -1;
      if (amountB !== amountA) return amountB - amountA;
      const orderA = SPEEDS.get(keyA)?.order ?? Number.MAX_SAFE_INTEGER;
      const orderB = SPEEDS.get(keyB)?.order ?? Number.MAX_SAFE_INTEGER;
      if (orderA !== orderB) return orderA - orderB;
      return keyA.localeCompare(keyB);
    });

  let colorIndex = 0;
  return entries.map(([key, amount]) => {
    const isUnassigned = key === UNASSIGNED_SPEED_KEY;
    const color = isUnassigned
      ? UNASSIGNED_SPEED_COLOR
      : (SPEED_COLORS[Math.min(colorIndex, SPEED_COLORS.length - 1)] ?? UNASSIGNED_SPEED_COLOR);
    if (!isUnassigned) colorIndex += 1;
    return {
      key: isUnassigned ? "unassigned" : key,
      label: speedLabel(key),
      amount,
      color,
    };
  });
}

/** Cost in `total` (`usage.cost_estimated` totals) toward `basis`, grouped by call speed. */
export function speedCosts(
  total: MetricResponseOutput,
  basis: SpendBasis,
): readonly CompositionSegment[] {
  return groupedBySpeed(basisResponse(total, basis), { excludeCacheReads: false });
}

/**
 * New tokens (uncached input, cache writes and output, excluding cache reads) in `total`
 * (`scry.tokens` totals), grouped by call speed.
 */
export function speedNewTokens(total: MetricResponseOutput): readonly CompositionSegment[] {
  return groupedBySpeed(total, { excludeCacheReads: true });
}

function groupedBySpeed(
  total: MetricResponseOutput,
  { excludeCacheReads }: { excludeCacheReads: boolean },
): readonly CompositionSegment[] {
  const hasSpeed = total.dimensions.includes("speed");
  const hasKind = excludeCacheReads && total.dimensions.includes("kind");
  const bySpeed = new Map<string, number>();
  for (const series of total.series) {
    if (hasKind && dimensionOf(total, series, "kind") === "cache_read") continue;
    const raw = hasSpeed ? dimensionOf(total, series, "speed") : null;
    const key = raw === null || raw === "" ? UNASSIGNED_SPEED_KEY : raw;
    bySpeed.set(key, (bySpeed.get(key) ?? 0) + seriesTotal(total, [series]));
  }
  return rankedSpeedSegments(bySpeed);
}

/** Total across `segments`, clamping negative values to zero. */
export function segmentTotal(segments: readonly CompositionSegment[]): number {
  let sum = 0;
  for (const segment of segments) {
    sum += Math.max(0, segment.amount);
  }
  return sum;
}
