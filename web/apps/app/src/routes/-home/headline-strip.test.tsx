import { getListSessionsMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import { getUsageFiguresMockHandler } from "@scry/api/endpoints/usage-cost/usage-cost.msw";
import type { MetricResponse, MetricValue, UsageFigurePeriod } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { TooltipProvider } from "#/components/ui/tooltip";
import { isPhoneViewport } from "#/lib/breakpoints";
import { DEFAULT_WINDOW } from "#/lib/time-range";
import { freshFigures, usageFiguresOptions } from "#/routes/usage/-components/usage-queries";
import { renderInRouter } from "#/test-router";
import { HeadlineStrip } from "./headline-strip";
import { prefetchHomeZoned } from "./home-queries";

// happy-dom has no canvas, so the chart engine mounts charts that draw nothing.
vi.mock(import("#/components/charts/echarts-engine"));
vi.mocked(mountChart).mockReturnValue({
  setOption: () => undefined,
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
});

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

const FROM = "2026-11-03T00:00:00Z";
const HOUR_MS = 3_600_000;

/**
 * An answer of `metric` with `value` keeping `dimensions`, its series by their values: one point
 * over the range, or with `isBucketed` one per hour.
 */
function answer(
  metric: string,
  value: Omit<MetricValue, "description">,
  dimensions: readonly string[],
  series: ReadonlyArray<{ readonly values: readonly string[]; readonly points: readonly number[] }>,
  { isBucketed }: { isBucketed: boolean },
): MetricResponse {
  return {
    metric,
    from: FROM,
    to: "2026-11-10T00:00:00Z",
    bucket: isBucketed ? { count: 1, unit: "hour", time_zone: "UTC" } : null,
    dimensions: [...dimensions],
    values: [{ ...value, description: "" }],
    series: series.map(({ values, points }) => ({
      dimensions: [...values],
      points: points.map((point, index) => ({
        start: new Date(Date.parse(FROM) + index * HOUR_MS).toISOString(),
        samples: 1,
        values: [point],
      })),
    })),
    next_page_token: null,
  };
}

/** A figure of `metric` with nothing in its range, and no groupings. */
function emptyFigure(metric: string, value: Omit<MetricValue, "description">) {
  const empty = (isBucketed: boolean) => answer(metric, value, [], [], { isBucketed });
  const current: UsageFigurePeriod = {
    total: empty(false),
    buckets: empty(true),
    headline: empty(false),
    groupings: null,
  };
  return { metric, current, compared: null };
}

test("Home keeps the age of Usage's figures and leaves the comparison in Usage alone", async () => {
  const staleTime = 30_000;
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime } } });
  const now = Date.now();
  const isPhone = isPhoneViewport();
  const usage = usageFiguresOptions(DEFAULT_WINDOW, now, "UTC", { isPhone });
  const home = usageFiguresOptions({ ...DEFAULT_WINDOW, compare: "off" }, now, "UTC", { isPhone });
  const figure = emptyFigure("scry.tokens", {
    name: "tokens",
    unit: "tokens",
    is_additive: true,
    empty_bucket: "zero",
  });
  const paired = {
    status: 200 as const,
    headers: new Headers(),
    data: { table: "1", first_line_at: null, figures: [{ ...figure, compared: figure.current }] },
  };
  const updatedAt = now - 10_000;
  client.setQueryData(usage.queryKey, paired, { updatedAt });
  prefetchHomeZoned(client, DEFAULT_WINDOW, now, "UTC");
  expect(client.getQueryState(home.queryKey)?.dataUpdatedAt).toBe(updatedAt);
  expect(client.getQueryData(home.queryKey)?.data.figures).toEqual([figure]);
  expect(client.getQueryData(usage.queryKey)?.data.figures[0]?.compared).toEqual(figure.current);

  const otherZone = usageFiguresOptions(DEFAULT_WINDOW, now, "Asia/Tokyo", { isPhone });
  const otherBucket = usageFiguresOptions(DEFAULT_WINDOW, now, "UTC", { isPhone: !isPhone });
  expect(freshFigures(client, otherZone, now)).toBeUndefined();
  expect(freshFigures(client, otherBucket, now)).toBeUndefined();
  expect(freshFigures(client, usage, updatedAt + staleTime)).toBeUndefined();
  await client.invalidateQueries({ queryKey: usage.queryKey });
  expect(freshFigures(client, usage, now)).toBeUndefined();

  // Refreshing Usage invalidates inactive Home reads. Coming back should keep the new figures.
  await client.invalidateQueries({ queryKey: home.queryKey });
  const refreshed = { ...paired, data: { ...paired.data, first_line_at: FROM } };
  client.setQueryData(usage.queryKey, refreshed, { updatedAt: now - 5_000 });
  prefetchHomeZoned(client, DEFAULT_WINDOW, now, "UTC");
  expect(client.getQueryState(home.queryKey)?.isInvalidated).toBe(false);
  expect(client.getQueryState(home.queryKey)?.dataUpdatedAt).toBe(now - 5_000);
  expect(client.getQueryData(home.queryKey)?.data.first_line_at).toBe(FROM);

  // A subsequent refresh on Home itself wins over the still fresh comparison.
  const current = { ...paired, data: { ...paired.data, figures: [figure] } };
  client.setQueryData(home.queryKey, current, { updatedAt: now });
  prefetchHomeZoned(client, DEFAULT_WINDOW, now, "UTC");
  expect(client.getQueryData(home.queryKey)?.data.first_line_at).toBeNull();
  expect(client.getQueryState(home.queryKey)?.dataUpdatedAt).toBe(now);
});

// Each harness's cache hit rate is 50%, 10% and 50% by the hour, but the API's line over every
// call reads 20%, 80% and 20%: Home's trend peaks where the sum of the harnesses' rates dips.
test("Home counts cache reads only in Total tokens and uses the overall Cache hit trend", async () => {
  const share = {
    name: "cache_read_share",
    unit: "ratio",
    is_additive: false,
    empty_bucket: "gap",
  } as const;
  const byHarness = (isBucketed: boolean) =>
    answer(
      "usage.cache_read_share",
      share,
      ["model", "harness"],
      [
        {
          values: ["claude-opus-4-1", "claude-code"],
          points: isBucketed ? [0.5, 0.1, 0.5] : [0.4],
        },
        { values: ["claude-opus-4-1", "codex"], points: isBucketed ? [0.5, 0.1, 0.5] : [0.4] },
      ],
      { isBucketed },
    );
  const overall = (isBucketed: boolean) =>
    answer(
      "usage.cache_read_share",
      share,
      [],
      [{ values: [], points: isBucketed ? [0.2, 0.8, 0.2] : [0.4] }],
      { isBucketed },
    );
  const grouped = { total: byHarness(false), buckets: byHarness(true) };
  const money = { name: "cost_estimated", unit: "nano_usd", is_additive: true } as const;
  const tokens = (options: { isBucketed: boolean }) =>
    answer(
      "scry.tokens",
      { name: "tokens", unit: "tokens", is_additive: true, empty_bucket: "zero" },
      ["kind"],
      [
        { values: ["input_uncached"], points: [120] },
        { values: ["cache_read"], points: [700] },
        { values: ["cache_write_5m"], points: [20] },
        { values: ["cache_write_1h"], points: [30] },
        { values: ["output"], points: [50] },
      ],
      options,
    );
  server.use(
    getUsageFiguresMockHandler({
      figures: [
        emptyFigure("usage.cost_estimated", { ...money, empty_bucket: "zero" }),
        {
          metric: "scry.tokens",
          current: {
            total: tokens({ isBucketed: false }),
            buckets: tokens({ isBucketed: true }),
            headline: tokens({ isBucketed: false }),
            groupings: null,
          },
          compared: null,
        },
        {
          metric: "usage.cache_read_share",
          current: {
            total: byHarness(false),
            buckets: byHarness(true),
            headline: overall(false),
            groupings: { overall: overall(true), harness: grouped, model: grouped },
          },
          compared: null,
        },
      ],
      table: "1",
      first_line_at: null,
    }),
    getListSessionsMockHandler({
      items: [],
      next_page_token: null,
      session_count: 0,
      facets: { harness: [], status: [], model: [], cwd: [], project: [] },
      as_of: new Date().toISOString(),
    }),
  );
  await renderInRouter(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <TooltipProvider>
        <HeadlineStrip
          metric="spend"
          timeWindow={DEFAULT_WINDOW}
          nowMs={Date.now()}
          timeZone="UTC"
        />
      </TooltipProvider>
    </QueryClientProvider>,
    "/",
  );

  // The spark's y runs down from its top.
  const trend = await screen.findByRole("button", { name: "Cache hit trend" });
  expect(
    screen.getByText("Total tokens").closest('[data-slot="metric-tile"]')?.textContent,
  ).toContain("920");
  expect(
    screen.getByText("New tokens").closest('[data-slot="metric-tile"]')?.textContent,
  ).toContain("220");
  // What was paid stands beside the API-price total, at the same size, and is not repeated below.
  expect(
    screen.getAllByText("Spent").map((label) => label.closest('[data-slot="metric-tile"]')),
  ).toEqual([expect.anything()]);
  await waitFor(() => {
    const points = trend.querySelector("polyline")?.getAttribute("points") ?? "";
    const levels = points.split(" ").map((point) => Number(point.split(",")[1]));
    expect(levels).toHaveLength(3);
    expect(levels[1]).toBeLessThan(levels[0] ?? 0);
  });
});

test("Home's session count is the count of the list it links to, not of subagents too", async () => {
  const count = { unit: "count", is_additive: false, empty_bucket: "zero" } as const;
  const share = { name: "cache_read_share", unit: "ratio", is_additive: false } as const;
  const money = { name: "cost_estimated", unit: "nano_usd", is_additive: true } as const;
  const tokens = { name: "tokens", unit: "tokens", is_additive: true } as const;
  const hit = emptyFigure("usage.cache_read_share", { ...share, empty_bucket: "gap" });
  const { total, buckets } = hit.current;
  const sessions = emptyFigure("usage.sessions", { ...count, name: "sessions" });
  server.use(
    getUsageFiguresMockHandler({
      figures: [
        emptyFigure("usage.cost_estimated", { ...money, empty_bucket: "zero" }),
        emptyFigure("scry.tokens", { ...tokens, empty_bucket: "zero" }),
        {
          ...hit,
          current: {
            ...hit.current,
            groupings: { overall: buckets, harness: { total, buckets }, model: { total, buckets } },
          },
        },
        {
          ...sessions,
          current: {
            ...sessions.current,
            headline: answer(
              "usage.sessions",
              { ...count, name: "sessions" },
              [],
              [{ values: [], points: [896] }],
              { isBucketed: false },
            ),
          },
        },
      ],
      table: "1",
      first_line_at: null,
    }),
    getListSessionsMockHandler({
      items: [],
      next_page_token: null,
      session_count: 335,
      facets: { harness: [], status: [], model: [], cwd: [], project: [] },
      as_of: new Date().toISOString(),
    }),
  );
  await renderInRouter(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <TooltipProvider>
        <HeadlineStrip
          metric="spend"
          timeWindow={DEFAULT_WINDOW}
          nowMs={Date.now()}
          timeZone="UTC"
        />
      </TooltipProvider>
    </QueryClientProvider>,
    "/",
  );

  // The figures land first, so a count taken from them would show by now.
  await screen.findByRole("button", { name: "About cache hit" });
  const link = await screen.findByRole("link", { name: "335 sessions · 0 running now" });
  expect(link.getAttribute("href")).toBe("/sessions");
});

// The range spent $10 on the API and used $100 of plan value; billing unknown is $5. Its first
// hour holds 40% of each.
test.each([
  { url: "/", label: "Total", value: "≈$115.00", hour: "≈$46.00" },
  { url: "/?basis=spent", label: "Spent", value: "$10.00", hour: "$4.00" },
  { url: "/?basis=plan_value", label: "Plan value", value: "≈$100.00", hour: "≈$40.00" },
])("at $url Home's money and its trend read the basis", async ({ url, label, value, hour }) => {
  const money = { name: "cost_estimated", unit: "nano_usd", is_additive: true } as const;
  const spend = (isBucketed: boolean) =>
    answer(
      "usage.cost_estimated",
      { ...money, empty_bucket: "zero" },
      ["billing_kind"],
      [
        { values: ["metered"], points: isBucketed ? [4e9, 6e9] : [10e9] },
        { values: ["included"], points: isBucketed ? [40e9, 60e9] : [100e9] },
        { values: ["unknown"], points: isBucketed ? [2e9, 3e9] : [5e9] },
      ],
      { isBucketed },
    );
  const tokens = { name: "tokens", unit: "tokens", is_additive: true } as const;
  const share = { name: "cache_read_share", unit: "ratio", is_additive: false } as const;
  const noShare = (isBucketed: boolean) =>
    answer("usage.cache_read_share", { ...share, empty_bucket: "gap" }, [], [], { isBucketed });
  const noShares = { total: noShare(false), buckets: noShare(true) };
  server.use(
    getUsageFiguresMockHandler({
      figures: [
        {
          metric: "usage.cost_estimated",
          current: {
            total: spend(false),
            buckets: spend(true),
            headline: spend(false),
            groupings: null,
          },
          compared: null,
        },
        emptyFigure("scry.tokens", { ...tokens, empty_bucket: "zero" }),
        {
          ...emptyFigure("usage.cache_read_share", { ...share, empty_bucket: "gap" }),
          // The strip draws Cache hit from its line over every call, empty here.
          current: {
            ...emptyFigure("usage.cache_read_share", { ...share, empty_bucket: "gap" }).current,
            groupings: { overall: noShare(true), harness: noShares, model: noShares },
          },
        },
      ],
      table: "1",
      first_line_at: null,
    }),
    getListSessionsMockHandler({
      items: [],
      next_page_token: null,
      session_count: 0,
      facets: { harness: [], status: [], model: [], cwd: [], project: [] },
      as_of: new Date().toISOString(),
    }),
  );
  await renderInRouter(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <TooltipProvider>
        <HeadlineStrip
          metric="spend"
          timeWindow={DEFAULT_WINDOW}
          nowMs={Date.now()}
          timeZone="UTC"
        />
      </TooltipProvider>
    </QueryClientProvider>,
    url,
  );

  // The first tile is the money's, named for the basis, its info button after the name.
  await waitFor(() => {
    const tile = document.querySelector("[data-slot=metric-tile]");
    expect(tile?.querySelector("[data-slot=metric-label]")?.textContent).toMatch(
      new RegExp(`^${label}`, "u"),
    );
    expect(tile?.querySelector("[data-slot=metric-value]")?.textContent).toContain(value);
  });
  expect(screen.getByRole("button", { name: `About ${label}` })).toBeDefined();

  // The trend's chart reads its money as the tile does, in its "View data" table as on hover.
  fireEvent.click(screen.getByRole("button", { name: `${label} trend` }));
  const popover = await screen.findByRole("dialog");
  const details = within(popover).getByText("View data", { exact: true }).closest("details");
  if (details === null) throw new Error("missing data disclosure");
  details.open = true;
  fireEvent(details, new Event("toggle"));
  const table = await within(popover).findByRole("table");
  expect(within(table).getByText(hour)).toBeDefined();
});
