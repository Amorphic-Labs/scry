import { getGetSessionQueryOptions } from "@scry/api/endpoints/sessions/sessions";
import { getGetSessionMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import { QueryClient, QueryClientProvider, noop, useQuery } from "@tanstack/react-query";
import { cleanup, fireEvent, screen } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { treeRollup } from "#/routes/sessions/-components/session-fixtures";
import { renderInRouter } from "#/test-router";
import { sessionDetail } from "./session-fixtures";
import { SessionHeader } from "./session-header";

// happy-dom has no canvas, so the chart engine mounts charts that draw nothing.
vi.mock(import("#/components/charts/echarts-engine"));

const SESSION_ID = "00000000000000000000000000000001";
const server = setupServer();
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
  { count: 0, line: null },
  { count: 1, line: "1 older record no longer counts" },
  { count: 1_204, line: "1,204 older records no longer count" },
])(
  "a session with $count replaced records says so only when there are any",
  async ({ count, line }) => {
    server.use(
      getGetSessionMockHandler({
        ...sessionDetail({ id: SESSION_ID }),
        replaced_record_count: count,
      }),
    );
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    await renderInRouter(
      <QueryClientProvider client={client}>
        <Harness />
      </QueryClientProvider>,
      "/",
    );

    await screen.findByText("Started");
    expect(screen.queryByText("File rewritten")?.nextSibling?.textContent ?? null).toBe(line);
  },
);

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
