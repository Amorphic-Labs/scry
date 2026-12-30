import type { Query } from "@tanstack/react-query";
import type { AnyRouter } from "@tanstack/react-router";

/**
 * The `meta` of a range read that costs about a CPU-second or more on the server, which live
 * refresh refetches at most every five minutes.
 */
export const SLOW_READ = { slowRead: true } as const;

/** Keep an offscreen preload out of the live timer. Manual refresh still invalidates it. */
export const PRELOAD_ONLY = { preloadOnly: true } as const;

/** A lookup that stays current for the session, but can recover on a later tick. */
export const REFRESH_ON_ERROR = { refreshOnError: true } as const;

/** How often live refresh refetches a slow read. */
export const SLOW_READ_REFRESH_MS = 5 * 60_000;

/**
 * Live refresh skips preloads and successful static lookups. A cheap read refreshes every
 * tick. A slow read, or a read of a slow page, waits five minutes after each attempt.
 */
export function isDueForLiveRefresh(
  query: Query,
  nowMs: number,
  { isSlowPage }: { isSlowPage: boolean },
): boolean {
  if (query.meta?.["preloadOnly"] === true) return false;
  if (query.meta?.["refreshOnError"] === true && query.state.status === "success") return false;
  const { dataUpdatedAt, errorUpdatedAt } = query.state;
  return (
    (!isSlowPage && query.meta?.["slowRead"] !== true) ||
    nowMs - Math.max(dataUpdatedAt, errorUpdatedAt) >= SLOW_READ_REFRESH_MS
  );
}

declare module "@tanstack/react-router" {
  interface StaticDataRouteOption {
    /**
     * Whether the page's reads together cost about a CPU-second or more on the server, so live
     * refresh treats each as slow.
     */
    isSlowPage?: true;
  }
}

/**
 * Whether `router` is now on a page whose deepest matched route declares its reads slow together
 * (`staticData.isSlowPage`). A read, not a subscription: a live-refresh tick asks when it runs, so
 * no component re-renders, or updates during another's render, when the matches change.
 */
export function isOnSlowPage(router: AnyRouter): boolean {
  return router.state.matches.at(-1)?.staticData.isSlowPage === true;
}
