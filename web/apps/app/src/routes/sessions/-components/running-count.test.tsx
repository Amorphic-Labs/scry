import { getListSessionsMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import type { SessionListItem } from "@scry/api/model";
import { QueryClient, QueryClientProvider, hashKey } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { TooltipProvider } from "#/components/ui/tooltip";
import { runningSessionsOptions } from "#/lib/running-sessions";
import { DEFAULT_WINDOW } from "#/lib/time-range";
import { RunningCount } from "./running-count";
import { listItem } from "./session-fixtures";
import { listFilters, sessionPageOptions } from "./session-queries";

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

/** Serves one page of `items`, with a next page when `hasMore`. */
function servePage(items: SessionListItem[], { hasMore = false } = {}) {
  server.use(
    getListSessionsMockHandler({
      items,
      next_page_token: hasMore ? "next" : null,
      session_count: items.length,
      facets: { harness: [], status: [], model: [], cwd: [], project: [] },
      as_of: new Date().toISOString(),
    }),
  );
}

/** Renders the count, returning its query client, whose cache shows when the read has landed. */
function renderCount(): QueryClient {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <TooltipProvider>
        <RunningCount />
      </TooltipProvider>
    </QueryClientProvider>,
  );
  return queryClient;
}

const running = (id: string) => listItem({ id: id.repeat(32), is_running: true });
const done = (id: string) => listItem({ id: id.repeat(32), is_running: false });

test("the Sessions tab counts the sessions running now", async () => {
  servePage([running("1"), running("2"), done("3")]);
  renderCount();
  expect(await screen.findByText("2")).toBeTruthy();
});

test("the Sessions tab marks its count partial when every row of a longer list runs", async () => {
  servePage([running("1"), running("2")], { hasMore: true });
  renderCount();
  expect(await screen.findByText("2+")).toBeTruthy();
});

test("the Sessions tab shows no count when no session runs", async () => {
  servePage([done("1")]);
  const queryClient = renderCount();
  // Nothing showing proves nothing until the read has landed.
  await waitFor(() => {
    expect(queryClient.getQueryCache().getAll()[0]?.state.status).toBe("success");
  });
  expect(screen.queryByText("1")).toBeNull();
});

test("the running count shares the Sessions page's first read", () => {
  const firstPage = sessionPageOptions(DEFAULT_WINDOW, Date.now(), listFilters({}), null);
  expect(hashKey(runningSessionsOptions().queryKey)).toBe(hashKey(firstPage.queryKey));
});
