import { getInboxMockHandler } from "@scry/api/endpoints/attention/attention.msw";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { FiringCount } from "./firing-count";
import { alertItem, waitItem } from "#/lib/inbox-fixtures";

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

/** Renders the count, returning its query client, whose cache shows when the read has landed. */
function renderCount(): QueryClient {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <FiringCount />
    </QueryClientProvider>,
  );
  return queryClient;
}

test("the Monitors tab counts waits and firing alerts no one acknowledged", async () => {
  // The acknowledged alert does not count.
  server.use(
    getInboxMockHandler({
      items: [
        waitItem(),
        alertItem(1, "critical"),
        alertItem(2, "warning"),
        { ...alertItem(3, "critical"), acknowledged_at: "2026-01-01T00:25:00Z" },
      ],
    }),
  );
  renderCount();
  expect((await screen.findByText(/need action/u)).parentElement?.textContent).toBe(
    "3 need action",
  );
});

test("the Monitors tab shows no count when nothing fires", async () => {
  server.use(
    getInboxMockHandler({ items: [{ ...waitItem(), acknowledged_at: "2026-01-01T00:25:00Z" }] }),
  );
  const queryClient = renderCount();
  // Nothing showing proves nothing until the read has landed.
  await waitFor(() => {
    expect(queryClient.getQueryCache().getAll()[0]?.state.status).toBe("success");
  });
  expect(screen.queryByText(/firing|needs? action/u)).toBeNull();
});
