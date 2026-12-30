import { getListMetricsMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { isDueForLiveRefresh } from "./slow-read";
import { timeSearchSchema } from "./time-range";
import {
  loadMetricTimeZone,
  metricTimeZonesOptions,
  prefetchPageMetrics,
  useMetricTimeZone,
} from "./time-zone";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.unstubAllEnvs();
});
afterAll(() => {
  server.close();
});

function newQueryClient() {
  return new QueryClient({ defaultOptions: { queries: { retry: false } } });
}

function ZoneProbe() {
  return <output>{useMetricTimeZone() ?? "loading"}</output>;
}

test("a dashboard starts totals immediately but builds reads only once with cached zones", async () => {
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC", "America/Los_Angeles"] }),
  );
  const client = newQueryClient();
  const visits: Array<string | null> = [];
  const visit = (zone: string | null) => {
    visits.push(zone);
  };
  prefetchPageMetrics(client, "UTC", visit);
  expect(visits).toEqual([null]);
  await waitFor(() => {
    expect(visits).toEqual([null, "UTC"]);
  });
  prefetchPageMetrics(client, "America/Los_Angeles", visit);
  await waitFor(() => {
    expect(visits).toEqual([null, "UTC", "America/Los_Angeles"]);
  });
});

test.each([
  {
    name: "the reader's listed pick",
    path: "/?zone=UTC",
    browserZone: "America/Los_Angeles",
    zone: "UTC",
  },
  {
    name: "the browser's listed zone",
    path: "/",
    browserZone: "America/Los_Angeles",
    zone: "America/Los_Angeles",
  },
  {
    name: "the install's first zone",
    path: "/?zone=Asia%2FKathmandu",
    browserZone: "Europe/Berlin",
    zone: "UTC",
  },
])("a loader and a page name the same zone: $name", async ({ path, browserZone, zone }) => {
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC", "America/Los_Angeles"] }),
  );
  // The browser's zone, as the reader's machine sets it.
  vi.stubEnv("TZ", browserZone);
  const router = createRouter({
    routeTree: createRootRoute({ validateSearch: timeSearchSchema, component: ZoneProbe }),
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  render(
    <QueryClientProvider client={newQueryClient()}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );

  const pageZone = await waitFor(() => {
    const shown = screen.getByRole("status").textContent;
    if (shown === "loading") throw new Error("the install's zones haven't loaded");
    return shown;
  });
  const loaderZone = await loadMetricTimeZone(newQueryClient(), router.state.location.search.zone);
  expect({ pageZone, loaderZone }).toEqual({ pageZone: zone, loaderZone: zone });
});

function ZonesObserver() {
  useQuery(metricTimeZonesOptions());
  return null;
}

test("live refresh recovers a failed registry and leaves a successful one to manual refresh", async () => {
  const client = newQueryClient();
  let reads = 0;
  server.use(
    http.get("*/api/v0/metrics", () => {
      reads += 1;
      return reads === 1
        ? new HttpResponse(null, { status: 500 })
        : HttpResponse.json({ metrics: [], time_zones: ["UTC"] });
    }),
  );
  const reader = (
    <QueryClientProvider client={client}>
      <ZonesObserver />
    </QueryClientProvider>
  );
  const first = render(reader);
  const tick = () =>
    client.invalidateQueries({
      predicate: (query) => isDueForLiveRefresh(query, Date.now(), { isSlowPage: false }),
    });
  await waitFor(() => {
    expect(reads).toBe(1);
    expect(client.isFetching()).toBe(0);
  });
  first.unmount();
  render(reader);
  expect(client.isFetching()).toBe(0);
  await act(tick);
  expect(reads).toBe(2);
  await act(tick);
  expect(reads).toBe(2);
  await act(() => client.invalidateQueries());
  expect(reads).toBe(3);
});

// A component that reads the zones, such as the top bar's time controls, can remount while a
// loader waits for them, as the whole tree does on a page's first load.
test("a loader's zone survives a reader of the zones unmounting mid-fetch", async () => {
  let respond = () => {};
  const responded = new Promise<void>((resolve) => {
    respond = resolve;
  });
  let markRequested = () => {};
  const requested = new Promise<void>((resolve) => {
    markRequested = resolve;
  });
  server.use(
    getListMetricsMockHandler(async () => {
      markRequested();
      await responded;
      return { metrics: [], time_zones: ["UTC"] };
    }),
  );
  const queryClient = newQueryClient();
  const loaderZone = loadMetricTimeZone(queryClient, "UTC");
  const { unmount } = render(
    <QueryClientProvider client={queryClient}>
      <ZonesObserver />
    </QueryClientProvider>,
  );
  await requested;

  unmount();
  respond();

  await expect(loaderZone).resolves.toBe("UTC");
});

test.each([
  { name: "a zone the browser doesn't know", path: "/?zone=Bad%2FZone", zone: "Europe/Berlin" },
  { name: "a known zone", path: "/?zone=Asia%2FKathmandu", zone: "Asia/Kathmandu" },
  { name: "UTC", path: "/?zone=UTC", zone: "UTC" },
  { name: "no pick", path: "/", zone: "Europe/Berlin" },
])(
  "a failed zone list leaves a page the pick only when it is a real zone: $name",
  async ({ path, zone }) => {
    server.use(http.get("*/api/v0/metrics", () => new HttpResponse(null, { status: 500 })));
    vi.stubEnv("TZ", "Europe/Berlin");
    const router = createRouter({
      routeTree: createRootRoute({ validateSearch: timeSearchSchema, component: ZoneProbe }),
      history: createMemoryHistory({ initialEntries: [path] }),
    });
    render(
      <QueryClientProvider client={newQueryClient()}>
        <RouterProvider router={router} />
      </QueryClientProvider>,
    );

    await waitFor(() => {
      expect(screen.getByRole("status").textContent).toBe(zone);
    });
  },
);
