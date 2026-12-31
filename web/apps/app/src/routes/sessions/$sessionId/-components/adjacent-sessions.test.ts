import { getListSessionsMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import { SessionSummary } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, renderHook, waitFor } from "@testing-library/react";
import { setupServer } from "msw/node";
import { createElement } from "react";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { listItem, sessionSummary } from "#/routes/sessions/-components/session-fixtures";
import { useAdjacentSessions } from "./adjacent-sessions";

const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => server.close());

test.each([
  { origin: "person", isBackground: false, parentId: null },
  { origin: "background", isBackground: true, parentId: "f".repeat(32) },
])(
  "$origin root navigation requests chronological neighbors in its actual origin",
  async ({ origin, isBackground, parentId }) => {
    const ownId = "a".repeat(32);
    const newerId = "b".repeat(32);
    const olderId = "c".repeat(32);
    const own = SessionSummary.parse(
      sessionSummary({
        id: ownId,
        parent_session_id: parentId,
        root_session_id: ownId,
        relation: parentId === null ? null : "fork",
        is_background: isBackground,
      }),
    );
    const roots = [
      listItem({ id: newerId, start: "2026-11-01T02:00:00Z", is_background: isBackground }),
      listItem(own),
      listItem({ id: olderId, start: "2026-11-01T00:00:00Z", is_background: isBackground }),
    ];
    const requests: URLSearchParams[] = [];
    server.use(
      getListSessionsMockHandler(({ request }) => {
        const params = new URL(request.url).searchParams;
        requests.push(params);
        const fromMs = Date.parse(params.get("from") ?? "");
        const toMs = Date.parse(params.get("to") ?? "");
        const items = roots.filter(({ session }) => {
          const startMs = Date.parse(session.start);
          return fromMs <= startMs && startMs < toMs;
        });
        return {
          items,
          next_page_token: null,
          session_count: items.length,
          as_of: "2026-11-01T03:00:00Z",
          facets: { harness: [], status: [], model: [], cwd: [], project: [] },
        };
      }),
    );
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const { result } = renderHook(() => useAdjacentSessions(own, undefined), {
      wrapper: ({ children }) => createElement(QueryClientProvider, { client }, children),
    });
    await waitFor(() =>
      expect(result.current).toEqual({
        list: "roots",
        above: { status: "found", sessionId: newerId },
        below: { status: "found", sessionId: olderId },
      }),
    );
    expect(requests).toHaveLength(2);
    for (const params of requests) {
      expect(params.get("origin")).toBe(origin);
      expect(params.get("sort")).toBe("started");
      expect(params.get("direction")).toBe("desc");
      expect(params.get("running_first")).toBe("false");
      expect(params.get("first_prompts")).toBe("false");
      expect(params.get("background")).toBeNull();
    }
  },
);
