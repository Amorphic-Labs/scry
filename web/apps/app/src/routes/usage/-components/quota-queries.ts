import { getRouteHintQueryOptions, routeHint } from "@scry/api/endpoints/quota/quota";
import type { RouteHintQueryResult, RouteHintQueryError } from "@scry/api/endpoints/quota/quota";
import type { UseQueryResult } from "@tanstack/react-query";
import { skipToken, useQuery } from "@tanstack/react-query";
import { metricPagesQueryOptions } from "#/lib/metric-pages";
import { bucketsOptions } from "#/lib/metric-reads";
import type { MetricOptions, ReadAt } from "#/lib/metric-reads";
import { DAY_MS, MINUTE_MS, windowQueryOptions } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import { EXTRA_USAGE_DIMENSIONS, WINDOW_DIMENSIONS } from "./quota-data";
import type { WindowTarget } from "./quota-data";

type QuotaOptions = ReturnType<typeof getRouteHintQueryOptions<RouteHintQueryResult>>;

/** The quota read shared by the two pages, including its refresh and failure state. */
export type QuotaQuery = UseQueryResult<RouteHintQueryResult, RouteHintQueryError>;

const QUOTA_TIMEOUT_MS = 30_000;

/**
 * Home can unmount between starting the quota read and Usage mounting at #quota. Give this
 * shared read its own deadline so that gap between observers cannot cancel and restart it.
 */
export function quotaHintOptions(): QuotaOptions {
  return getRouteHintQueryOptions(undefined, {
    query: {
      queryFn: () => routeHint(undefined, { signal: AbortSignal.timeout(QUOTA_TIMEOUT_MS) }),
    },
  });
}

/** Quota samples arrive with calls, so a minute's poll keeps the visible rows current. */
export function useCurrentQuota({ isEnabled }: { isEnabled: boolean }): QuotaQuery {
  return useQuery({ ...quotaHintOptions(), enabled: isEnabled, refetchInterval: MINUTE_MS });
}

/** The quota reads of the Usage page over the range, named for what they answer. */
export interface QuotaReads {
  /** Each login's windows' used share per chart bucket. */
  readonly usedBuckets: MetricOptions;
  /** Each login's windows' reset per chart bucket, which splits the readings into periods. */
  readonly resetBuckets: MetricOptions;
}

/** Each login's windows' used share and resets per chart bucket over `timeWindow`'s range. */
export function quotaHistoryOptions(timeWindow: TimeWindow, at: ReadAt): QuotaReads {
  // Window history draws lines, its resets as marks on them, so both read line buckets.
  const byWindow = {
    groupBy: WINDOW_DIMENSIONS,
    filter: [],
    period: "current",
    mark: "lines",
  } as const;
  return {
    usedBuckets: bucketsOptions(timeWindow, at, "quota.used_percent", byWindow),
    resetBuckets: bucketsOptions(timeWindow, at, "quota.resets_at", byWindow),
  };
}

/** How far back Extra usage looks for a login's latest counter. */
export const EXTRA_USAGE_LOOKBACK_DAYS = 30;

/**
 * Each login's extra-usage counter per hour over the last `EXTRA_USAGE_LOOKBACK_DAYS` days,
 * whatever the range: the counter is this billing period's, and its latest reading may be days old.
 */
export function extraUsageOptions(at: ReadAt): MetricOptions {
  const lookback: TimeWindow = {
    range: { kind: "relative", durationMs: EXTRA_USAGE_LOOKBACK_DAYS * DAY_MS },
    compare: "off",
  };
  return bucketsOptions(lookback, at, "quota.extra_usage_spent", {
    groupBy: EXTRA_USAGE_DIMENSIONS,
    filter: [],
    period: "current",
    bucket: { count: 1, unit: "hour" },
  });
}

const WINDOW_MODEL_DIMENSIONS = ["account", "harness", "model", "billing_kind"] as const;

/**
 * Lazy per-window model cost breakdown since nominal start (`fromMs` to `toMs`), grouped by
 * `account`, `harness`, `model`, and `billing_kind`. Skipped whenever the account is unknown or the
 * current window's nominal start is unavailable.
 */
export function windowModelBreakdownOptions(
  target: Pick<WindowTarget, "harness" | "account">,
  fromMs: number | null,
  toMs: number,
): MetricOptions {
  const isEligible = target.account !== null && fromMs !== null && toMs > fromMs;
  const options = windowQueryOptions(
    { range: { kind: "since", startMs: fromMs ?? toMs }, compare: "off" },
    toMs,
    (span) =>
      metricPagesQueryOptions("usage.cost_estimated", {
        ...span,
        group_by: [...WINDOW_MODEL_DIMENSIONS],
        filter: [`harness:${target.harness}`, `account:${target.account ?? ""}`],
      }),
  );
  return isEligible
    ? { ...options, refetchInterval: MINUTE_MS }
    : { ...options, queryFn: skipToken };
}
