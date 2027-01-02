import { starterResult } from "./composition-fixture";
import { getMetricMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import { getRunQueryMockHandler } from "@scry/api/endpoints/monitors/monitors.msw";
import { getUsageFiguresMockHandler } from "@scry/api/endpoints/usage-cost/usage-cost.msw";
import type { MetricResponse } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, screen, waitFor } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test } from "vite-plus/test";
import { stubHasShown } from "#/lib/has-shown-stub";
import { DEFAULT_WINDOW } from "#/lib/time-range";
import { renderInRouter } from "#/test-router";
import { MoneyBlock } from "./money-block";

const server = setupServer();

beforeEach(() => {
  stubHasShown({ hasShown: true });
});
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

const NANO_USD = 1e9;

/** A spend total of `rows`, one series per combination of `dimensions`, in dollars. */
function spendAnswer(
  metricId: string,
  dimensions: readonly string[],
  rows: ReadonlyArray<{ readonly values: readonly string[]; readonly dollars: number }>,
): MetricResponse {
  const from = "2026-11-03T00:00:00Z";
  return {
    metric: metricId,
    from,
    to: "2026-11-10T00:00:00Z",
    bucket: null,
    dimensions: [...dimensions],
    values: [
      {
        name: "cost_estimated",
        description: "",
        unit: "nano_usd",
        is_additive: true,
        empty_bucket: "zero",
      },
    ],
    series: rows.map(({ values, dollars }) => ({
      dimensions: [...values],
      points: [{ start: from, samples: 1, values: [dollars * NANO_USD] }],
    })),
    next_page_token: null,
  };
}

test.each([
  {
    url: "/",
    parts: ["Own≈$103.00", "Explore≈$38.00", "Plan≈$21.00", "Person≈$129.00", "Harness≈$33.00"],
  },
  {
    url: "/?basis=spent",
    parts: ["Own$8.00", "Explore$3.00", "Plan$1.00", "Person$9.00", "Harness$3.00"],
  },
  {
    url: "/?basis=plan_value",
    parts: ["Own≈$50.00", "Explore≈$30.00", "Plan≈$20.00", "Person≈$70.00", "Harness≈$30.00"],
  },
])(
  "at $url where the money went splits the top bar's basis by agent and starter",
  async ({ url, parts }) => {
    // Spent is $12 (API $10, extra usage $2); plan value $100; billing unknown $50 counts toward the
    // total alone, which is $162.
    const total = spendAnswer(
      "usage.cost_estimated",
      ["billing_kind"],
      [
        { values: ["metered"], dollars: 10 },
        { values: ["overflow"], dollars: 2 },
        { values: ["included"], dollars: 100 },
        { values: ["unknown"], dollars: 50 },
      ],
    );
    server.use(
      getUsageFiguresMockHandler({
        figures: [
          {
            metric: "usage.cost_estimated",
            current: { total, buckets: total, headline: total, groupings: null },
            compared: null,
          },
        ],
        table: "1",
        first_line_at: null,
      }),
      getMetricMockHandler(
        spendAnswer(
          "tools.attributed_cost",
          ["subagent_type", "billing_kind"],
          [
            { values: ["Explore", "metered"], dollars: 3 },
            { values: ["Explore", "included"], dollars: 30 },
            { values: ["Explore", "unknown"], dollars: 5 },
            { values: ["Plan", "overflow"], dollars: 1 },
            { values: ["Plan", "included"], dollars: 20 },
          ],
        ),
      ),
      getRunQueryMockHandler(
        starterResult([
          ["person", "metered", 9 * NANO_USD],
          ["person", "included", 70 * NANO_USD],
          ["harness", "overflow", 3 * NANO_USD],
          ["harness", "included", 30 * NANO_USD],
          ["person", "unknown", 50 * NANO_USD],
        ]),
      ),
    );
    await renderInRouter(
      <QueryClientProvider
        client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
      >
        <MoneyBlock timeWindow={DEFAULT_WINDOW} nowMs={Date.now()} timeZone="UTC" />
      </QueryClientProvider>,
      url,
    );
    // The parts of the basis, each its name and dollars, the text before its share.
    const shownParts = () =>
      screen
        .getAllByRole("listitem")
        .map((part) => /^\D*\$\d+\.\d{2}/u.exec(part.textContent)?.[0]);

    await waitFor(() => {
      expect(shownParts()).toEqual(parts);
    });
  },
);

test("a range of plan usage alone reads that nothing was spent, under Spent", async () => {
  const total = spendAnswer(
    "usage.cost_estimated",
    ["billing_kind"],
    [{ values: ["included"], dollars: 100 }],
  );
  server.use(
    getUsageFiguresMockHandler({
      figures: [
        {
          metric: "usage.cost_estimated",
          current: { total, buckets: total, headline: total, groupings: null },
          compared: null,
        },
      ],
      table: "1",
      first_line_at: null,
    }),
    getMetricMockHandler(
      spendAnswer("tools.attributed_cost", ["subagent_type", "billing_kind"], []),
    ),
    getRunQueryMockHandler(starterResult([])),
  );
  await renderInRouter(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <MoneyBlock timeWindow={DEFAULT_WINDOW} nowMs={Date.now()} timeZone="UTC" />
    </QueryClientProvider>,
    "/?basis=spent",
  );

  await screen.findByText("No money spent in this range");
});

test("a failed subagent refresh keeps both ribbons on the same total until retry", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  function figures(dollars: number, to: string) {
    const total = {
      ...spendAnswer("usage.cost_estimated", ["billing_kind"], [{ values: ["metered"], dollars }]),
      to,
    };
    return getUsageFiguresMockHandler({
      figures: [
        {
          metric: total.metric,
          current: { total, buckets: total, headline: total, groupings: null },
          compared: null,
        },
      ],
      table: "1",
      first_line_at: null,
    });
  }
  const agents = spendAnswer(
    "tools.attributed_cost",
    ["subagent_type", "billing_kind"],
    [{ values: ["Explore", "metered"], dollars: 2 }],
  );
  server.use(
    figures(10, agents.to),
    getMetricMockHandler(agents),
    getRunQueryMockHandler(starterResult([["person", "metered", 10 * NANO_USD]])),
  );
  await renderInRouter(
    <QueryClientProvider client={client}>
      <MoneyBlock timeWindow={DEFAULT_WINDOW} nowMs={Date.now()} timeZone="UTC" />
    </QueryClientProvider>,
    "/?basis=spent",
  );
  const shown = () =>
    screen
      .getAllByRole("listitem")
      .map((part) => part.textContent)
      .join(" ");
  await waitFor(() => expect(shown()).toContain("Own$8.00"));
  const to = "2026-11-10T00:01:00Z";
  server.use(
    figures(20, to),
    http.get("*/api/v0/metrics/:metric", () =>
      HttpResponse.json({ title: "Read failed", status: 500 }, { status: 500 }),
    ),
    getRunQueryMockHandler(starterResult([["person", "metered", 20 * NANO_USD]])),
  );
  await client.invalidateQueries();
  fireEvent.click(await screen.findByRole("button", { name: /Showing data from/ }));
  expect(shown()).toContain("Own$8.00");
  expect(shown()).toContain("Person$10.00");

  server.use(getMetricMockHandler({ ...agents, to }));
  fireEvent.click(await screen.findByRole("button", { name: "Retry" }));
  await waitFor(() => expect(shown()).toContain("Own$18.00"));
  expect(shown()).toContain("Person$20.00");
  expect(screen.queryByRole("button", { name: /Showing data from/ })).toBeNull();
});

test("formats raw subagent tags for display while folding extra types into Other subagents", async () => {
  const total = spendAnswer(
    "usage.cost_estimated",
    ["billing_kind"],
    [{ values: ["metered"], dollars: 100 }],
  );
  server.use(
    getUsageFiguresMockHandler({
      figures: [
        {
          metric: "usage.cost_estimated",
          current: { total, buckets: total, headline: total, groupings: null },
          compared: null,
        },
      ],
      table: "1",
      first_line_at: null,
    }),
    getMetricMockHandler(
      spendAnswer(
        "tools.attributed_cost",
        ["subagent_type", "billing_kind"],
        [
          { values: ["general-purpose", "metered"], dollars: 40 },
          { values: ["code-reviewer", "metered"], dollars: 20 },
          { values: ["ci-investigator", "metered"], dollars: 15 },
          { values: ["Explore", "metered"], dollars: 5 },
        ],
      ),
    ),
    getRunQueryMockHandler(starterResult([["person", "metered", 100 * NANO_USD]])),
  );
  await renderInRouter(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <MoneyBlock timeWindow={DEFAULT_WINDOW} nowMs={Date.now()} timeZone="UTC" />
    </QueryClientProvider>,
    "/?basis=spent",
  );

  const shownParts = () =>
    screen.getAllByRole("listitem").map((part) => /^\D*\$\d+\.\d{2}/u.exec(part.textContent)?.[0]);

  await waitFor(() => {
    expect(shownParts()).toEqual([
      "Own$20.00",
      "General purpose$40.00",
      "Code reviewer$20.00",
      "CI investigator$15.00",
      "Other subagents$5.00",
      "Person$100.00",
      "Harness$0.00",
    ]);
  });
});
