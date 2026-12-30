import { getHistoryImportMockHandler } from "@scry/api/endpoints/pipeline/pipeline.msw";
import { getListSessionsMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import type { SessionListItem } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { formatDuration } from "#/components/charts/format";
import { TooltipProvider } from "#/components/ui/tooltip";
import { stubHasShown } from "#/lib/has-shown-stub";
import { getTimeCursor, resetTimeCursor } from "#/lib/time-cursor";
import { timeSearchSchema } from "#/lib/time-range";
import { listItem } from "#/routes/sessions/-components/session-fixtures";
import { RecentBlock } from "./recent-block";
import { RunningBlock } from "./running-block";
import { SessionSwimlanes } from "./session-swimlanes";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  resetTimeCursor();
  server.resetHandlers();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
afterAll(() => {
  server.close();
});

const MINUTE_MS = 60_000;
const HOUR_MS = 60 * MINUTE_MS;
// The loader's instant.
const LOADED_MS = Date.parse("2026-11-10T12:00:00Z");

/** Answers each read of the sessions with `items`. */
function serveSessions(items: SessionListItem[]) {
  server.use(
    getListSessionsMockHandler({
      items,
      next_page_token: null,
      session_count: items.length,
      facets: { harness: [], status: [], model: [], cwd: [], project: [] },
      as_of: new Date().toISOString(),
    }),
  );
}

/** A running session titled `title`, started at `startMs`. */
function running(id: string, title: string | null, startMs: number): SessionListItem {
  return listItem({
    id: id.repeat(32),
    title,
    is_running: true,
    start: new Date(startMs).toISOString(),
    end: null,
    last_activity_at: new Date(startMs).toISOString(),
  });
}

/** Render a Home session view over the 24 hours ending at `LOADED_MS`. */
function renderSessions(section = "Session activity"): QueryClient {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const timeWindow = {
    range: { kind: "relative", durationMs: 24 * HOUR_MS },
    compare: "off",
  } as const;
  let view = <SessionSwimlanes timeWindow={timeWindow} nowMs={LOADED_MS} />;
  if (section === "Running now") view = <RunningBlock />;
  if (section === "Recent sessions")
    view = <RecentBlock timeWindow={timeWindow} nowMs={LOADED_MS} />;
  const router = createRouter({
    routeTree: createRootRoute({
      validateSearch: timeSearchSchema,
      component: () => <TooltipProvider>{view}</TooltipProvider>,
    }),
    history: createMemoryHistory({ initialEntries: ["/?range=24h"] }),
  });
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return queryClient;
}

/** The bar of the session titled `title`. */
function bar(title: string): HTMLElement {
  return screen.getByRole("link", { name: new RegExp(`^${title}: `, "u") });
}

test.each(["Running now", "Recent sessions", "Session activity"])(
  "%s distinguishes untitled sessions started in the same minute",
  async (section) => {
    stubHasShown({ hasShown: true });
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(LOADED_MS);
    const start = LOADED_MS - HOUR_MS;
    const later = running("2", "  ", start + 30_000);
    const earlier = running("1", null, start);
    serveSessions([later, earlier, running("3", "Check totals", start)]);
    renderSessions(section);
    const first = await screen.findByRole("link", { name: /^#1 · scry · /u });
    const second = screen.getByRole("link", { name: /^#2 · scry · /u });
    expect(first.getAttribute("href")).toContain(`/sessions/${earlier.session.id}`);
    expect(second.getAttribute("href")).toContain(`/sessions/${later.session.id}`);
    expect(screen.getByRole("link", { name: /^Check totals/u })).toBeTruthy();
  },
);

test.each([
  { section: "Session activity", empty: /^No sessions in this range\. Try a wider time range/u },
  { section: "Recent sessions", empty: "No sessions started in this range" },
])("an empty $section names an import that is still running", async ({ section, empty }) => {
  stubHasShown({ hasShown: true });
  serveSessions([]);
  const progress = { is_waiting_for_disk: false, sessions_ready: 0, sessions_total: 40 };
  server.use(getHistoryImportMockHandler({ is_importing: true, ...progress }));
  renderSessions(section);
  await screen.findByText("Still importing your history; more may appear here.");
  expect(screen.queryByText(empty)).toBeNull();

  cleanup();
  server.use(getHistoryImportMockHandler({ is_importing: false, ...progress }));
  renderSessions(section);
  await screen.findByText(empty);
});

test("the timeline waits until it is visible to read sessions", async () => {
  const { show } = stubHasShown({ hasShown: false });
  serveSessions([listItem({})]);
  const queryClient = renderSessions();
  await screen.findByText("Loading sessions");
  expect(queryClient.getQueryCache().getAll()[0]?.state).toMatchObject({
    status: "pending",
    fetchStatus: "idle",
  });

  act(show);
  expect(await screen.findByRole("link", { name: "1 top-level session" })).toBeTruthy();
});

test("the failure count opens Sessions with the error filter", async () => {
  stubHasShown({ hasShown: true });
  serveSessions([listItem({ status: "error", is_running: false })]);
  renderSessions();
  const failed = await screen.findByRole("link", { name: "1 failed" });
  const target = new URL(failed.getAttribute("href") ?? "", "https://example.org");
  expect(target.pathname).toBe("/sessions");
  expect(target.searchParams.get("status")).toBe('["error"]');
});

test("the axis and the running bars follow each refetch's clock", async () => {
  stubHasShown({ hasShown: true });
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(LOADED_MS);
  const longRun = running("1", "Long run", LOADED_MS - HOUR_MS);
  serveSessions([longRun]);
  const queryClient = renderSessions();
  expect(
    (await screen.findByRole("link", { name: /^Long run: / })).getAttribute("aria-label"),
  ).toMatch(new RegExp(`^Long run: ${formatDuration(HOUR_MS)},`, "u"));

  // An hour later, the minute's refetch returns a session started since the page loaded.
  vi.setSystemTime(LOADED_MS + HOUR_MS);
  serveSessions([running("2", "Started later", LOADED_MS + 30 * MINUTE_MS), longRun]);
  await act(() => queryClient.refetchQueries());

  const later = await screen.findByRole("link", { name: /^Started later: / });
  // Half an hour before the axis's end, inside it, not pinned past its right edge.
  expect(later.style.getPropertyValue("--x")).toBe(`${String((23.5 / 24) * 100)}%`);
  expect(bar("Long run").getAttribute("aria-label")).toMatch(
    new RegExp(`^Long run: ${formatDuration(2 * HOUR_MS)},`, "u"),
  );
  // Inspect both endpoints on the real ruler after the refresh.
  const ruler = document.querySelector<HTMLElement>("[data-time-track]");
  if (ruler === null) throw new Error("the chart has no ruler");
  ruler.getBoundingClientRect = () => new DOMRect(0, 0, 600, 32);
  fireEvent.pointerMove(ruler, { clientX: 0 });
  await waitFor(() => expect(getTimeCursor()?.timeMs).toBe(Date.parse("2026-11-09T13:00:00.000Z")));
  fireEvent.pointerMove(ruler, { clientX: 600 });
  await waitFor(() => expect(getTimeCursor()?.timeMs).toBe(LOADED_MS + HOUR_MS));
  expect(getTimeCursor()?.timeMs).toBe(Date.parse("2026-11-10T13:00:00.000Z"));
});
