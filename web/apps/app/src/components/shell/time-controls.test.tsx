import { getListMetricsMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import { getMetricQueryKey } from "@scry/api/endpoints/metrics/metrics";
import type { MetricResponse } from "@scry/api/model";
import { QueryClient, QueryClientProvider, noop, useQuery } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { TooltipProvider } from "#/components/ui/tooltip";
import { metricPagesQueryOptions } from "#/lib/metric-pages";
import { timeSearchSchema, useTimeWindow, windowQueryOptions } from "#/lib/time-range";
import type { TimeUse } from "#/lib/time-range";
import { TimeControls } from "./time-controls";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.useRealTimers();
});
afterAll(() => {
  server.close();
});

function renderControls(
  path = "/",
  {
    use = "compare",
    page = null,
    timeZones = ["UTC"],
    isSlowPage = false,
  }: { use?: TimeUse; page?: ReactNode; timeZones?: string[]; isSlowPage?: boolean } = {},
) {
  server.use(getListMetricsMockHandler({ metrics: [], time_zones: timeZones }));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const router = createRouter({
    routeTree: createRootRoute({
      validateSearch: timeSearchSchema,
      staticData: isSlowPage ? { isSlowPage: true } : {},
      component: () => (
        <TooltipProvider>
          <TimeControls use={use} />
          {page}
        </TooltipProvider>
      ),
    }),
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return { router, queryClient };
}

// The fake API: `answerCall` settles each call by its number, from 1, with the spend or a failure;
// `fetchedEndsMs` holds the window end each call asked for, and `requestSignals` each request's signal.
let answerCall: (call: number) => Promise<number> = () => Promise.resolve(42);
let fetchedEndsMs: number[] = [];
let requestSignals: AbortSignal[] = [];

function serveSpend() {
  fetchedEndsMs = [];
  requestSignals = [];
  server.use(
    http.get("*/api/v0/metrics/spend", ({ request }) => {
      fetchedEndsMs.push(Date.parse(new URL(request.url).searchParams.get("to") ?? ""));
      requestSignals.push(request.signal);
      return answerCall(fetchedEndsMs.length).then(
        (spend) => HttpResponse.json(spendResponse(spend)),
        () => new HttpResponse(null, { status: 503 }),
      );
    }),
  );
}

function spendResponse(spend: number): MetricResponse {
  return {
    bucket: null,
    dimensions: [],
    from: "2026-11-02T12:04:00Z",
    metric: "spend",
    next_page_token: null,
    series: [
      { dimensions: [], points: [{ start: "2026-11-02T12:04:00Z", samples: 1, values: [spend] }] },
    ],
    to: "2026-11-03T12:04:00Z",
    values: [
      {
        is_additive: true,
        empty_bucket: "zero",
        description: "Spend.",
        name: "spend",
        unit: "nano_usd",
      },
    ],
  };
}

/** A panel that reads a metric over the window, as a feature page does. */
function SpendPanel() {
  const timeWindow = useTimeWindow();
  // A relative range's bucket is the same at any instant, so the panel needs no clock.
  const spend = useQuery(
    windowQueryOptions(timeWindow, LOADED_MS, (span) => metricPagesQueryOptions("spend", span)),
  );
  const value = spend.data?.data.series[0]?.points[0]?.values[0];
  return <p>{value === undefined || value === null ? "No spend" : `Spend ${value}`}</p>;
}

/** A query that doesn't depend on the window, which keeps loading. */
function HarnessCount() {
  useQuery({ queryKey: ["harnesses"], queryFn: () => Promise.resolve(3) });
  return null;
}

// The fetches `CountPanel`'s query has made, which a test resets.
let countFetches = 0;

/** A query that answers at once, counting its fetches in `countFetches`. */
function CountPanel() {
  useQuery({
    queryKey: ["count"],
    queryFn: () => {
      countFetches += 1;
      return Promise.resolve(countFetches);
    },
  });
  return null;
}

/** Answers the first call and fails every later one. */
function failAfterFirst(call: number): Promise<number> {
  return call === 1 ? Promise.resolve(42) : Promise.reject(new Error("cannot reach the API"));
}

const LOADED_MS = new Date(2026, 10, 3, 12, 4).getTime();

/**
 * Renders the page at 12:04 with the window's first fetch loaded, then moves the clock a minute;
 * `timers` names the timers faked beside the clock.
 */
async function renderLoadedPage(
  page: ReactNode,
  { timers = [] }: { timers?: Array<"setInterval" | "clearInterval"> } = {},
) {
  vi.useFakeTimers({ toFake: ["Date", ...timers] });
  vi.setSystemTime(LOADED_MS);
  serveSpend();
  const { queryClient } = renderControls("/?range=24h", { page });
  await screen.findByText("Spend 42");
  await openTimeMenu();
  vi.setSystemTime(LOADED_MS + 60_000);
  return queryClient;
}

/** Opens the time button's popover, which holds the comparison and live refresh. */
async function openTimeMenu() {
  fireEvent.click(await screen.findByRole("button", { name: /^Time range/u }));
}

function refreshButton(): HTMLElement {
  return screen.getByRole("button", { name: "Refresh" });
}

/** The freshness line's visible text, without the menu's spoken interval. */
function freshness(): string | null | undefined {
  return document.querySelector("[data-slot=freshness]")?.textContent;
}

async function expectStaleSince1204() {
  await waitFor(() => {
    expect(freshness()).toBe("Stale, 12:04");
  });
  expect(screen.getByText("Spend 42")).toBeDefined();
}

test("picking a preset writes the range to the URL", async () => {
  const { router } = renderControls();

  fireEvent.click(await screen.findByRole("button", { name: /Last 7 days/ }));
  fireEvent.click(await screen.findByRole("button", { name: "24h" }));

  await screen.findByRole("button", { name: /Last 24 hours/ });
  expect(router.state.location.search).toEqual({ range: "24h" });
});

test("choosing a comparison writes it to the URL", async () => {
  const { router } = renderControls();

  await openTimeMenu();
  fireEvent.click(await screen.findByRole("button", { name: /vs previous/ }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Same period last week" }));

  await screen.findByRole("button", { name: /vs last week/ });
  expect(router.state.location.search).toEqual({ compare: "week" });
});

test("choosing no comparison writes it to the URL", async () => {
  const { router } = renderControls("/?range=24h&compare=week");

  await openTimeMenu();
  fireEvent.click(await screen.findByRole("button", { name: /vs last week/ }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "No comparison" }));

  await screen.findByRole("button", { name: /^Compare/ });
  expect(router.state.location.search).toEqual({ range: "24h", compare: "off" });
});

/** Runs `body` with the browser in `zone`, as the reader's machine sets it. */
async function inBrowserZone(zone: string, body: () => Promise<void>) {
  const runnerZone = process.env["TZ"];
  process.env["TZ"] = zone;
  try {
    await body();
  } finally {
    if (runnerZone === undefined) {
      delete process.env["TZ"];
    } else {
      process.env["TZ"] = runnerZone;
    }
  }
}

test("the picker offers the install's zones from the browser's, and writes a pick to the URL", async () => {
  await inBrowserZone("America/Los_Angeles", async () => {
    const { router } = renderControls("/", { timeZones: ["UTC", "America/Los_Angeles"] });

    fireEvent.click(await screen.findByRole("button", { name: /Last 7 days/ }));
    await screen.findByRole("button", { name: "America/Los_Angeles", pressed: true });
    fireEvent.click(screen.getByRole("button", { name: "UTC", pressed: false }));

    await screen.findByRole("button", { name: "UTC", pressed: true });
    expect(router.state.location.search).toEqual({ zone: "UTC" });

    // Picking the default again leaves the URL.
    fireEvent.click(screen.getByRole("button", { name: "America/Los_Angeles", pressed: false }));
    await screen.findByRole("button", { name: "America/Los_Angeles", pressed: true });
    expect(router.state.location.search).toEqual({});
  });
});

test("the picker starts on the install's first zone when the browser's isn't listed", async () => {
  await inBrowserZone("Europe/Berlin", async () => {
    renderControls("/?zone=Asia%2FKathmandu", { timeZones: ["UTC", "America/Los_Angeles"] });

    fireEvent.click(await screen.findByRole("button", { name: /Last 7 days/ }));

    await screen.findByRole("button", { name: "UTC", pressed: true });
    expect(screen.queryByRole("button", { name: "Europe/Berlin" })).toBeNull();
  });
});

test("the range picker opens with the focus on the selected preset", async () => {
  renderControls();

  fireEvent.click(await screen.findByRole("button", { name: /Last 7 days/ }));

  const selected = await screen.findByRole("button", { name: "7d", pressed: true });
  await waitFor(() => {
    expect(document.activeElement).toBe(selected);
  });
});

test("a refresh fetches a range up to now up to the moment it runs, on the same key", async () => {
  answerCall = () => Promise.resolve(42);
  const queryClient = await renderLoadedPage(<SpendPanel />);

  fireEvent.click(refreshButton());

  await waitFor(() => {
    expect(fetchedEndsMs).toEqual([LOADED_MS, LOADED_MS + 60_000]);
  });
  expect(screen.getByText("Spend 42")).toBeDefined();
  const [path] = getMetricQueryKey("spend");
  expect(
    queryClient
      .getQueryCache()
      .findAll({ queryKey: [path] })
      .map((query) => query.queryKey),
  ).toEqual([[path, { range: "24h", period: "current", bucket: "1h" }, "pages"]]);
});

test("cancelling a refresh aborts its request", async () => {
  answerCall = (call) => (call === 1 ? Promise.resolve(42) : new Promise(noop));
  const queryClient = await renderLoadedPage(<SpendPanel />);

  fireEvent.click(refreshButton());
  await waitFor(() => {
    expect(requestSignals).toHaveLength(2);
  });
  expect(refreshButton().getAttribute("aria-busy")).toBe("true");
  await queryClient.cancelQueries();
  await waitFor(() => {
    expect(refreshButton().hasAttribute("aria-busy")).toBe(false);
  });

  expect(requestSignals.map((signal) => signal.aborted)).toEqual([false, true]);
});

test("an auto-refresh leaves a query still fetching to finish", async () => {
  answerCall = (call) => (call === 1 ? Promise.resolve(42) : new Promise(noop));
  await renderLoadedPage(<SpendPanel />, { timers: ["setInterval", "clearInterval"] });

  act(() => {
    vi.advanceTimersByTime(30_000);
  });
  await waitFor(() => {
    expect(requestSignals).toHaveLength(2);
  });
  act(() => {
    vi.advanceTimersByTime(30_000);
  });

  expect(requestSignals.map((signal) => signal.aborted)).toEqual([false, false]);
});

test("an auto-refresh skips its tick while the last tick's reads are in flight, then resumes", async () => {
  // The spend's second fetch answers only when the test settles it; the count's answer at once.
  let settleSpend: (spend: number) => void = noop;
  answerCall = (call) =>
    call === 2
      ? new Promise((resolve) => {
          settleSpend = resolve;
        })
      : Promise.resolve(42);
  countFetches = 0;
  await renderLoadedPage(
    <>
      <SpendPanel />
      <CountPanel />
    </>,
    { timers: ["setInterval", "clearInterval"] },
  );
  await waitFor(() => {
    expect(countFetches).toBe(1);
  });

  act(() => {
    vi.advanceTimersByTime(30_000);
  });
  await waitFor(() => {
    expect(countFetches).toBe(2);
  });
  act(() => {
    vi.advanceTimersByTime(30_000);
  });

  // The spend's refetch from the first tick is still in flight, so the second tick refetches
  // nothing.
  expect(countFetches).toBe(2);
  expect(requestSignals).toHaveLength(2);

  // Once it answers, the next tick refetches both.
  act(() => {
    settleSpend(43);
  });
  await screen.findByText("Spend 43");
  act(() => {
    vi.advanceTimersByTime(30_000);
  });
  await waitFor(() => {
    expect(countFetches).toBe(3);
  });
  expect(requestSignals).toHaveLength(3);
});

test("a failed refresh of a range up to now reads stale and keeps the last values", async () => {
  answerCall = failAfterFirst;
  await renderLoadedPage(<SpendPanel />);

  fireEvent.click(refreshButton());

  await expectStaleSince1204();
});

test("a failed refresh reads stale though the page's queries that don't use the window load", async () => {
  answerCall = failAfterFirst;
  await renderLoadedPage(
    <>
      <SpendPanel />
      <HarnessCount />
    </>,
  );

  fireEvent.click(refreshButton());

  await expectStaleSince1204();
});

test("refreshes that overlap and fail read stale and keep the last values", async () => {
  const failures: Array<() => void> = [];
  answerCall = (call) =>
    call === 1
      ? Promise.resolve(42)
      : new Promise((_resolve, reject) => {
          failures.push(() => {
            reject(new Error("cannot reach the API"));
          });
        });
  await renderLoadedPage(<SpendPanel />);

  fireEvent.click(refreshButton());
  vi.setSystemTime(LOADED_MS + 120_000);
  fireEvent.click(refreshButton());
  await waitFor(() => {
    expect(failures).toHaveLength(2);
  });
  for (const fail of failures) fail();

  await expectStaleSince1204();
});

test("a failed auto-refresh reads stale, and a refresh that loads reads live again", async () => {
  answerCall = (call) => (call === 2 ? Promise.reject(new Error("down")) : Promise.resolve(42));
  await renderLoadedPage(<SpendPanel />, { timers: ["setInterval", "clearInterval"] });

  act(() => {
    vi.advanceTimersByTime(30_000);
  });
  vi.useRealTimers();
  await expectStaleSince1204();

  fireEvent.click(refreshButton());

  await waitFor(() => {
    expect(freshness()).toContain("Live");
  });
});

test("a query another page left failed doesn't make this page stale", async () => {
  answerCall = () => Promise.resolve(42);
  serveSpend();
  const { queryClient } = renderControls("/?range=24h", { page: <SpendPanel /> });
  queryClient.setQueryData(["elsewhere"], 1);
  await queryClient
    .query({ queryKey: ["elsewhere"], queryFn: () => Promise.reject(new Error("down")) })
    .catch(noop);
  await screen.findByText("Spend 42");
  await openTimeMenu();

  expect(freshness()).toContain("Live");
});

test("auto-refresh skips a page that uses no time range, and a tab in the background", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  const unused = renderControls("/", { use: "none", page: <p>The page</p> });
  await screen.findByText("The page");
  // A page that reads no range shows no time button.
  expect(screen.queryByRole("button", { name: /^Time range/u })).toBeNull();
  const invalidate = vi.spyOn(unused.queryClient, "invalidateQueries");
  act(() => {
    vi.advanceTimersByTime(60_000);
  });
  expect(invalidate).not.toHaveBeenCalled();
  cleanup();

  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
  const background = renderControls("/");
  await screen.findByRole("button", { name: /^Time range/u });
  const refresh = vi.spyOn(background.queryClient, "invalidateQueries");
  act(() => {
    vi.advanceTimersByTime(60_000);
  });
  expect(refresh).not.toHaveBeenCalled();

  hidden.mockReturnValue(false);
  act(() => {
    vi.advanceTimersByTime(30_000);
  });
  expect(refresh).toHaveBeenCalledOnce();
  hidden.mockRestore();
});

test("on a page whose reads are slow together, auto-refresh refetches a read only every five minutes", async () => {
  vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
  countFetches = 0;
  renderControls("/", { page: <CountPanel />, isSlowPage: true });
  await waitFor(() => {
    expect(countFetches).toBe(1);
  });

  act(() => {
    vi.advanceTimersByTime(30_000);
  });
  expect(countFetches).toBe(1);

  act(() => {
    vi.advanceTimersByTime(5 * 60_000);
  });
  await waitFor(() => {
    expect(countFetches).toBe(2);
  });
});

/** Types `text` in the picker's custom range field and applies it. */
async function applyTyped(text: string) {
  fireEvent.change(await screen.findByLabelText("Custom range"), { target: { value: text } });
  fireEvent.click(screen.getByRole("button", { name: "Apply" }));
}

test("a typed duration writes its canonical range to the URL and closes the picker", async () => {
  const { router } = renderControls();

  fireEvent.click(await screen.findByRole("button", { name: /Last 7 days/ }));
  await applyTyped("last 90 minutes");

  await screen.findByRole("button", { name: /Last 90 minutes/ });
  expect(router.state.location.search).toEqual({ range: "90m" });
  expect(screen.queryByLabelText("Custom range")).toBeNull();
});

test("typed dates are read in the picked zone and write their two ends in UTC", async () => {
  await inBrowserZone("America/Los_Angeles", async () => {
    const { router } = renderControls("/", { timeZones: ["UTC", "America/Los_Angeles"] });

    fireEvent.click(await screen.findByRole("button", { name: /Last 7 days/ }));
    await applyTyped("2026-10-26 22:00 to 2026-10-27 01:30");

    await waitFor(() => {
      expect(router.state.location.search).toEqual({
        range: "2026-10-27T05:00:00Z/2026-10-27T08:30:00Z",
      });
    });
  });
});

test("a typed start up to now writes its start and now", async () => {
  const { router } = renderControls();

  fireEvent.click(await screen.findByRole("button", { name: /Last 7 days/ }));
  await applyTyped("2026-10-26 22:00 to now");

  await waitFor(() => {
    expect(router.state.location.search).toEqual({ range: "2026-10-26T22:00:00Z/now" });
  });
});

test("typed text that names no range shows why, keeps the URL and the picker open, and clears when edited", async () => {
  const { router } = renderControls("/?range=24h");

  fireEvent.click(await screen.findByRole("button", { name: /Last 24 hours/ }));
  await applyTyped("2026-10-27 to 2026-10-26");

  await screen.findByText(/^Type a duration such as/);
  expect(screen.getByLabelText("Custom range").getAttribute("aria-invalid")).toBe("true");
  expect(router.state.location.search).toEqual({ range: "24h" });

  fireEvent.change(screen.getByLabelText("Custom range"), { target: { value: "6h" } });
  expect(screen.queryByText(/^Type a duration such as/)).toBeNull();
});

test("a link restores its range, comparison and zone in the controls", async () => {
  renderControls("/?range=6h&compare=week&zone=UTC", { timeZones: ["UTC", "Europe/Berlin"] });

  fireEvent.click(await screen.findByRole("button", { name: /Last 6 hours/ }));

  await screen.findByRole("button", { name: "6h", pressed: true });
  expect(screen.getByRole("button", { name: "UTC", pressed: true })).toBeDefined();
  expect(screen.getByRole("button", { name: /vs last week/ })).toBeDefined();
});

test("going back in history restores the previous range, comparison and zone", async () => {
  const { router } = renderControls("/?range=24h", { timeZones: ["UTC", "Europe/Berlin"] });

  fireEvent.click(await screen.findByRole("button", { name: /Last 24 hours/ }));
  fireEvent.click(await screen.findByRole("button", { name: "6h" }));
  await screen.findByRole("button", { name: /Last 6 hours/ });
  await openTimeMenu();
  fireEvent.click(await screen.findByRole("button", { name: /vs previous/ }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "No comparison" }));
  await screen.findByRole("button", { name: /^Compare/ });
  expect(router.state.location.search).toEqual({ range: "6h", compare: "off" });

  act(() => {
    router.history.back();
  });
  await waitFor(() => {
    expect(router.state.location.search).toEqual({ range: "6h" });
  });
  act(() => {
    router.history.back();
  });
  await screen.findByRole("button", { name: /Last 24 hours/ });
  expect(router.state.location.search).toEqual({ range: "24h" });
});
