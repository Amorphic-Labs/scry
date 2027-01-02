import { z } from "zod";
import {
  getCostliestSessionsQueryOptions,
  getUsageFiguresQueryOptions,
  getWorkCostsQueryOptions,
  usageFigures,
} from "@scry/api/endpoints/usage-cost/usage-cost";
import type {
  CostliestSessionsQueryResult,
  UsageFiguresQueryError,
  UsageFiguresQueryResult,
  WorkCostsQueryResult,
} from "@scry/api/endpoints/usage-cost/usage-cost";
import type { UsageFigureOutput, UsageFiguresOutput, WorkCostsParams } from "@scry/api/model";
import { workCostsParamsLimitMax } from "@scry/api/model";
import { hashKey, noop, useQuery, useQueryClient } from "@tanstack/react-query";
import type { QueryClient, QueryKey, QueryState, UseQueryResult } from "@tanstack/react-query";
import type { SpendBasis } from "#/lib/billing";
import { isBelow, isPhoneViewport, useIsPhone } from "#/lib/breakpoints";
import { SLOW_READ } from "#/lib/slow-read";
import { metricPagesQueryOptions } from "#/lib/metric-pages";
import type { MetricOptions } from "#/lib/metric-reads";
import { runningSessionsOptions } from "#/lib/running-sessions";
import { LAST_HOUR, pairedWindowQueryOptions, windowQueryOptions } from "#/lib/time-range";
import type { ApiSpan, TimeWindow } from "#/lib/time-range";
import { uncountedOptions } from "#/lib/uncounted";

type CostliestSessionsOptions = ReturnType<
  typeof getCostliestSessionsQueryOptions<CostliestSessionsQueryResult>
>;
type WorkCostsOptions = ReturnType<typeof getWorkCostsQueryOptions<WorkCostsQueryResult>>;
type UsageFiguresOptions = ReturnType<typeof getUsageFiguresQueryOptions<UsageFiguresQueryResult>>;
/** The current and compared figures shared by Home and Usage, including their loading state. */
export type FiguresQuery = UseQueryResult<UsageFiguresQueryResult, UsageFiguresQueryError>;

/** The page's headline figures, in the order they show; `spend` is the money toward the top bar's basis. */
export const FIGURE_IDS = ["spend", "tokens", "calls", "sessions", "hit"] as const;

/** One of the page's headline figures. */
export type FigureId = (typeof FIGURE_IDS)[number];

/** The by-model panel's metrics, in the order its toggle lists them. */
export const MODEL_METRIC_IDS = ["spend", "tokens", "calls"] as const satisfies readonly FigureId[];
/** A metric that can rank the models in the table and its charts. */
export type ModelMetricId = (typeof MODEL_METRIC_IDS)[number];

/** The dimensions the Usage chart can break down. */
const SPLITS = ["model", "harness", "billing"] as const;
/** One dimension of a chart breakdown, excluding the unsplit total. */
export type Split = (typeof SPLITS)[number];

/** The page's URL choices. An explicit unsplit chart survives a reload as `split=total`. */
export const usageSearchSchema = z.object({
  figure: z.enum(FIGURE_IDS).optional().catch(undefined),
  split: z
    .enum([...SPLITS, "total"])
    .optional()
    .catch(undefined),
  metric: z.enum(MODEL_METRIC_IDS).optional().catch(undefined),
});

/** The metric behind each headline figure. */
export const FIGURE_METRIC_IDS = {
  spend: "usage.cost_estimated",
  tokens: "scry.tokens",
  calls: "usage.calls",
  sessions: "usage.sessions",
  hit: "usage.cache_read_share",
} as const satisfies Record<FigureId, string>;

/** The sessions table lists the range's eight most expensive sessions. */
export const SESSION_ROW_COUNT = 8;

/**
 * A metric's total over the window's range: no `bucket`, so the API answers one point per series
 * over the whole span, which is the only correct total of a distinct count or a ratio.
 */
export function metricTotalOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  metricId: string,
): MetricOptions {
  return windowQueryOptions(timeWindow, nowMs, (span) => metricPagesQueryOptions(metricId, span));
}

/**
 * The headline figures over the window, in one request: each figure's total and its buckets,
 * picked at `nowMs` and cut in `timeZone` (`useMetricTimeZone`), over the range and, when the
 * window compares, over the compared period, shifted as its chart's is (`windowSpans`); skipped
 * while the zone is undefined, until the install's zones load.
 */
export function usageFiguresOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  timeZone: string | undefined,
  { isPhone, purpose = "display" }: { isPhone: boolean; purpose?: "display" | "prefetch" },
): UsageFiguresOptions {
  return pairedWindowQueryOptions(
    timeWindow,
    nowMs,
    timeZone,
    ({ current, compared }, bucket) => {
      const params = {
        ...current,
        ...(compared === null ? {} : { compared_from: compared.from, compared_to: compared.to }),
        bucket,
        time_zone: timeZone,
      };
      return getUsageFiguresQueryOptions(params, {
        query: {
          // A loader starts this shared read before either page subscribes. Let it finish
          // under the API client's timeout across a brief gap between subscribers. Reads
          // started by the page, including refreshes, keep Query's cancellation signal.
          ...(purpose === "prefetch" ? { queryFn: () => usageFigures(params) } : {}),
          // Home already shares Usage's objects. Comparing every model in every bucket
          // with an older snapshot delays navigation.
          structuralSharing: false,
        },
      });
    },
    // Each bucket carries every model and billing split. A phone reads only as many as its
    // plot can distinguish. The server still computes each period's total over the full range.
    { mark: isPhone ? "compact" : "lines" },
  );
}

/** The last successful read of this range, resolution, comparison and zone, while still fresh. */
export function freshFigures(
  client: QueryClient,
  options: UsageFiguresOptions,
  nowMs: number,
): QueryState<UsageFiguresQueryResult, UsageFiguresQueryError> | undefined {
  const cached = client.getQueryState(options.queryKey);
  const freshMs = client.getDefaultOptions().queries?.staleTime;
  if (cached?.status !== "success" || cached.isInvalidated || typeof freshMs !== "number") {
    return undefined;
  }
  return nowMs - cached.dataUpdatedAt < freshMs ? cached : undefined;
}

/** Keep matching figures on screen while the comparison or chart resolution loads. */
export function useUsageFigures(
  timeWindow: TimeWindow,
  nowMs: number,
  timeZone: string | undefined,
  page: "home" | "usage",
): FiguresQuery {
  const client = useQueryClient();
  const isPhone = useIsPhone();
  const current: TimeWindow = { range: timeWindow.range, compare: "off" };
  const selected = page === "home" ? current : timeWindow;
  return useQuery({
    ...usageFiguresOptions(selected, nowMs, timeZone, { isPhone }),
    // Home's panels share the loader's error and Retry. Mounting one must not repeat the read.
    retryOnMount: page !== "home",
    placeholderData: (figures, previous) => {
      if (timeZone === undefined) return undefined;
      // Rotation changes only the bucket size. Reuse the visible plot and its actual interval
      // label, never a previous range, comparison or zone.
      if (previous?.state.status === "success" && !previous.state.isInvalidated) {
        const resized = usageFiguresOptions(selected, nowMs, timeZone, { isPhone: !isPhone });
        if (previous.queryHash === hashKey(resized.queryKey)) return figures;
      }
      if (timeWindow.compare === "off") return undefined;
      const other = page === "home" ? timeWindow : current;
      const options = usageFiguresOptions(other, nowMs, timeZone, { isPhone });
      return freshFigures(client, options, nowMs)?.data;
    },
  });
}

/**
 * `id`'s answers among `figures`, the figures' answer, which answers every figure; throws when it
 * lacks one, a broken API contract.
 */
export function figureAnswer(figures: UsageFiguresOutput, id: FigureId): UsageFigureOutput {
  const metricId = FIGURE_METRIC_IDS[id];
  const figure = figures.figures.find((answer) => answer.metric === metricId);
  if (figure === undefined) {
    throw new Error(`cannot find figure ${metricId} in the figures' answer`);
  }
  return figure;
}

/** The count and the actual interval of the figures a list adds up to. */
export type RankingWindow = ApiSpan & { table: string; time_zone: string | undefined };

/** The window `figures` read: undefined while they load, and null once they failed. */
export function rankingWindow(
  { data, isPending }: FiguresQuery,
  timeZone: string | undefined,
): RankingWindow | null | undefined {
  if (data === undefined) return isPending ? undefined : null;
  const { from, to } = figureAnswer(data.data, "spend").current.total;
  return { from, to, table: data.data.table, time_zone: timeZone };
}

/**
 * `optionsFor` over the figures' `window`, or over the range itself without one. New figures bring
 * a new count, and with it a new key, so the rows shown stay until the next ones load: those of
 * the same range and params, whatever their basis.
 */
function rankedOptions<TOptions extends CostliestSessionsOptions | WorkCostsOptions>(
  timeWindow: TimeWindow,
  nowMs: number,
  window: RankingWindow | null | undefined,
  optionsFor: (span: ApiSpan) => TOptions,
): TOptions {
  const ranged = windowQueryOptions(timeWindow, nowMs, optionsFor);
  const shown = rowsKey(ranged.queryKey);
  const options = {
    ...ranged,
    placeholderData: (rows: unknown, previous: { queryKey: QueryKey } | undefined) =>
      previous !== undefined && rowsKey(previous.queryKey) === shown ? rows : undefined,
  };
  if (window === null || window === undefined) return options;
  return {
    ...options,
    queryFn: optionsFor(window).queryFn,
    queryKey: [...ranged.queryKey, window],
    // A count never changes, and the server drops it after five minutes.
    staleTime: "static",
  };
}

/** A ranked read's key without its count and the basis it ranks by. */
function rowsKey([path, params]: QueryKey): string {
  const named = typeof params === "object" ? params : {};
  return hashKey([path, { ...named, rank_by: undefined }]);
}

/**
 * The range's most expensive sessions by `basis`: the total (the default), money spent or plan
 * value.
 */
export function costliestSessionsOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  basis: SpendBasis,
  window: RankingWindow | null | undefined,
  treeLimit?: number,
): CostliestSessionsOptions {
  return rankedOptions(timeWindow, nowMs, window, (span) => ({
    ...getCostliestSessionsQueryOptions({
      ...span,
      limit: treeLimit ?? SESSION_ROW_COUNT,
      rank_by: basis,
      ...(treeLimit === undefined ? {} : { tree: true }),
    }),
    meta: SLOW_READ,
  }));
}

/**
 * The range's costliest groups by `basis`, as many as the API returns: repositories, or one
 * `repository`'s branches or pull requests.
 */
export function workCostsOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  {
    grouping,
    window,
    basis,
    repository,
  }: {
    window: RankingWindow | null | undefined;
    grouping: WorkCostsParams["group_by"];
    basis: SpendBasis;
    repository?: string;
  },
): WorkCostsOptions {
  return rankedOptions(timeWindow, nowMs, window, (span) => ({
    ...getWorkCostsQueryOptions({
      ...span,
      group_by: grouping,
      ...(repository === undefined ? {} : { repository }),
      limit: workCostsParamsLimitMax,
      rank_by: basis,
    }),
    meta: SLOW_READ,
  }));
}

/**
 * Starts every query the Usage page's first screen reads over `timeWindow` at `nowMs` that needs no
 * time zone, without awaiting them, so the fetches start on navigation (web/STYLE.md
 * Router 7). The costliest sessions, below the fold, read once their panel shows.
 */
export function prefetchUsageZoneFree(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  nowMs: number,
): void {
  const metricOptions = [
    metricTotalOptions(timeWindow, nowMs, "usage.coverage"),
    metricTotalOptions(LAST_HOUR, nowMs, "usage.cost_estimated"),
  ];
  // A failure shows in the page's own query; the prefetch only starts the fetch.
  for (const options of metricOptions) {
    void queryClient.query({ ...options, staleTime: "static" }).catch(noop);
  }
  void queryClient
    .query({ ...uncountedOptions(timeWindow, nowMs), staleTime: "static" })
    .catch(noop);
  if (!isBelow("md")) {
    void queryClient.query({ ...runningSessionsOptions(), staleTime: "static" }).catch(noop);
  }
}

/**
 * Starts the Usage page's read over `timeWindow` at `nowMs` that needs `timeZone`, its figures,
 * without awaiting it (web/STYLE.md Router 7).
 */
export function prefetchUsageZoned(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  nowMs: number,
  timeZone: string,
): void {
  // A failure shows in the page's own query; the prefetch only starts the fetch.
  void queryClient
    .query({
      ...usageFiguresOptions(timeWindow, nowMs, timeZone, {
        isPhone: isPhoneViewport(),
        purpose: "prefetch",
      }),
      staleTime: "static",
    })
    .catch(noop);
}
