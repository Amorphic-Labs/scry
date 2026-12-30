import { getListSessionsQueryOptions } from "@scry/api/endpoints/sessions/sessions";
import { listSessionsParamsLimitMax } from "@scry/api/model";
import { getCostliestSessionsQueryOptions } from "@scry/api/endpoints/usage-cost/usage-cost";
import type { CostliestSessionsQueryResult } from "@scry/api/endpoints/usage-cost/usage-cost";
import type { SpendBasis } from "#/lib/billing";
import { SLOW_READ } from "#/lib/slow-read";
import { quotaHintOptions } from "#/routes/usage/-components/quota-queries";
import { noop } from "@tanstack/react-query";
import { isBelow, isPhoneViewport } from "#/lib/breakpoints";
import type { QueryClient } from "@tanstack/react-query";
import { defaultWindowInboxOptions } from "#/lib/inbox-queries";
import { metricPagesQueryOptions } from "#/lib/metric-pages";
import type { MetricOptions } from "#/lib/metric-reads";
import { runningSessionsOptions } from "#/lib/running-sessions";
import { windowQueryOptions } from "#/lib/time-range";
import type { ApiSpan, TimeWindow } from "#/lib/time-range";
import { listFilters, sessionPageOptions } from "#/routes/sessions/-components/session-queries";
import {
  freshFigures,
  usageFiguresOptions,
  useUsageFigures,
} from "#/routes/usage/-components/usage-queries";
import type { FiguresQuery } from "#/routes/usage/-components/usage-queries";

type CostliestSessionsOptions = ReturnType<
  typeof getCostliestSessionsQueryOptions<CostliestSessionsQueryResult>
>;

/** Home compares nothing, so its range-shaped reads ask for no compared period. */
function uncompared(timeWindow: TimeWindow): TimeWindow {
  return { range: timeWindow.range, compare: "off" };
}

/** The headline, money track and billing breakdown share one read at the same resolution. */
export function useHomeFigures(
  timeWindow: TimeWindow,
  nowMs: number,
  timeZone: string | undefined,
): FiguresQuery {
  return useUsageFigures(timeWindow, nowMs, timeZone, "home");
}

/** The range's spend Claude Code attributes to each subagent type, per billing kind. */
export function subagentSpendOptions(
  timeWindow: TimeWindow,
  span: ApiSpan | undefined,
): MetricOptions {
  const options = metricPagesQueryOptions("tools.attributed_cost", {
    from: span?.from ?? "",
    to: span?.to ?? "",
    group_by: ["subagent_type", "billing_kind"],
  });
  return timeWindow.range.kind === "absolute" ? options : { ...options, staleTime: "static" };
}

/** The Sessions page's first read over `timeWindow`, whose count the link to that page shows. */
export function linkedSessionsOptions(
  timeWindow: TimeWindow,
  nowMs: number,
): ReturnType<typeof sessionPageOptions> {
  return sessionPageOptions(timeWindow, nowMs, listFilters({}), null);
}

/** Recent and costliest sessions share a row count so the two lists line up. */
export const HOME_SESSION_ROW_COUNT = 12;

/**
 * The root sessions whose trees cost the most of `basis` in the range, each with its tree's own and
 * rebuild cost.
 */
export function costliestTreesOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  basis: SpendBasis,
): CostliestSessionsOptions {
  return windowQueryOptions(uncompared(timeWindow), nowMs, (span) => ({
    ...getCostliestSessionsQueryOptions({
      ...span,
      limit: HOME_SESSION_ROW_COUNT,
      rank_by: basis,
      tree: true,
    }),
    meta: SLOW_READ,
  }));
}

/** The chart takes the largest page with live sessions first. The list takes the newest roots. */
export function homeSessionsOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  view: "chart" | "recent",
): ReturnType<typeof sessionPageOptions> {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    getListSessionsQueryOptions({
      ...span,
      origin: "all",
      sort: "started",
      direction: "desc",
      running_first: view === "chart",
      limit: view === "chart" ? listSessionsParamsLimitMax : HOME_SESSION_ROW_COUNT,
    }),
  );
}

/**
 * Starts every read Home's first screen makes that needs no time zone, without awaiting them
 * (web/STYLE.md Router 7).
 */
export function prefetchHomeZoneFree(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  nowMs: number,
  { basis, isPreload }: { basis: SpendBasis; isPreload: boolean },
): void {
  // Hover warms only the shared figures. The timeline reads sessions when it comes into view.
  if (isPreload) return;
  // Each panel reports its own query failure and offers a retry.
  void queryClient.query({ ...runningSessionsOptions(), staleTime: "static" }).catch(noop);
  void queryClient
    .query({ ...linkedSessionsOptions(timeWindow, nowMs), staleTime: "static" })
    .catch(noop);
  void queryClient.query({ ...defaultWindowInboxOptions(), staleTime: "static" }).catch(noop);
  // On phones the quota and session panels start their reads when scrolled into view.
  if (isBelow("lg")) return;
  void queryClient.query({ ...quotaHintOptions(), staleTime: "static" }).catch(noop);
  void queryClient
    .query({ ...costliestTreesOptions(timeWindow, nowMs, basis), staleTime: "static" })
    .catch(noop);
}

/** Starts Home's reads cut in `timeZone`, without awaiting them (web/STYLE.md Router 7). */
export function prefetchHomeZoned(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  nowMs: number,
  timeZone: string,
): void {
  const isPhone = isPhoneViewport();
  const options = usageFiguresOptions(uncompared(timeWindow), nowMs, timeZone, {
    isPhone,
    purpose: "prefetch",
  });
  // A refresh in Usage can leave an older Home read in the cache. Reuse the newer figures
  // at their original age without replacing a pending read or a more recent error.
  const home = queryClient.getQueryState(options.queryKey);
  if (timeWindow.compare !== "off" && (home === undefined || home.fetchStatus === "idle")) {
    const usage = usageFiguresOptions(timeWindow, nowMs, timeZone, { isPhone });
    const paired = freshFigures(queryClient, usage, nowMs);
    if (
      paired?.data !== undefined &&
      (home === undefined ||
        paired.dataUpdatedAt > Math.max(home.dataUpdatedAt, home.errorUpdatedAt))
    ) {
      const { data } = paired.data;
      const figures = data.figures.map((figure) => ({ ...figure, compared: null }));
      queryClient.setQueryData(
        options.queryKey,
        { ...paired.data, data: { ...data, figures } },
        { updatedAt: paired.dataUpdatedAt },
      );
      return;
    }
  }
  // A failure shows in the headline's own query; the prefetch only starts the fetch.
  void queryClient.query({ ...options, staleTime: "static" }).catch(noop);
}
