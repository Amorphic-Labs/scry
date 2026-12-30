import { getMetricUrl } from "@scry/api/endpoints/metrics/metrics";
import { getMetricMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import type { MetricResponse } from "@scry/api/model";
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { cleanup, fireEvent, screen, waitFor } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { stubHasShown } from "#/lib/has-shown-stub";
import { DAY_MS } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import { renderInRouter } from "#/test-router";
import { CacheWarmthPanel } from "./cache-warmth";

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
beforeEach(() => {
  stubHasShown({ hasShown: true });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.unstubAllGlobals();
});
afterAll(() => {
  server.close();
});

const NOW_MS = Date.parse("2026-11-11T12:00:00Z");
const TIME_WINDOW: TimeWindow = {
  range: { kind: "relative", durationMs: 7 * DAY_MS },
  compare: "off",
};
const AT = { nowMs: NOW_MS, timeZone: "UTC" };

/** One answer of `metric` with one value, its series each one point at the range's start. */
function answer(
  metric: string,
  value: MetricResponse["values"][number],
  {
    dimensions,
    series,
    isBucketed,
  }: {
    dimensions: string[];
    series: Array<{ dimensions: string[]; value: number }>;
    isBucketed: boolean;
  },
): MetricResponse {
  const start = new Date(NOW_MS - 7 * DAY_MS).toISOString();
  return {
    metric,
    from: start,
    to: new Date(NOW_MS).toISOString(),
    bucket: isBucketed ? { count: 7, unit: "day", time_zone: "UTC" } : null,
    dimensions,
    values: [value],
    series: series.map((one) => ({
      dimensions: one.dimensions,
      points: [{ start, samples: 1, values: [one.value] }],
    })),
    next_page_token: null,
  };
}

const COLD = answer(
  "usage.cache_misses_after_idle",
  { name: "misses", description: "", unit: "count", is_additive: true, empty_bucket: "zero" },
  { dimensions: [], series: [{ dimensions: [], value: 30 }], isBucketed: true },
);
// The calls over every call, as the figures' grouping answers them.
const CALLS = answer(
  "usage.calls",
  { name: "calls", description: "", unit: "count", is_additive: false, empty_bucket: "zero" },
  { dimensions: [], series: [{ dimensions: [], value: 120 }], isBucketed: true },
);
// `usage.cache_rebuild_cost` keeps its required billing kind, split over two kinds.
const REBUILD = answer(
  "usage.cache_rebuild_cost",
  {
    name: "cache_rebuild_cost",
    description: "",
    unit: "nano_usd",
    is_additive: true,
    empty_bucket: "zero",
  },
  {
    dimensions: ["billing_kind"],
    series: [
      { dimensions: ["included"], value: 3_000_000_000 },
      { dimensions: ["metered"], value: 120_500_000 },
    ],
    isBucketed: false,
  },
);

function serve({ rebuild }: { rebuild: MetricResponse | "missing" }) {
  server.use(
    http.get(
      `*${getMetricUrl("usage.cache_rebuild_cost", { from: "", to: "" }).split("?")[0]}`,
      () =>
        rebuild === "missing"
          ? HttpResponse.json(
              {
                type: "/problems/not-found",
                title: "Not found",
                status: 404,
                detail: "no metric has the id `usage.cache_rebuild_cost`",
              },
              { status: 404, headers: { "content-type": "application/problem+json" } },
            )
          : HttpResponse.json(rebuild),
    ),
    getMetricMockHandler(COLD),
  );
}

/** The panel as the page renders it, fed the calls over every call from the page's figures read. */
function Harness({ calls }: { calls: MetricResponse }) {
  const figures = useQuery({ queryKey: ["figures", calls], queryFn: () => calls });
  return (
    <CacheWarmthPanel
      timeWindow={TIME_WINDOW}
      at={AT}
      figures={figures}
      calls={figures.data}
      emptyMessage="No calls in the last 7 days"
      isPageStale={false}
    />
  );
}

/** The panel at `url`, whose search names the top bar's basis. */
async function renderPanel(url: string, calls: MetricResponse) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await renderInRouter(
    <QueryClientProvider client={queryClient}>
      <Harness calls={calls} />
    </QueryClientProvider>,
    url,
  );
}

test.each([
  { url: "/", line: "25% cold · rebuilds ≤ ≈Total at API prices, $3.12", cost: "≈$3.12" },
  { url: "/?basis=spent", line: "25% cold · rebuilds ≤ $0.12", cost: "$0.12" },
  { url: "/?basis=plan_value", line: "25% cold · rebuilds ≤ ≈Plan value, $3.00", cost: "≈$3.00" },
])(
  "at $url cache warmth counts cold calls against every call and shows the rebuilds' cost toward the top bar's basis",
  async ({ url, line, cost }) => {
    serve({ rebuild: REBUILD });
    await renderPanel(url, CALLS);
    // The line beside the title reads the share and the rebuilds' cost, its kind's name for screen
    // readers after the prefix; the counts wait in the info tip.
    await waitFor(() => {
      expect(document.body.textContent).toContain(line);
    });
    fireEvent.click(screen.getByRole("button", { name: "About cache warmth" }));
    const note = await screen.findByText(
      /^30 of 120 calls came after their session's prompt cache/u,
    );
    expect(note.textContent).toBe(
      `30 of 120 calls came after their session's prompt cache went cold, so their prompt was written again. The rebuild cost is an upper bound, from Claude Code only: ${cost}.`,
    );
  },
);

test("cold calls in the second hour count against the four-hour buckets still displayed after rotating a phone", async () => {
  const bucket = { count: 4, unit: "hour", time_zone: "UTC" } as const;
  const calls = {
    ...CALLS,
    bucket,
    series: [{ dimensions: [], points: [{ start: CALLS.from, samples: 40, values: [40] }] }],
  };
  const requests: Array<string | null> = [];
  server.use(
    getMetricMockHandler(({ params, request }): MetricResponse => {
      if (params.metricId === REBUILD.metric) return REBUILD;
      const interval = new URL(request.url).searchParams.get("bucket");
      requests.push(interval);
      const start =
        interval === "4h" ? COLD.from : new Date(Date.parse(COLD.from) + 3_600_000).toISOString();
      return {
        ...COLD,
        bucket: { ...bucket, count: interval === "4h" ? 4 : 1 },
        series: [{ dimensions: [], points: [{ start, samples: 2, values: [2] }] }],
      };
    }),
  );
  await renderPanel("/", calls);
  await waitFor(() => {
    expect(document.body.textContent).toContain("5% cold");
  });
  expect(requests).toEqual(["4h"]);
});

test("a server without the rebuild metric says it doesn't measure it, not that it failed", async () => {
  serve({ rebuild: "missing" });
  await renderPanel("/", CALLS);
  const warning = await screen.findByRole("button", {
    name: "This install doesn't measure the rebuild cost, so the line shows the cold share alone.",
  });
  expect(warning).toBeDefined();
  expect(document.body.textContent).toContain("25% cold");
});
