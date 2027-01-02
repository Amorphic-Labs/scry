import { exactDollars, ranked } from "../../../dev-data/rankings.ts";
import { getCostliestSessionsMockHandler } from "@scry/api/endpoints/usage-cost/usage-cost.msw";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, screen, within } from "@testing-library/react";
import { http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { CostliestBlock } from "./costliest-block";
import { DEFAULT_WINDOW } from "#/lib/time-range";
import { renderInRouter } from "#/test-router";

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

const NO_COST = { metered: 0, overflow: 0, included: 0, unknown: 0 };

test.each([
  {
    url: "/",
    rankBy: "total",
    cost: "≈Total at API prices, $13.00",
    bar: "Own $3.00, child sessions $10.00",
    rebuild: "≈$0.50",
  },
  {
    url: "/?basis=spent",
    rankBy: "spent",
    cost: "$4.00",
    bar: "Own $1.00, child sessions $3.00",
    rebuild: "$0.50",
  },
  {
    url: "/?basis=plan_value",
    rankBy: "plan_value",
    cost: "≈Plan value, $9.00",
    bar: "Own $2.00, child sessions $7.00",
    rebuild: "≈$0.00",
  },
])(
  "at $url a costliest tree ranks, splits and costs by the top bar's basis",
  async ({ url, rankBy, cost, bar, rebuild }) => {
    const reads: Array<[string | null, string | null]> = [];
    server.use(
      http.get("*/api/v0/usage/sessions", ({ request }) => {
        const search = new URL(request.url).searchParams;
        reads.push([search.get("tree"), search.get("rank_by")]);
        return undefined;
      }),
      getCostliestSessionsMockHandler(
        ranked([
          {
            session_id: "ses-1",
            is_deleted: false,
            harness: "claude-code",
            title: "Ship the release",
            first_prompt: null,
            cwd: null,
            model: "claude-opus-4-1",
            turn_count: 12,
            llm_call_count: 40,
            token_count: 9000,
            new_token_count: 3000,
            cost_estimated_nano_usd: { ...NO_COST, overflow: 4e9, included: 9e9 },
            cost_usd: exactDollars({ ...NO_COST, overflow: 4e9, included: 9e9 }),
            unpriced_line_count: 0,
            tree: {
              own_cost_estimated_nano_usd: { ...NO_COST, overflow: 1e9, included: 2e9 },
              own_cost_usd: exactDollars({ ...NO_COST, overflow: 1e9, included: 2e9 }),
              cache_rebuild_nano_usd: { ...NO_COST, overflow: 0.5e9 },
              cache_rebuild_usd: exactDollars({ ...NO_COST, overflow: 0.5e9 }),
              child_session_count: 3,
              compaction_count: 0,
              context_peak_tokens: 50_000,
              context_window_tokens: 200_000,
            },
          },
        ]),
      ),
    );
    await renderInRouter(
      <QueryClientProvider
        client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
      >
        <CostliestBlock timeZone={undefined} timeWindow={DEFAULT_WINDOW} nowMs={0} />
      </QueryClientProvider>,
      url,
    );

    const row = (await screen.findByRole("link", { name: "Ship the release" })).closest("li");
    if (row === null) throw new Error("the tree has no row");
    // The row's figure leads with the basis's amount; its hover card splits every kind.
    expect(row.textContent).toContain(cost);
    expect(row.textContent).toContain("Plan value≈Plan value, $9.00");
    // The bar splits the basis's money between the root and its children.
    expect(row.textContent).toContain(bar);
    expect(row.textContent).toContain("Children3");
    expect(row.textContent).toContain("Context peak25%");
    expect(row.textContent).toContain(`Cache rebuild, at most${rebuild}`);
    expect(reads).toEqual([["true", rankBy]]);
  },
);

test("a deleted session's kept usage keeps its rank and opens no page", async () => {
  server.use(
    getCostliestSessionsMockHandler(
      ranked([
        {
          session_id: "ses-1",
          is_deleted: true,
          harness: "codex",
          title: null,
          first_prompt: null,
          cwd: null,
          model: "gpt-5-codex",
          turn_count: 0,
          llm_call_count: 4,
          token_count: 900,
          new_token_count: 300,
          cost_estimated_nano_usd: { ...NO_COST, metered: 4e9 },
          cost_usd: exactDollars({ ...NO_COST, metered: 4e9 }),
          unpriced_line_count: 0,
          tree: null,
        },
      ]),
    ),
  );
  await renderInRouter(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <CostliestBlock timeZone={undefined} timeWindow={DEFAULT_WINDOW} nowMs={0} />
    </QueryClientProvider>,
    "/",
  );

  const row = (await screen.findByText("Deleted session")).closest("li");
  if (row === null) throw new Error("the session has no row");
  expect(within(row).queryByRole("link")).toBeNull();
  expect(row.textContent).toContain("$4.00");
});
