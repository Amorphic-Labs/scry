import {
  getListChangesMockHandler,
  getListRunsMockHandler,
} from "@scry/api/endpoints/monitors/monitors.msw";
import { QueryClient } from "@tanstack/react-query";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { overviewChangesOptions, overviewRunsOptions } from "./overview-queries";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

/** The next page's token: `older` from the first page, none from the second. */
function nextPageToken(request: Request): string | null {
  return new URL(request.url).searchParams.has("page_token") ? null : "older";
}

test("a monitor's run list polls while it holds its newest page, and stops once Load more grows it", async () => {
  server.use(
    getListRunsMockHandler(({ request }) => ({
      runs: [],
      next_page_token: nextPageToken(request),
      next_run_at: null,
    })),
  );
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const options = overviewRunsOptions("monitor-1");
  const { refetchInterval } = options;
  if (typeof refetchInterval !== "function") throw new Error("the runs poll at a fixed interval");

  await queryClient.infiniteQuery({ ...options, pages: 1 });
  const query = queryClient.getQueryCache().build(queryClient, options);
  expect(refetchInterval(query)).toBe(30_000);

  await queryClient.infiniteQuery({ ...options, pages: 2, staleTime: 0 });
  expect(refetchInterval(query)).toBe(false);
});

test("a monitor's change list polls while it holds its newest page, and stops once Load more grows it", async () => {
  server.use(
    getListChangesMockHandler(({ request }) => ({
      changes: [],
      next_page_token: nextPageToken(request),
    })),
  );
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const options = overviewChangesOptions("monitor-1");
  const { refetchInterval } = options;
  if (typeof refetchInterval !== "function")
    throw new Error("the changes poll at a fixed interval");

  await queryClient.infiniteQuery({ ...options, pages: 1 });
  const query = queryClient.getQueryCache().build(queryClient, options);
  expect(refetchInterval(query)).toBe(30_000);

  await queryClient.infiniteQuery({ ...options, pages: 2, staleTime: 0 });
  expect(refetchInterval(query)).toBe(false);
});
