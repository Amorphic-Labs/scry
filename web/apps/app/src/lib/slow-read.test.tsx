// @vitest-environment node
import { QueryClient } from "@tanstack/react-query";
import {
  Outlet,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import { expect, test } from "vite-plus/test";
import {
  PRELOAD_ONLY,
  SLOW_READ,
  SLOW_READ_REFRESH_MS,
  isDueForLiveRefresh,
  isOnSlowPage,
} from "./slow-read";

function cachedQuery(meta: Record<string, unknown>, updatedAtMs: number) {
  const queryClient = new QueryClient();
  queryClient.setQueryData(["read"], 1, { updatedAt: updatedAtMs });
  const query = queryClient.getQueryCache().find({ queryKey: ["read"] });
  if (query === undefined) throw new Error("the query isn't cached");
  query.setOptions({ queryKey: ["read"], meta });
  return query;
}

const CHEAP_PAGE = { isSlowPage: false };

test("live refresh refetches a cheap read on every tick", () => {
  expect(isDueForLiveRefresh(cachedQuery({}, 1_000), 1_001, CHEAP_PAGE)).toBe(true);
});

test("live refresh skips an offscreen preload even after the slow-read interval", () => {
  const query = cachedQuery(PRELOAD_ONLY, 1_000);
  expect(isDueForLiveRefresh(query, 1_000 + SLOW_READ_REFRESH_MS, CHEAP_PAGE)).toBe(false);
});

test("live refresh refetches a slow read only once its data is five minutes old", () => {
  const query = cachedQuery(SLOW_READ, 1_000);
  expect(isDueForLiveRefresh(query, 1_000 + SLOW_READ_REFRESH_MS - 1, CHEAP_PAGE)).toBe(false);
  expect(isDueForLiveRefresh(query, 1_000 + SLOW_READ_REFRESH_MS, CHEAP_PAGE)).toBe(true);
});

test("on a page whose reads are slow together, live refresh waits five minutes for a cheap read", () => {
  const query = cachedQuery({}, 1_000);
  const slowPage = { isSlowPage: true };
  expect(isDueForLiveRefresh(query, 1_000 + SLOW_READ_REFRESH_MS - 1, slowPage)).toBe(false);
  expect(isDueForLiveRefresh(query, 1_000 + SLOW_READ_REFRESH_MS, slowPage)).toBe(true);
});

test("live refresh refetches a failing slow read only five minutes after its last attempt", async () => {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const fetched = queryClient.query({
    queryKey: ["read"],
    queryFn: () => Promise.reject(new Error("cannot read")),
    meta: SLOW_READ,
  });
  await expect(fetched).rejects.toThrow("cannot read");
  const query = queryClient.getQueryCache().find({ queryKey: ["read"] });
  if (query === undefined) throw new Error("the query isn't cached");
  const failedAtMs = query.state.errorUpdatedAt;
  expect(isDueForLiveRefresh(query, failedAtMs + SLOW_READ_REFRESH_MS - 1, CHEAP_PAGE)).toBe(false);
  expect(isDueForLiveRefresh(query, failedAtMs + SLOW_READ_REFRESH_MS, CHEAP_PAGE)).toBe(true);
});

/** A router at `path`, loaded, of a root that declares nothing over a slow page and a cheap one. */
async function loadedRouterAt(path: "/slow" | "/cheap") {
  const root = createRootRoute({ component: Outlet });
  const routeTree = root.addChildren([
    createRoute({ getParentRoute: () => root, path: "/slow", staticData: { isSlowPage: true } }),
    createRoute({ getParentRoute: () => root, path: "/cheap" }),
  ]);
  const router = createRouter({
    routeTree,
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  await router.load();
  return router;
}

test("a page whose own route declares its reads slow together is a slow page", async () => {
  expect(isOnSlowPage(await loadedRouterAt("/slow"))).toBe(true);
});

test("a page whose route declares nothing is a cheap page", async () => {
  expect(isOnSlowPage(await loadedRouterAt("/cheap"))).toBe(false);
});
