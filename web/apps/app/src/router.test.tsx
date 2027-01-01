import { getInboxMockHandler } from "@scry/api/endpoints/attention/attention.msw";
import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import { getHistoryImportMockHandler } from "@scry/api/endpoints/pipeline/pipeline.msw";
import { getRouteHintQueryOptions, getRouteHintUrl } from "@scry/api/endpoints/quota/quota";
import type { CalendarBucket } from "@scry/api/model";
import type { AnyRoute } from "@tanstack/react-router";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  rootRouteId,
} from "@tanstack/react-router";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { renderToString } from "react-dom/server";
import { shellHandlers } from "#/test-shell";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { RECENT_PAGES_KEY } from "#/lib/recent-pages";
import { browserTimeZone } from "#/lib/time-zone";
import { getRouter } from "./router";

// happy-dom has no canvas; requests still use the real loaders and generated client.
vi.mock(import("#/components/charts/echarts-engine"));
vi.mocked(mountChart).mockReturnValue({
  setOption: () => undefined,
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
});

const server = setupServer(...shellHandlers);

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  localStorage.clear();
});
afterAll(() => {
  server.close();
});

// A Start server route is an option on `createFileRoute`, which no import lint can see; data
// comes from the Rust API (web/STYLE.md, React 1).
test("no route has a Start server option", () => {
  // Spread: `Object.values` types an interface's values as `any`, an object literal's as its own.
  const routes = Object.values({ ...getRouter().routesById });
  const serverRoutes = routes
    .filter((route) => Object.hasOwn(route.options, "server"))
    .map((route) => route.id);
  expect(serverRoutes).toEqual([]);
});

// The root's title, `scry`, is the home page's; every page below it names itself
// (web/STYLE.md, Start 4).
test("every page below the home page sets its title", () => {
  const titledByTheRoot = new Set<string>([rootRouteId, "/"]);
  const routes = Object.values({ ...getRouter().routesById });
  const untitled = routes
    .filter((route) => !titledByTheRoot.has(route.id) && !Object.hasOwn(route.options, "head"))
    .map((route) => route.id);
  expect(untitled).toEqual([]);
});

// Live refresh treats every read of these pages as slow.
test("the pages whose reads are slow together, and no other, say so", () => {
  const routes = Object.values({ ...getRouter().routesById });
  const slowPages = routes
    .filter((route) => route.options.staticData?.isSlowPage === true)
    .map((route) => route.id);
  expect(slowPages.toSorted()).toEqual([
    "/latency/",
    "/settings/pipeline/",
    "/tools/",
    "/tools/$toolId/",
  ]);
});

// The top bar offers the cost basis on every page that shows money.
test("the pages that show money, and no other, say so", () => {
  const routes = Object.values({ ...getRouter().routesById });
  const moneyPages = routes
    .filter((route) => route.options.staticData?.hasMoney === true)
    .map((route) => route.id);
  expect(moneyPages.toSorted()).toEqual([
    "/",
    "/sessions/",
    "/sessions/$sessionId/",
    "/tools/",
    "/tools/$toolId/",
    "/usage/",
  ]);
});

test("even a route ready before hydration starts with the static shell's loading page", async () => {
  const router = getRouter();
  router.update({
    ...router.options,
    history: createMemoryHistory({ initialEntries: ["/settings"] }),
  });
  await router.load();
  const app = <RouterProvider router={router} />;
  expect(renderToString(app)).toContain("<output>Loading…</output>");
  render(app, { container: document });
  expect(await screen.findByRole("heading", { level: 1, name: "Settings" })).toBeDefined();
});

test("a home tile shows a 4xx at once, without retrying it", async () => {
  let requests = 0;
  server.use(
    http.get(`*${getRouteHintUrl()}`, () => {
      requests += 1;
      return HttpResponse.json(
        { type: "/problems/not-found", title: "Not found", status: 404, detail: null },
        { status: 404, headers: { "content-type": "application/problem+json" } },
      );
    }),
  );
  renderAt("/");

  // Each tile fails on its own, so the alert is the quota tile's.
  const tile = (await screen.findByRole("heading", { name: "Quota" })).closest("section");
  if (tile === null) throw new Error("the Quota heading has no tile");
  expect((await within(tile).findByRole("alert")).textContent).toContain("Not found");
  expect(requests).toBe(1);
});

test("a page doesn't fetch again what its loader already read", async () => {
  let requests = 0;
  server.use(
    http.get(`*${getRouteHintUrl()}`, () => {
      requests += 1;
      return HttpResponse.json({ options: [], readings_days: 8 });
    }),
  );
  const router = getRouter();
  // The loader's read finishes before the page mounts, as on a loaded server.
  await router.options.context.queryClient.query({
    ...getRouteHintQueryOptions(),
    staleTime: "static",
  });
  router.update({ ...router.options, history: createMemoryHistory({ initialEntries: ["/"] }) });
  render(<RouterProvider router={router} />);

  await screen.findByText("No quota readings in the last 8 days");
  await new Promise((resolve) => {
    // test-wait: observe a window without a duplicate request.
    setTimeout(resolve, 100);
  });
  expect(requests).toBe(1);
});

test("an unknown path shows the not-found page", async () => {
  renderAt("/no-such-page");

  await screen.findByRole("heading", { name: "Page not found", level: 1 });
});

test("a route that throws shows the error page", async () => {
  const rootRoute = createRootRoute();
  const throwingRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "/",
    component: () => {
      throw new Error("cannot render the card");
    },
  });
  // getRouter's options over a tree whose route throws, since none of the app's routes does.
  // `AnyRoute` lets this tree replace the app's, whose type the options carry.
  const router = createRouter<AnyRoute>({
    ...getRouter().options,
    routeTree: rootRoute.addChildren([throwingRoute]),
    history: createMemoryHistory(),
  });
  render(<RouterProvider router={router} />);

  // The raw error waits in the row's tooltip.
  expect((await screen.findByRole("alert")).textContent).toContain("Something went wrong.");
  screen.getByRole("button", { name: "Try again" });
});

test("the time range and comparison stay in the URL across a navigation", async () => {
  const router = renderAt("/tools?range=24h&compare=week");
  await screen.findByRole("button", { name: /Last 24 hours/ });

  // A navigation that names no search, as every link and `G` shortcut does.
  await router.navigate({ to: "/settings" });

  expect(router.state.location.pathname).toBe("/settings");
  expect(router.state.location.search).toEqual({ range: "24h", compare: "week" });
});

test("a time range the URL can't name falls back to the last 7 days", async () => {
  const router = renderAt("/tools?range=soon&compare=yesterday");

  await screen.findByRole("button", { name: /Last 7 days/ });
  expect(router.state.location.search).toEqual({});
});

test.each(["top bar", "tool detail"] as const)(
  "the selected metric zone survives navigation through %s",
  async (destination) => {
    const defaultZone = browserTimeZone();
    const selectedZone = defaultZone === "UTC" ? "Asia/Tokyo" : "UTC";
    const requestedZones: Array<string | null> = [];
    server.use(
      getInboxMockHandler({ items: [] }),
      getListMetricsMockHandler({ metrics: [], time_zones: [defaultZone, selectedZone] }),
      getMetricMockHandler(({ params, request }) => {
        const search = new URL(request.url).searchParams;
        const dimensions = search.getAll("group_by").filter((name) => name !== "");
        if (search.has("bucket")) requestedZones.push(search.get("time_zone"));
        return {
          metric: params.metricId,
          from: search.get("from") ?? "",
          to: search.get("to") ?? "",
          bucket: requestedBucket(search),
          dimensions,
          values: [
            "call_count",
            "run_count",
            "failure_count",
            "failure_rate",
            "denied_count",
            "duration_ms_p50",
            "duration_ms_p95",
            "result_bytes_p95",
            "wait_count",
            "wait_ms",
            "wait_ms_p95",
            "context_tokens",
            "measured_call_count",
            "cost_estimated",
            "unpriced_call_count",
            "llm_call_count",
            "priced_line_count",
            "unpriced_line_count",
          ].map((name) => ({
            name,
            description: name,
            unit: "count",
            is_additive: true,
            empty_bucket: "zero",
          })),
          series: [
            {
              dimensions: dimensions.map((name) => {
                if (name === "harness") return "claude-code";
                if (name === "billing_kind") return "included";
                if (name === "tool") return "Read";
                if (name === "kind") return "builtin";
                return null;
              }),
              points: [],
            },
          ],
          next_page_token: null,
        };
      }),
    );
    const router = renderAt(
      `/no-such-page?range=24h&compare=week&zone=${encodeURIComponent(selectedZone)}&unrelated=local`,
    );
    await router.load();
    await screen.findByRole("button", { name: /Last 24 hours/ });

    if (destination === "top bar") {
      const link = screen.getByRole("link", { name: "Tools" });
      // Follow the real top-bar link's destination through the router, without a DOM click.
      await router.navigate({ href: link.getAttribute("href") ?? "" });
    } else {
      await router.navigate({ to: "/tools/$toolId", params: { toolId: "builtin:Read" } });
    }

    await waitFor(() => {
      expect(requestedZones.length).toBeGreaterThan(0);
    });
    expect({
      search: router.state.location.search,
      requestedZones: [...new Set(requestedZones)],
    }).toEqual({
      search: { range: "24h", compare: "week", zone: selectedZone },
      requestedZones: [selectedZone],
    });

    // The time control clears the default by explicitly navigating with `zone: undefined`.
    await router.navigate({ to: "/tools", search: { zone: undefined } });
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ range: "24h", compare: "week" });
    });
    await router.navigate({ to: "/tools" });
    expect(router.state.location.search).toEqual({ range: "24h", compare: "week" });
  },
);

test("a page shows only the time controls it uses", async () => {
  renderAt("/tools");
  await screen.findByRole("button", { name: /Last 7 days/ });
  cleanup();

  renderAt("/settings");

  await screen.findByRole("navigation", { name: "Settings sections" });
  expect(screen.queryByRole("button", { name: /Last 7 days/ })).toBeNull();
});

test("a page that shows money offers the cost basis, and a page without money doesn't", async () => {
  renderAt("/tools");
  await screen.findByRole("button", { name: "Cost basis: Total" });
  cleanup();

  renderAt("/settings");

  await screen.findByRole("navigation", { name: "Settings sections" });
  expect(screen.queryByRole("button", { name: /^Cost basis/u })).toBeNull();
});

test("every page visited becomes a recent page, newest first", async () => {
  const router = renderAt("/tools");
  await screen.findByRole("button", { name: /Last 7 days/ });

  await router.navigate({ to: "/settings" });
  await router.navigate({ to: "/tools" });

  expect(JSON.parse(localStorage.getItem(RECENT_PAGES_KEY) ?? "null")).toEqual([
    "/tools",
    "/settings",
  ]);
});

// The Sessions and System health pages' own tests check theirs. The rest of each page's reads fail
// here, which its panels say in their places.
test.each([
  "/",
  "/usage",
  "/tools",
  "/tools/builtin:Read",
  "/latency",
  "/latency?harness=grok-build",
])(
  "%s says its totals are incomplete while history is imported",
  { timeout: 20_000 },
  async (path) => {
    server.use(
      getHistoryImportMockHandler({
        is_importing: true,
        is_waiting_for_disk: false,
        sessions_ready: 1240,
        sessions_total: 5000,
      }),
    );
    renderAt(path);

    // A page's chunk takes seconds to load on a busy machine.
    const notice = await screen.findByRole("note", undefined, { timeout: 15_000 });
    expect(notice.textContent).toContain("1,240 of 5,000 sessions");
  },
);

function renderAt(path: string) {
  const router = getRouter();
  router.update({ ...router.options, history: createMemoryHistory({ initialEntries: [path] }) });
  render(<RouterProvider router={router} />);
  return router;
}

/** The calendar bucket of a synthetic metric response, matching its request. */
function requestedBucket(search: URLSearchParams): CalendarBucket | null {
  const param = search.get("bucket");
  if (param === null) return null;
  const [, count = "", letter = ""] = /^(\d+)([mhdw])$/u.exec(param) ?? [];
  const units = new Map<string, CalendarBucket["unit"]>([
    ["m", "minute"],
    ["h", "hour"],
    ["d", "day"],
    ["w", "week"],
  ]);
  const unit = units.get(letter);
  if (unit === undefined) throw new Error(`cannot read bucket ${param}`);
  return { count: Number(count), unit, time_zone: search.get("time_zone") ?? "UTC" };
}
