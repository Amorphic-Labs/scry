// oxlint-disable-next-line import/no-unassigned-import -- it configures zod before the imports below build schemas
import "#/lib/zod-config";
import {
  MutationCache,
  QueryCache,
  QueryClient,
  QueryClientProvider,
  noop,
} from "@tanstack/react-query";
import { getUsageFiguresQueryKey } from "@scry/api/endpoints/usage-cost/usage-cost";
import { createRouter as createTanStackRouter } from "@tanstack/react-router";
import { RouteError } from "#/components/route-error";
import { RouteNotFound } from "#/components/route-not-found";
import { RoutePending } from "#/components/route-pending";
import { isConnectionLimited } from "#/lib/connection";
import { canRetry, refetchAfterBusy, retryDelay } from "#/lib/query-retry";
import { isTableGone } from "#/lib/problem";
import { checkSignedOut } from "#/lib/sign-in";
import { routeTree } from "./routeTree.gen";

/**
 * How long a read counts as fresh, so a page doesn't fetch again on mount what its loader just
 * read. The top bar's refresh and mutations still refetch by invalidating; a mount, a return to
 * the window or a reconnect refetches only a read older than this.
 */
const FRESH_READ_MS = 30_000;

export function getRouter() {
  const queryClient = new QueryClient({
    queryCache: new QueryCache({
      onError: (error) => {
        checkSignedOut(error);
        // A list reads the count of the figures above it. Once the server has dropped that count,
        // new figures name one it still holds; figures just read name none better.
        if (isTableGone(error)) {
          void queryClient.invalidateQueries(
            { queryKey: getUsageFiguresQueryKey(), stale: true },
            // Several lists can find it gone at once.
            { cancelRefetch: false },
          );
        }
      },
    }),
    mutationCache: new MutationCache({ onError: checkSignedOut }),
    defaultOptions: {
      queries: {
        retry: canRetry,
        retryDelay,
        refetchInterval: refetchAfterBusy,
        staleTime: FRESH_READ_MS,
      },
    },
  });
  // Development only: the query cache where TanStack Query's browser devtools look for it,
  // to read each query's state.
  if (import.meta.env.DEV && typeof document !== "undefined") {
    Object.assign(globalThis, { __TANSTACK_QUERY_CLIENT__: queryClient });
  }
  const router = createTanStackRouter({
    routeTree,
    context: { queryClient },
    scrollRestoration: true,
    defaultPreload: "intent",
    // Crossing a list or the rail can touch several links. A click or touch still starts at once.
    defaultPreloadDelay: 100,
    defaultPreloadStaleTime: 0,
    // Quick routes keep the current screen. Once visible, give the fallback time to register.
    defaultPendingMs: 250,
    defaultPendingMinMs: 100,
    defaultPendingComponent: RoutePending,
    defaultErrorComponent: RouteError,
    defaultNotFoundComponent: RouteNotFound,
    Wrap: ({ children }) => (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    ),
  });
  // Warm the next dashboards and each list's detail view during idle time. Leave data and the
  // chart engine until the reader chooses a page.
  if (typeof globalThis.requestIdleCallback === "function") {
    type RouteId = keyof typeof router.routesById;
    const next = new Map<string, readonly RouteId[]>([
      ["/", ["/sessions/", "/usage/"]],
      ["/usage", ["/tools/", "/latency/"]],
      ["/sessions", ["/sessions/$sessionId/"]],
      ["/tools", ["/tools/$toolId/"]],
      ["/monitors", ["/monitors/$monitorId/"]],
    ]);
    router.subscribe("onResolved", ({ toLocation }) => {
      const routes = next.get(toLocation.pathname);
      if (routes === undefined) return;
      globalThis.requestIdleCallback(() => {
        if (document.hidden || router.latestLocation.pathname !== toLocation.pathname) return;
        if (isConnectionLimited()) return;
        for (const route of routes) {
          // A failed import retries or reaches the route's error boundary on navigation.
          void router.loadRouteChunk(router.routesById[route])?.catch(noop);
        }
      });
    });
  }

  // The router scrolls to the top on every navigation unless told not to, which suits a new page
  // but not a switch, tab or range that only rewrites this page's search: those keep the scroll.
  // Every `<Link>`, `navigate` and redirect commits through here, so no control has to pass
  // `resetScroll`; Back and Forward don't commit, and restore positions as before. The path compares
  // with the page on screen, not the last commit, so a link clicked twice before its page renders
  // still starts at the top.
  const { commitLocation } = router;
  router.commitLocation = (location) => {
    const onScreen = router.stores.resolvedLocation.get() ?? router.latestLocation;
    return commitLocation({
      ...location,
      resetScroll: location.resetScroll ?? location.pathname !== onScreen.pathname,
    });
  };

  return router;
}

declare module "@tanstack/react-router" {
  interface Register {
    router: ReturnType<typeof getRouter>;
  }
}
