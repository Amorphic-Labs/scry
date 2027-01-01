import { getGetSessionQueryOptions } from "@scry/api/endpoints/sessions/sessions";
import { getGetSessionMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import { getUncountedMockHandler } from "@scry/api/endpoints/pipeline-health/pipeline-health.msw";
import { QueryClient, QueryClientProvider, noop, useQuery } from "@tanstack/react-query";
import { cleanup, fireEvent, screen } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { treeRollup } from "#/routes/sessions/-components/session-fixtures";
import { shellHandlers } from "#/test-shell";
import { renderInRouter } from "#/test-router";
import { sessionDetail } from "./session-fixtures";
import { SessionHeader } from "./session-header";

// happy-dom has no canvas, so the chart engine mounts charts that draw nothing.
vi.mock(import("#/components/charts/echarts-engine"));

const SESSION_ID = "00000000000000000000000000000001";
const server = setupServer(...shellHandlers);
// The title of every option the header's charts were drawn with, in order: a chart's y axis title.
const drawnTitles: unknown[] = [];

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
beforeEach(() => {
  drawnTitles.length = 0;
  vi.mocked(mountChart).mockReturnValue({
    setOption: (option) => {
      drawnTitles.push(option.title);
    },
    dispose: noop,
    showTipAt: noop,
    hideTip: noop,
  });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => server.close());

function Harness() {
  const detail = useQuery(getGetSessionQueryOptions(SESSION_ID));
  return (
    <SessionHeader
      sessionId={SESSION_ID}
      detail={detail}
      parentTitle={null}
      tabs={null}
      tabActionsRef={noop}
      turnCosts={[1, 2]}
      firstErrorId={null}
      onOpenStep={noop}
      turnStarters={null}
      commitCount={null}
      onShowCost={noop}
    />
  );
}

test.each([
  { url: "/", name: "Total by turn", yTitle: "USD at API prices" },
  { url: "/?basis=spent", name: "Spent by turn", yTitle: "USD spent" },
  { url: "/?basis=plan_value", name: "Plan value by turn", yTitle: "USD of plan value" },
])("at $url the cost's turn chart measures the top bar's basis", async ({ url, name, yTitle }) => {
  server.use(
    getGetSessionMockHandler({
      ...sessionDetail({ id: SESSION_ID }),
      tree: treeRollup({
        cost_estimated_nano_usd: { included: 1e9, overflow: 0, metered: 2e9, unknown: 0 },
      }),
    }),
  );
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await renderInRouter(
    <QueryClientProvider client={client}>
      <Harness />
    </QueryClientProvider>,
    url,
  );

  fireEvent.click(await screen.findByRole("button", { name: `${name}, own model calls` }));

  await screen.findByRole("heading", { name });
  expect(drawnTitles).toContainEqual(expect.objectContaining({ text: yTitle }));
});

test("the figures a reply isn't counted in say so, and list its file, line and reason", async () => {
  const record = {
    at: "2026-01-01T00:00:00Z",
    harness: "claude-code",
    record_kind: null,
    reason: "damaged" as const,
    may_be_reply: true,
    offset: 90,
  };
  server.use(
    getGetSessionMockHandler({ ...sessionDetail({ id: SESSION_ID }), tree: treeRollup({}) }),
    getUncountedMockHandler({
      own_reply_count: 1,
      next_page_token: null,
      reply_count: 2,
      record_count: 2,
      records: [
        { ...record, id: "1", session_id: SESSION_ID, file: "/work/a.jsonl", line: 7 },
        // A subagent's reply is missing from its root's cost alone.
        { ...record, id: "2", session_id: "2".repeat(32), file: "/work/b.jsonl", line: 9 },
      ],
      paths: [],
    }),
  );
  await renderInRouter(
    <QueryClientProvider client={new QueryClient()}>
      <Harness />
    </QueryClientProvider>,
    "/",
  );

  const own = await screen.findAllByRole("button", { name: /^1 reply not counted/u });
  expect(own).toHaveLength(2);
  fireEvent.click(screen.getByRole("button", { name: /^2 replies not counted/u }));
  fireEvent.click(await screen.findByRole("button", { name: "Show list" }));
  const list = await screen.findByRole("dialog", { name: "Not counted" });
  const rows = [...list.querySelectorAll("li")].map((row) => row.textContent);
  expect(rows).toHaveLength(2);
  expect(rows[0]).toContain("/work/a.jsonl");
  expect(rows[0]).toContain("Line 7 · Damaged line");
});

test("a reply on an older page counts once beside the session's own figures", async () => {
  server.use(
    getGetSessionMockHandler({ ...sessionDetail({ id: SESSION_ID }), tree: treeRollup({}) }),
    getUncountedMockHandler(({ request }) => {
      const params = new URL(request.url).searchParams;
      const older = params.get("page_token") === "older";
      return {
        reply_count: 2,
        own_reply_count: 1,
        record_count: 2,
        next_page_token: older ? null : "older",
        paths: [],
        records: [
          {
            id: older ? "1" : "2",
            file: older ? "/work/own.jsonl" : "/work/child.jsonl",
            session_id: older ? params.get("session_id") : "2".repeat(32),
            line: null,
            offset: older ? 32 : 64,
            at: "2026-01-01T00:00:00Z",
            harness: "claude-code",
            reason: "damaged",
            may_be_reply: true,
            record_kind: null,
          },
        ],
      };
    }),
  );
  await renderInRouter(
    <QueryClientProvider client={new QueryClient()}>
      <Harness />
    </QueryClientProvider>,
    "/",
  );
  expect(await screen.findAllByRole("button", { name: /^1 reply not counted/u })).toHaveLength(2);
  fireEvent.click(screen.getByRole("button", { name: /^2 replies not counted/u }));
  fireEvent.click(await screen.findByRole("button", { name: "Show list" }));
  fireEvent.click(await screen.findByRole("button", { name: "Older" }));
  await screen.findByText(/Byte 32 · Damaged line/u);
  fireEvent.click(screen.getByRole("button", { name: "Newer" }));
  await screen.findByText(/Byte 64 · Damaged line/u);
});
