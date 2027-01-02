import {
  getTimelineMockHandler,
  getTurnCostsMockHandler,
} from "@scry/api/endpoints/sessions/sessions.msw";
import { getTurnCostsQueryOptions, getTurnCostsUrl } from "@scry/api/endpoints/sessions/sessions";
import type { SessionTurnCosts, TurnCostGroup } from "@scry/api/model";
import {
  QueryClient,
  QueryClientProvider,
  noop,
  useInfiniteQuery,
  useQuery,
} from "@tanstack/react-query";
import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { holdAnswer } from "#/hold-answer";
import { renderInRouter } from "#/test-router";
import { SessionCost } from "./session-cost";
import { timelineOptions } from "./session-queries";

vi.mock(import("#/components/charts/echarts-engine"));

const SESSION_ID = "00000000000000000000000000000001";
const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
beforeEach(() => {
  vi.mocked(mountChart).mockReturnValue({
    setOption: noop,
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

function group(overrides: Partial<TurnCostGroup>): TurnCostGroup {
  return {
    allocation: { kind: "unattributed", reason: "missing_launch_evidence" },
    model: "actual-iteration-model",
    origin: "descendant",
    cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 0, unknown: 0 },
    priced_line_count: 1,
    unpriced_line_count: 0,
    ...overrides,
  };
}

function Harness() {
  const timeline = useInfiniteQuery(timelineOptions(SESSION_ID));
  const turnCosts = useQuery(getTurnCostsQueryOptions(SESSION_ID));
  return (
    <SessionCost
      harness="claude-code"
      timeline={timeline}
      turnCosts={turnCosts}
      runningUntilMs={null}
      contextWindowTokens={null}
      isChild={false}
      onOpenStep={noop}
    />
  );
}

// Most tests read money spent, whose figures carry no prefix.
const SPENT = "/?basis=spent";

/** The panels over `response` at `url`, whose search names the top bar's basis. */
async function renderCost(response: SessionTurnCosts, url: string) {
  server.use(getTurnCostsMockHandler(response));
  await renderPanels(url);
}

async function renderPanels(url: string) {
  server.use(getTimelineMockHandler({ items: [], next_page_token: null }));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await renderInRouter(
    <QueryClientProvider client={client}>
      <Harness />
    </QueryClientProvider>,
    url,
  );
}

/** The text of the "About cost by turn" tip, opened. */
async function openCostInfo() {
  fireEvent.click(await screen.findByRole("button", { name: "About cost by turn" }));
  return screen.findByRole("dialog");
}

test("known zero retains a priced subtotal and distinguishes missing processing observations", async () => {
  await renderCost(
    {
      items: [group({})],
      coverage: [
        {
          session_id: SESSION_ID,
          session_facts_settled_at: null,
          has_call_batch: true,
          has_step_batch: false,
          has_active_replay: null,
        },
      ],
    },
    SPENT,
  );
  const warning = await screen.findByRole("button", { name: /has no turn/ });
  const caveats = warning.getAttribute("aria-label");
  expect(caveats).toContain(
    "$0.00 has no turn (launch evidence missing), so the bars leave it out.",
  );
  expect(caveats).toContain("1 session have no stored session facts");
  expect(caveats).toContain("1 session have no stored timeline");
  expect(caveats).toContain("1 session have an unknown replay status");
  expect(caveats).not.toContain("no stored usage");
  // The tip's subtotal says it spans more sessions than the header's native-tree Cost.
  const info = within(await openCostInfo());
  expect(
    info.getByText(/^Known priced subtotal, subagents and delegated sessions included:/),
  ).toBeTruthy();
  expect(info.getByText("$0.00")).toBeTruthy();
  expect(info.getByText("1 priced usage line; stored records of 1 session.")).toBeTruthy();
});

test("all unpriced lines show no price rather than zero, with actual line coverage", async () => {
  await renderCost(
    { items: [group({ priced_line_count: 0, unpriced_line_count: 3 })], coverage: [] },
    SPENT,
  );
  const warning = await screen.findByRole("button", { name: /has no turn/ });
  expect(warning.getAttribute("aria-label")).toContain(
    "Unpriced cost has no turn (launch evidence missing), so the bars leave it out.",
  );
  const info = within(await openCostInfo());
  expect(info.getByText("No usage line had a price.")).toBeTruthy();
  expect(info.queryByText("$0.00")).toBeNull();
  expect(info.getByText(/0 priced usage lines/)).toBeTruthy();
});

test("zero known price plus unknown lines stays an explicit partial priced subtotal", async () => {
  await renderCost(
    { items: [group({ priced_line_count: 2, unpriced_line_count: 1 })], coverage: [] },
    SPENT,
  );
  const info = within(await openCostInfo());
  expect(
    info.getByText(/^Partial priced subtotal, subagents and delegated sessions included:/),
  ).toBeTruthy();
  expect(info.getByText("$0.00")).toBeTruthy();
  expect(info.getByText(/2 priced usage lines/)).toBeTruthy();
  // The tip counts the lines the bars leave out, and the turnless cost's own lines.
  expect(info.getByText("1 unpriced usage line left out.")).toBeTruthy();
  expect(
    info.getByText("No turn (launch evidence missing): 2 priced lines, 1 unpriced line."),
  ).toBeTruthy();
  expect(
    screen.getByRole("button", { name: /1 usage line have no price, so the bars leave them out/ }),
  ).toBeTruthy();
});

test("missing batches do not manufacture a priced zero or an unpriced usage line", async () => {
  await renderCost(
    {
      items: [],
      coverage: [
        {
          session_id: SESSION_ID,
          session_facts_settled_at: null,
          has_call_batch: false,
          has_step_batch: false,
          has_active_replay: true,
        },
      ],
    },
    SPENT,
  );
  expect(await screen.findByText("No stored usage lines")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "About cost by turn" })).toBeNull();
  expect(screen.queryByText("$0.00")).toBeNull();
  // The empty chart says why it may be empty.
  const caveats = screen
    .getByRole("button", { name: /no stored usage/ })
    .getAttribute("aria-label");
  expect(caveats).toContain("1 session have no stored usage, so their turns may be missing.");
  expect(caveats).toContain("1 session are queued or replaying, so their turns may be missing.");
});

/** One turn whose $5.00 is all of unknown billing. */
const UNKNOWN_TURN: SessionTurnCosts = {
  items: [
    group({
      allocation: { kind: "turn", turn_id: "t1" },
      model: "claude-opus-4",
      origin: "own",
      priced_line_count: 3,
      cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 0, unknown: 5_000_000_000 },
    }),
  ],
  coverage: [],
};

test("under Spent, cost of unknown billing, which only the total counts, is named in the warning", async () => {
  await renderCost(UNKNOWN_TURN, SPENT);
  const warning = await screen.findByRole("button", { name: /billing unknown/ });
  expect(warning.getAttribute("aria-label")).toBe(
    "?$5.00 billing unknown counts only toward the total, so the bars leave it out.",
  );
});

test("under Total, cost of unknown billing needs no warning and the chart is named for the total", async () => {
  await renderCost(UNKNOWN_TURN, "/");
  expect(await screen.findByRole("button", { name: "About cost by turn" })).toBeTruthy();
  // The chart is named for the top bar's basis.
  expect(screen.getAllByText(/Total by turn/u).length).toBeGreaterThan(0);
  expect(screen.queryByRole("button", { name: /billing unknown/ })).toBeNull();
});

test("under Total, each model's figure in the chart's key carries the total's prefix", async () => {
  const turn = (model: string, included: number) =>
    group({
      allocation: { kind: "turn", turn_id: "t1" },
      model,
      origin: "own",
      cost_estimated_nano_usd: { included, overflow: 0, metered: 0, unknown: 0 },
    });
  await renderCost(
    {
      items: [turn("claude-opus-4", 5_000_000_000), turn("claude-sonnet-4", 2_000_000_000)],
      coverage: [],
    },
    "/",
  );

  const panel = (await screen.findByRole("heading", { name: "Cost by turn" })).closest("section");
  if (panel === null) throw new Error("the Cost by turn heading has no panel");
  await waitFor(() => {
    expect(
      within(panel)
        .getAllByRole("listitem")
        .map((item) => item.textContent),
    ).toEqual([expect.stringMatching(/≈\$5\.00/u), expect.stringMatching(/≈\$2\.00/u)]);
  });
});

test("the last bar keeps its own label when the chart skips turn numbers", async () => {
  const axes: unknown[] = [];
  vi.mocked(mountChart).mockReturnValue({
    setOption: (option) => {
      axes.push(option.xAxis);
    },
    dispose: noop,
    showTipAt: noop,
    hideTip: noop,
  });
  await renderCost(
    {
      items: [
        group({ origin: "own", allocation: { kind: "turn", turn_id: "t1" } }),
        group({ origin: "own", allocation: { kind: "unattributed", reason: "unlisted" } }),
      ],
      coverage: [],
    },
    SPENT,
  );
  await waitFor(() => {
    expect(axes.at(-1)).toMatchObject({
      data: ["Recorded t1", "Not listed"],
      axisLabel: { showMaxLabel: true },
    });
  });
});

test("under Plan value, the bars measure plan value per turn", async () => {
  const titles: unknown[] = [];
  vi.mocked(mountChart).mockReturnValue({
    setOption: (option) => {
      titles.push(option.title);
    },
    dispose: noop,
    showTipAt: noop,
    hideTip: noop,
  });
  await renderCost(
    {
      items: [
        group({
          allocation: { kind: "turn", turn_id: "t1" },
          origin: "own",
          cost_estimated_nano_usd: { included: 5_000_000_000, overflow: 0, metered: 0, unknown: 0 },
        }),
      ],
      coverage: [],
    },
    "/?basis=plan_value",
  );

  // The y axis's title is the chart's title component.
  await waitFor(() => {
    expect(titles).toContainEqual(
      expect.objectContaining({ text: "known USD of plan value per turn" }),
    );
  });
});

test("a failed allocation read keeps the own timeline panels independent", async () => {
  server.use(
    http.get(`*${getTurnCostsUrl(SESSION_ID)}`, () => new HttpResponse(null, { status: 500 })),
  );
  await renderPanels(SPENT);
  expect(await screen.findByText("scry couldn't answer this.")).toBeTruthy();
  expect(screen.getByRole("heading", { name: "Context per model call" })).toBeTruthy();
  expect(screen.getByRole("heading", { name: "Most expensive calls" })).toBeTruthy();
  expect(await screen.findAllByText("No steps recorded for this session")).toHaveLength(2);
});

test("a pending allocation exposes no fabricated zero", async () => {
  const answer = holdAnswer();
  server.use(
    http.get(`*${getTurnCostsUrl(SESSION_ID)}`, async () => {
      await answer.held;
      return HttpResponse.json({ items: [], coverage: [] });
    }),
  );
  await renderPanels(SPENT);
  expect(screen.getByRole("heading", { name: "Cost by turn" })).toBeTruthy();
  expect(screen.queryByText("$0.00")).toBeNull();
  expect(screen.queryByText("No stored usage lines")).toBeNull();
  answer.release();
  expect(await screen.findByText("No stored usage lines")).toBeTruthy();
});
