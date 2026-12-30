import { getErrorGroupsMockHandler } from "@scry/api/endpoints/tools/tools.msw";
import type { ErrorGroup } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { stubHasShown } from "#/lib/has-shown-stub";
import { FailuresBlock } from "./failures-block";
import { DEFAULT_WINDOW } from "#/lib/time-range";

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

/** A hook's failure group named `title`, failing `failureCount` times, last on `lastSeenAt`. */
function errorGroup(title: string, failureCount: number, lastSeenAt: string): ErrorGroup {
  return {
    id: title,
    title,
    harness: "claude-code",
    fingerprint: 1,
    failure: { kind: "hook_run", hook_event: "Stop", exit_code: 1 },
    failure_count: failureCount,
    session_count: 1,
    max_in_session: failureCount,
    message_template: null,
    first_seen_at: "2026-11-01T00:00:00Z",
    last_seen_at: lastSeenAt,
    representative: {
      event_id: `${title}-event`,
      session_id: `${title}-session`,
    },
    representative_tool: null,
  };
}

test("sorting the block by a header reorders the six groups with the most failures", async () => {
  // The group with the fewest failures sorts first by name and by last seen, either way.
  server.use(
    getErrorGroupsMockHandler({
      error_groups: [
        errorGroup("a fewest", 1, "2026-11-02T00:00:00Z"),
        errorGroup("b", 2, "2026-11-03T00:00:00Z"),
        errorGroup("c", 3, "2026-11-04T00:00:00Z"),
        errorGroup("d", 4, "2026-11-05T00:00:00Z"),
        errorGroup("e", 5, "2026-11-06T00:00:00Z"),
        errorGroup("f", 6, "2026-11-07T00:00:00Z"),
        errorGroup("z most", 7, "2026-11-01T00:00:00Z"),
      ],
      is_truncated: false,
      probe_totals: [],
    }),
  );
  const rootRoute = createRootRoute({
    component: () => <FailuresBlock timeWindow={DEFAULT_WINDOW} nowMs={Date.now()} />,
  });
  const router = createRouter({
    routeTree: rootRoute,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  stubHasShown({ hasShown: true });
  render(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  const shownGroups = () =>
    within(screen.getByRole("table"))
      .getAllByRole("link")
      .map((link) => link.textContent)
      .toSorted();

  await screen.findByRole("link", { name: "z most" });
  const busiest = ["b", "c", "d", "e", "f", "z most"];
  expect(shownGroups()).toEqual(busiest);
  for (const header of ["Group", "Group", "Last seen", "Last seen"]) {
    fireEvent.click(screen.getByRole("button", { name: new RegExp(`^${header}`, "u") }));
    expect(shownGroups()).toEqual(busiest);
  }
});
