import { getMetricMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import type { MetricResponse } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { act, cleanup, render, screen } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { stubHasShown } from "#/lib/has-shown-stub";
import { DAY_MS, DEFAULT_WINDOW } from "#/lib/time-range";
import { LatencyBlock } from "./latency-block";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

/** Whether a metric request reads the compared period, which ends a week before the range. */
function isPreviousPeriod(search: URLSearchParams): boolean {
  return Date.parse(search.get("to") ?? "") < Date.now() - DAY_MS;
}

/** An answer of `metricId` with no series, over the request's span. */
function emptyAnswer(metricId: string, search: URLSearchParams): MetricResponse {
  return {
    metric: metricId,
    from: search.get("from") ?? "",
    to: search.get("to") ?? "",
    bucket: null,
    dimensions: search.getAll("group_by"),
    values: [],
    series: [],
    next_page_token: null,
  };
}

test("a failed read of the compared period shows the block's error and its retry", async () => {
  server.use(
    http.get("*/api/v0/metrics/:metricId", ({ request }) =>
      isPreviousPeriod(new URL(request.url).searchParams)
        ? HttpResponse.json(
            { type: "about:blank", title: "Internal Server Error", status: 500 },
            { status: 500, headers: { "content-type": "application/problem+json" } },
          )
        : undefined,
    ),
    getMetricMockHandler(({ params, request }) =>
      emptyAnswer(params.metricId, new URL(request.url).searchParams),
    ),
  );
  const rootRoute = createRootRoute({
    component: () => <LatencyBlock timeWindow={DEFAULT_WINDOW} nowMs={Date.now()} timeZone="UTC" />,
  });
  const router = createRouter({
    routeTree: rootRoute,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  const { show } = stubHasShown({ hasShown: false });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );

  await screen.findByText("Loading Latency");
  expect(client.isFetching()).toBe(0);
  act(show);
  expect(await screen.findByRole("button", { name: "Retry" })).toBeTruthy();
});
