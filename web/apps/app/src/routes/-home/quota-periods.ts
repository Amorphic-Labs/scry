import { getRunQueryQueryOptions, runQuery } from "@scry/api/endpoints/monitors/monitors";
import type { QueryRequest } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import type { UseQueryResult } from "@tanstack/react-query";
import { z } from "zod";
import { SLOW_READ } from "#/lib/slow-read";
import { DAY_MS, windowQueryOptions } from "#/lib/time-range";
import { periodHistoryDays } from "#/routes/usage/-components/quota-data";
import type { PeriodReading, WindowTarget } from "#/routes/usage/-components/quota-data";

// Fixed chart buckets lose the reading just before a reset. Match the quota feature's
// account lookup and deduplication by fetch time, then keep the last share per reset.
// A single array avoids the preview row limit for providers whose reset times drift.
const PERIODS_SQL = `WITH
  fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC') AS range_start,
  fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC') AS range_end,
  facets AS (
    SELECT session_id, ts, assumeNotNull(account) AS login
    FROM core_llm_call_otel
    WHERE account IS NOT NULL AND ts >= range_start - INTERVAL 1 HOUR AND ts < range_end + INTERVAL 1 HOUR
  ),
  samples AS (
    SELECT session_id, account, fetched_at, used_basis_points, resets_at
    FROM core_quota_sample
    WHERE ts >= range_start AND ts < range_end AND fetched_at >= range_start AND fetched_at < range_end
      AND harness = {harness:String} AND window = {window_name:String}
  ),
  readings AS (
    SELECT q.fetched_at AS at, toUnixTimestamp64Milli(max(q.resets_at)) AS reset_ms,
           max(q.used_basis_points) / 100 AS used
    FROM samples AS q
    ASOF LEFT JOIN facets AS prior ON prior.session_id = assumeNotNull(q.session_id) AND q.fetched_at >= prior.ts
    ASOF LEFT JOIN facets AS later ON later.session_id = assumeNotNull(q.session_id) AND q.fetched_at <= later.ts
    WHERE coalesce(nullIf(q.account, ''), nullIf(prior.login, ''), later.login, '') = {login_id:String}
    GROUP BY q.fetched_at
    HAVING reset_ms IS NOT NULL
  )
SELECT groupArray((first_read_ms, period_reset_ms, last_used_percent, last_used_ms)) AS quota_periods
FROM (
  SELECT toUnixTimestamp64Milli(min(at)) AS first_read_ms,
         reset_ms AS period_reset_ms, argMax(used, at) AS last_used_percent,
         maxIf(toUnixTimestamp64Milli(at), used IS NOT NULL) AS last_used_ms
  FROM readings
  GROUP BY reset_ms
)`;

const PeriodRows = z.tuple([
  z.tuple([z.array(z.tuple([z.number(), z.number(), z.number().nullable(), z.number()]))]),
]);

/** One login's quota history, read only while its window is expanded and renewed at rollover. */
export function useQuotaPeriods(
  target: WindowTarget,
  reset: string | null,
  nowMs: number,
): UseQueryResult<readonly PeriodReading[]> {
  const query: QueryRequest["query"] = {
    source: "sql",
    sql: PERIODS_SQL,
    parameters: [
      { name: "harness", type: "String", value: target.harness, default: "" },
      { name: "window_name", type: "String", value: target.window, default: "" },
      { name: "login_id", type: "String", value: target.account ?? "", default: "" },
    ],
  };
  const durationMs = periodHistoryDays(target.window) * DAY_MS;
  const options = windowQueryOptions(
    { range: { kind: "relative", durationMs }, compare: "off" },
    nowMs,
    ({ from, to }) => {
      const request = { query, range_start: from, range_end: to };
      const { queryKey } = getRunQueryQueryOptions(request);
      return {
        queryKey: [...queryKey, reset],
        queryFn: async ({ signal }: { signal: AbortSignal }): Promise<PeriodReading[]> => {
          const { data } = await runQuery(request, { signal });
          if (
            data.is_truncated ||
            data.columns.length !== 1 ||
            data.columns[0] !== "quota_periods"
          ) {
            throw new Error("Incomplete quota history");
          }
          const [[rows]] = PeriodRows.parse(data.rows);
          return rows.map(([firstMs, resetMs, usedPercent, lastUsedMs]) => ({
            firstMs,
            resetMs,
            usedPercent,
            lastUsedMs,
          }));
        },
      };
    },
    { spanParams: { from: "range_start", to: "range_end" } },
  );
  return useQuery({ ...options, meta: SLOW_READ });
}
