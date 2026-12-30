import { getListMetricsMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { hydrateRoot } from "react-dom/client";
import { renderToString } from "react-dom/server";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { TooltipProvider } from "#/components/ui/tooltip";
import HeartPulseIcon from "lucide-react/icons/heart-pulse";
import { spendBasisSearchSchema } from "#/lib/billing";
import type { TimeUse } from "#/lib/time-range";
import { Rail } from "./rail";
import { SkipLink, TopBar } from "./top-bar";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

/** The top bar at `path`, with Monitors and Latency in the nav and System health under Settings. */
function renderAt(
  path: string,
  { timeUse = "none", hasMoney = false, hasWarning = false }: Partial<RenderOptions> = {},
) {
  server.use(getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }));
  const root = createRootRoute({
    validateSearch: spendBasisSearchSchema,
    component: () => (
      <TooltipProvider>
        <TopBar
          nav={[
            { label: "Monitors", to: "/monitors" },
            { label: "Latency", to: "/latency" },
          ]}
          settingsPages={[
            {
              label: "System health",
              icon: HeartPulseIcon,
              to: "/settings/pipeline",
              alert: () =>
                hasWarning ? <span className="sr-only">Pipeline needs a look</span> : null,
            },
          ]}
          timeUse={timeUse}
          hasMoney={hasMoney}
          onOpenPalette={() => undefined}
        />
      </TooltipProvider>
    ),
  });
  const page = (id: string) => createRoute({ getParentRoute: () => root, path: id });
  const router = createRouter({
    routeTree: root.addChildren([
      page("/monitors"),
      page("/monitors/new"),
      page("/latency"),
      page("/settings"),
      page("/settings/pipeline"),
    ]),
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  render(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return router;
}

interface RenderOptions {
  timeUse: TimeUse;
  hasMoney: boolean;
  hasWarning: boolean;
}

test("the mobile Pages button describes the pipeline warning separately from its name", async () => {
  const matchMedia = globalThis.matchMedia.bind(globalThis);
  const narrow = matchMedia("(width < 64rem)");
  vi.spyOn(narrow, "matches", "get").mockReturnValue(true);
  vi.spyOn(globalThis, "matchMedia").mockImplementation((query) =>
    query === narrow.media ? narrow : matchMedia(query),
  );
  renderAt("/monitors", { hasWarning: true });
  await screen.findByRole("button", { name: "Pages", description: "Pipeline needs a look" });
});

test("a page under a nav item's path names the page and links back to its list", async () => {
  renderAt("/monitors/new");

  const name = await screen.findByRole("link", { name: "Monitors" });
  expect(name.getAttribute("href")).toBe("/monitors");
  expect(screen.queryByText("Latency")).toBeNull();
});

test("a page at the item's own path names the page, with no link to itself", async () => {
  renderAt("/latency");

  const name = await screen.findByText("Latency");
  expect(name.closest("a")).toBeNull();
  expect(screen.queryByText("Monitors")).toBeNull();
});

test("a page that reads no range shows no time button", async () => {
  renderAt("/monitors");
  await screen.findByText("Monitors");
  expect(screen.queryByRole("button", { name: /^Time range/u })).toBeNull();
});

test("a page without money shows no cost basis button", async () => {
  renderAt("/monitors");
  await screen.findByText("Monitors");
  expect(screen.queryByRole("button", { name: /^Cost basis/u })).toBeNull();
});

test("the cost basis button opens on Total and keeps another pick in the URL, Total leaving it out", async () => {
  const router = renderAt("/latency", { hasMoney: true });

  fireEvent.click(await screen.findByRole("button", { name: "Cost basis: Total" }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: /^Spent/u }));
  await screen.findByRole("button", { name: "Cost basis: Spent" });
  expect(router.state.location.search).toEqual({ basis: "spent" });

  fireEvent.click(screen.getByRole("button", { name: "Cost basis: Spent" }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: /^Total \(API prices\)/u }));
  await screen.findByRole("button", { name: "Cost basis: Total" });
  expect(router.state.location.search).toEqual({});
});

test("the time button names the range and holds live refresh, and compare only where read", async () => {
  renderAt("/latency", { timeUse: "range" });
  fireEvent.click(await screen.findByRole("button", { name: /^Time range: Last 7 days, live/u }));
  expect(await screen.findByText("Live refresh")).toBeDefined();
  expect(screen.queryByText("Compare")).toBeNull();
});

test("direct entry and navigation keep the rail and the page's name together", async () => {
  server.use(getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }));
  const nav = [
    { label: "Usage", to: "/usage" },
    { label: "Latency", to: "/latency" },
  ] as const;
  const root = createRootRoute({
    component: () => (
      <TooltipProvider>
        <Rail nav={nav} settingsPages={[]} isCollapsed={false} />
        <TopBar
          nav={nav}
          settingsPages={[]}
          timeUse="none"
          hasMoney={false}
          onOpenPalette={() => undefined}
        />
      </TooltipProvider>
    ),
  });
  const tree = root.addChildren(
    ["/", "/usage", "/latency"].map((path) => createRoute({ getParentRoute: () => root, path })),
  );
  const prerender = createRouter({
    routeTree: tree,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  await prerender.load();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const container = document.createElement("div");
  document.body.append(container);
  container.innerHTML = renderToString(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={prerender} />
    </QueryClientProvider>,
  );
  const bar = within(container).getByRole("banner");
  const pages = within(container).getByRole("navigation", { name: "Pages" });
  const currentPage = () => within(pages).getByRole("link", { current: "page" }).textContent;
  // The page's name reads the URL, so it renders only after hydration.
  expect(bar.textContent).not.toContain("Usage");
  const router = createRouter({
    routeTree: tree,
    history: createMemoryHistory({ initialEntries: ["/usage"] }),
  });
  await router.load();
  const hydrated = hydrateRoot(
    container,
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  try {
    await waitFor(() => {
      expect(bar.isConnected).toBe(true);
      expect(within(bar).getByText("Usage")).toBeDefined();
      expect(currentPage()).toBe("Usage");
    });
    await act(() => router.navigate({ to: "/latency" }));
    expect(within(bar).getByText("Latency")).toBeDefined();
    expect(within(bar).queryByText("Usage")).toBeNull();
    expect(currentPage()).toBe("Latency");
  } finally {
    act(() => hydrated.unmount());
    container.remove();
    queryClient.clear();
  }
});

test("Pages holds the only Settings link alongside System health", async () => {
  renderAt("/latency");
  const bar = await screen.findByRole("banner");
  expect(within(bar).queryByRole("button", { name: "Menu" })).toBeNull();
  expect(within(bar).getByRole("button", { name: "Notifications" })).toBeDefined();
  fireEvent.click(within(bar).getByRole("button", { name: "Pages" }));
  expect(await screen.findByRole("link", { name: "Settings" })).toBeDefined();
  expect(screen.getByRole("link", { name: "System health" })).toBeDefined();
});

test("the skip link is its own component, so the shell can put it before the rail", () => {
  renderAt("/monitors");
  expect(screen.queryByRole("link", { name: "Skip to content" })).toBeNull();

  render(<SkipLink />);
  expect(screen.getByRole("link", { name: "Skip to content" }).getAttribute("href")).toBe("#main");
});
