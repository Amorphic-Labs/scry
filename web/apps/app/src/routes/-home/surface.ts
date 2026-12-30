import { getRunQueryQueryKey, runQuery } from "@scry/api/endpoints/monitors/monitors";
import type { MetricResponseOutput, QueryRequest, QueryResultOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import type { UseQueryResult } from "@tanstack/react-query";
import { foldedSeries, sumOf } from "#/components/charts/series";
import { z } from "zod";
import type { ChartSeries } from "#/components/charts/series";
import { NANO_USD_PER_USD, basisAmount } from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import { distinctGroupSeries } from "#/lib/group-label";
import { bucketedTimes } from "#/lib/metric-reads";
import { surfaceIdentity } from "#/lib/surface-name";

import type { HomeMetric } from "./home-trend";

/** How many named surfaces keep their own series before the rest fold into "Other". */
const MAX_NAMED_SURFACES = 5;

/** Series id for calls whose session has no recorded entrypoint; never collides with a real one. */
const UNKNOWN_SURFACE_ID = "";

/** Series id for the folded "Other" subtotal; NUL-prefixed so a literal "other" stays distinct. */
export const OTHER_SURFACE_ID = "\u0000other";

const SURFACE_COLUMNS = ["surface", "bucket_count", "surface_points"] as const;

/**
 * One surface's spend by billing kind (nano-USD) and new tokens (every token bucket except cache
 * reads) per chart bucket, aligned to exact bucket start timestamps from `response` so DST
 * transitions match the base metric's buckets. The grid starts with the bucket containing `from`
 * and the usage view reads only lines at or after `from`, so every line has a bucket.
 * One row per surface keeps the result under `/api/v0/query`'s 1,000-row cap even at 180 buckets.
 */
const SURFACE_TREND_SQL = `WITH active_sessions AS (
  SELECT session_id FROM core_llm_call_line
  WHERE ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
    AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
)
SELECT
  surface,
  toInt32(length({bucket_starts:Array(Int64)})) AS bucket_count,
  groupArray((
    bucket,
    metered_nano_usd,
    overflow_nano_usd,
    included_nano_usd,
    unknown_nano_usd,
    new_tokens
  )) AS surface_points
FROM (
  SELECT
    coalesce(nullIf(o.launcher, ''), s.surface, '') AS surface,
    toInt32(arrayLastIndex(t -> t <= toUnixTimestamp64Milli(l.ts), {bucket_starts:Array(Int64)})) - 1 AS bucket,
    toFloat64(sumIf(ifNull(l.cost_estimated_nano_usd, 0), l.billing_kind = 'metered')) AS metered_nano_usd,
    toFloat64(sumIf(ifNull(l.cost_estimated_nano_usd, 0), l.billing_kind = 'overflow')) AS overflow_nano_usd,
    toFloat64(sumIf(ifNull(l.cost_estimated_nano_usd, 0), l.billing_kind = 'included')) AS included_nano_usd,
    toFloat64(sumIf(ifNull(l.cost_estimated_nano_usd, 0), l.billing_kind = 'unknown')) AS unknown_nano_usd,
    toFloat64(sum(
      ifNull(l.input_uncached, 0) +
      ifNull(l.cache_write_5m, 0) +
      ifNull(l.cache_write_1h, 0) +
      ifNull(l.cache_write_unspecified, 0) +
      ifNull(l.output, 0)
    )) AS new_tokens
  FROM llm_usage_lines AS l
  LEFT JOIN (
    SELECT event_id, any(entrypoint) AS surface FROM core_session
    WHERE event_id IN active_sessions
    GROUP BY event_id
  ) AS s ON s.event_id = l.session_id
  LEFT JOIN (
    SELECT session_id, argMax(entrypoint, ts) AS launcher
    FROM core_session_orchestrator
    WHERE session_id IN active_sessions
    GROUP BY session_id
  ) AS o ON o.session_id = l.session_id
  GROUP BY surface, bucket
)
GROUP BY surface`;

/** One point tuple in a surface row: bucket index, four billing-kind nano-USD sums, new tokens. */
const SurfacePoint = z.tuple([
  z.number().int(),
  z.number().finite(),
  z.number().finite(),
  z.number().finite(),
  z.number().finite(),
  z.number().finite(),
]);

/** One row returned by `SURFACE_TREND_SQL`. */
const SurfaceRow = z.tuple([z.string().nullable(), z.number().int(), z.array(SurfacePoint)]);

function surfaceQueryRequest(from: string, to: string, times: readonly number[]): QueryRequest {
  return {
    query: {
      source: "sql",
      sql: SURFACE_TREND_SQL,
      parameters: [
        {
          name: "bucket_starts",
          type: "Array(Int64)",
          value: `[${times.join(",")}]`,
          default: "[]",
        },
      ],
    },
    range_start: from,
    range_end: to,
  };
}

type SurfaceData = Array<z.output<typeof SurfaceRow>>;

/** Reject partial answers before caching them. An incomplete split would disagree with the total. */
function surfaceRows(result: QueryResultOutput, count: number): SurfaceData {
  if (result.is_truncated) throw new Error("surface breakdown truncated");
  if (
    result.columns.length !== SURFACE_COLUMNS.length ||
    !SURFACE_COLUMNS.every((column, i) => result.columns[i] === column)
  ) {
    throw new Error("unexpected surface columns");
  }
  return result.rows.map((row) => {
    const parsed = SurfaceRow.parse(row);
    if (parsed[1] !== count || parsed[2].some(([index]) => index < 0 || index >= count)) {
      throw new Error("surface buckets do not match the trend");
    }
    return parsed;
  });
}

/** Keep missing attribution separate, even when the named surfaces overflow. */
function surfaceSeries(
  rows: SurfaceData,
  metric: HomeMetric,
  basis: SpendBasis,
): readonly ChartSeries[] {
  const groups = new Map<string, { label: string; tag: string; values: number[] }>();
  for (const [raw, count, points] of rows) {
    const { id, name, tag } = surfaceIdentity(raw);
    const group = groups.get(id) ?? {
      label: name,
      tag,
      values: Array.from({ length: count }, () => 0),
    };
    const { values } = group;
    for (const [i, metered, overflow, included, unknown, tokens] of points) {
      const value =
        metric === "tokens" ? tokens : basisAmount({ metered, overflow, included, unknown }, basis);
      values[i] = (values[i] ?? 0) + value;
    }
    groups.set(id, group);
  }
  const named: ChartSeries[] = [];
  const unknown = groups.get(UNKNOWN_SURFACE_ID)?.values;
  for (const [id, { label, values }] of groups) {
    if (id === UNKNOWN_SURFACE_ID || sumOf(values) <= 0) continue;
    const name = label === "Unknown" || label === "Other" ? `Via “${label}”` : label;
    named.push({ id, name, values });
  }
  const ranked = foldedSeries(named, MAX_NAMED_SURFACES);
  const other = ranked.length > MAX_NAMED_SURFACES ? ranked.pop() : undefined;
  if (unknown && sumOf(unknown) > 0) {
    ranked.push({ id: UNKNOWN_SURFACE_ID, name: "Unknown", values: unknown });
    ranked.sort((a, b) => sumOf(b.values) - sumOf(a.values) || a.id.localeCompare(b.id));
  }
  if (other) ranked.push({ ...other, id: OTHER_SURFACE_ID });
  const scale = metric === "tokens" ? 1 : NANO_USD_PER_USD;
  const visible = ranked.map(({ id, name, values }) => {
    // Only launchers with their own visible row need distinct labels.
    const tag = groups.get(id)?.tag;
    const shared = ranked.some((line) => line.id !== id && line.name === name);
    return {
      id,
      name: shared && tag !== undefined && tag !== name ? `${name} (${tag})` : name,
      overall: sumOf(values) / scale,
      values: values.map((v) => (v ?? 0) / scale),
    };
  });
  // A literal launcher name can itself match a suffixed label.
  return distinctGroupSeries(visible);
}

const selectors = {
  total: (rows: SurfaceData) => surfaceSeries(rows, "spend", "total"),
  spent: (rows: SurfaceData) => surfaceSeries(rows, "spend", "spent"),
  plan_value: (rows: SurfaceData) => surfaceSeries(rows, "spend", "plan_value"),
  tokens: (rows: SurfaceData) => surfaceSeries(rows, "tokens", "total"),
};

/** Cost bases and tokens share one read, keyed to the exact range and bucket boundaries. */
export function useSurface({
  response,
  metric,
  basis,
}: {
  response: MetricResponseOutput | undefined;
  metric: HomeMetric;
  basis: SpendBasis;
}): UseQueryResult<readonly ChartSeries[]> {
  const times = response === undefined ? [] : bucketedTimes(response).times;
  const request = response && surfaceQueryRequest(response.from, response.to, times);
  return useQuery({
    queryKey: [...getRunQueryQueryKey(request), times.length, times.join(",")],
    enabled: request !== undefined,
    queryFn: async ({ signal }): Promise<SurfaceData> => {
      if (request === undefined || times.length === 0) return [];
      const result = await runQuery(request, { signal });
      return surfaceRows(result.data, times.length);
    },
    // A rolling range changes its endpoints on refresh. Reuse a split only for matching buckets.
    placeholderData: (rows, previous) =>
      previous?.queryKey.at(-1) === times.join(",") ? rows : undefined,
    select: selectors[metric === "tokens" ? "tokens" : basis],
  });
}
