import { getMetricQueryKey, getMetricQueryOptions } from "@scry/api/endpoints/metrics/metrics";
import { getMetricMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import type { MetricParams, MetricResponse } from "@scry/api/model";
import { QueryClient, noop } from "@tanstack/react-query";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { metricPagesQueryOptions } from "./metric-pages";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  server.resetHandlers();
  vi.restoreAllMocks();
});
afterAll(() => {
  server.close();
});

/** A page of `scry.tokens` holding one series per model, and the next page's token. */
function tokensPage(models: readonly string[], nextPageToken: string | null): MetricResponse {
  return {
    table: "9007199254740993",
    bucket: null,
    dimensions: ["model"],
    from: "2026-11-02T00:00:00Z",
    metric: "scry.tokens",
    next_page_token: nextPageToken,
    series: models.map((model) => ({
      dimensions: [model],
      points: [{ start: "2026-11-02T00:00:00Z", samples: 1, values: [1] }],
    })),
    to: "2026-11-03T00:00:00Z",
    values: [
      {
        is_additive: true,
        empty_bucket: "zero",
        description: "Tokens.",
        name: "tokens",
        unit: "tokens",
      },
    ],
  };
}

/** The `scry.tokens` query the tests read, its pages two series long. */
const PARAMS: MetricParams = {
  from: "2026-11-02T00:00:00Z",
  to: "2026-11-03T00:00:00Z",
  group_by: ["model", "kind"],
  limit: 2,
};

test("reads every page and answers their series in order", async () => {
  // Three pages, chained by their tokens. As the API refuses a token beside another query, the
  // fake answers a page only to a request that repeats the query's `group_by` and `limit`, and
  // answers no series to any other.
  const pages = new Map([
    [null, tokensPage(["m-a", "m-b"], "token-2")],
    ["token-2", tokensPage(["m-c", "m-d"], "token-3")],
    ["token-3", tokensPage(["m-e"], null)],
  ]);
  server.use(
    getMetricMockHandler(({ request }) => {
      const query = new URL(request.url).searchParams;
      const groupBy = query.getAll("group_by");
      const isTheQuery =
        groupBy.length === 2 &&
        groupBy[0] === "model" &&
        groupBy[1] === "kind" &&
        query.get("limit") === "2" &&
        query.get("table") === (query.has("page_token") ? "9007199254740993" : null);
      const page = isTheQuery ? pages.get(query.get("page_token")) : undefined;
      return page ?? tokensPage([], null);
    }),
  );

  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const answer = await queryClient.query(metricPagesQueryOptions("scry.tokens", PARAMS));

  expect(answer.data.series.map((series) => series.dimensions[0])).toEqual([
    "m-a",
    "m-b",
    "m-c",
    "m-d",
    "m-e",
  ]);
  expect(answer.data.next_page_token).toBeNull();
  expect(answer.data.table).toBe("9007199254740993");
});

test("fails the read when a later page fails", async () => {
  const [path] = getMetricQueryKey("scry.tokens");
  server.use(
    http.get(`*${path}`, ({ request }) =>
      new URL(request.url).searchParams.has("page_token")
        ? new HttpResponse(null, { status: 503 })
        : HttpResponse.json(tokensPage(["m-a"], "token-2")),
    ),
  );
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await expect(
    queryClient.query(metricPagesQueryOptions("scry.tokens", PARAMS)),
  ).rejects.toMatchObject({ status: 503 });
});

test("fails a page whose response never arrives once its timeout passes", async () => {
  // The fake timeout fires on demand, so the test needn't wait out the real one.
  const timeout = new AbortController();
  const timeoutsMs: number[] = [];
  vi.spyOn(AbortSignal, "timeout").mockImplementation((ms) => {
    timeoutsMs.push(ms);
    return timeout.signal;
  });
  const [path] = getMetricQueryKey("scry.tokens");
  let requestCount = 0;
  server.use(
    http.get(`*${path}`, () => {
      requestCount += 1;
      return new Promise<never>(noop);
    }),
  );

  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const read = queryClient.query(metricPagesQueryOptions("scry.tokens", PARAMS));
  await vi.waitFor(() => {
    expect(requestCount).toBe(1);
  });
  timeout.abort(new DOMException("the page timed out", "TimeoutError"));

  await expect(read).rejects.toMatchObject({ name: "TimeoutError" });
  // Above the readers' 60 s ClickHouse limit, so the timeout never ends a read the server still runs.
  expect(timeoutsMs[0]).toBeGreaterThan(60_000);
});

test("keeps a whole answer apart from the generated one-page read of the same query", () => {
  expect(metricPagesQueryOptions("scry.tokens", PARAMS).queryKey).not.toEqual(
    getMetricQueryOptions("scry.tokens", PARAMS).queryKey,
  );
});
