import { compositionResult } from "./composition-fixture";
import { getRunQueryUrl } from "@scry/api/endpoints/monitors/monitors";
import { getRunQueryMockHandler } from "@scry/api/endpoints/monitors/monitors.msw";
import { getUsageFiguresMockHandler } from "@scry/api/endpoints/usage-cost/usage-cost.msw";
import type { MetricResponse, QueryResult } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, screen, within } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { stubHasShown } from "#/lib/has-shown-stub";
import { DEFAULT_WINDOW } from "#/lib/time-range";
import { renderInRouter } from "#/test-router";
import { Composition } from "./composition";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.unstubAllGlobals();
});
afterAll(() => {
  server.close();
});

const FROM = "2026-11-03T00:00:00Z";
const TO = "2026-11-10T00:00:00Z";
const NANO_USD = 1e9;

function spendAnswer(
  rows: ReadonlyArray<{
    readonly speed: string | null;
    readonly kind: string;
    readonly dollars: number;
  }>,
): MetricResponse {
  return {
    metric: "usage.cost_estimated",
    from: FROM,
    to: TO,
    bucket: null,
    dimensions: ["speed", "billing_kind"],
    values: [
      {
        name: "cost_estimated",
        description: "",
        unit: "nano_usd",
        is_additive: true,
        empty_bucket: "zero",
      },
    ],
    series: rows.map(({ speed, kind, dollars }) => ({
      dimensions: [speed, kind],
      points: [{ start: FROM, samples: 1, values: [dollars * NANO_USD] }],
    })),
    next_page_token: null,
  };
}

function tokensAnswer(
  rows: ReadonlyArray<{
    readonly kind: string;
    readonly speed: string | null;
    readonly tokens: number;
    readonly billing?: string;
  }>,
): MetricResponse {
  return {
    metric: "scry.tokens",
    from: FROM,
    to: TO,
    bucket: null,
    dimensions: ["kind", "speed", "billing_kind"],
    values: [
      {
        name: "tokens",
        description: "",
        unit: "tokens",
        is_additive: true,
        empty_bucket: "zero",
      },
    ],
    series: rows.map(({ kind, speed, tokens, billing = "metered" }) => ({
      dimensions: [kind, speed, billing],
      points: [{ start: FROM, samples: 1, values: [tokens] }],
    })),
    next_page_token: null,
  };
}

function figuresHandler(spend: MetricResponse, tokens: MetricResponse) {
  return getUsageFiguresMockHandler({
    figures: [
      {
        metric: "usage.cost_estimated",
        current: { total: spend, buckets: spend, headline: spend, groupings: null },
        compared: null,
      },
      {
        metric: "scry.tokens",
        current: { total: tokens, buckets: tokens, headline: tokens, groupings: null },
        compared: null,
      },
    ],
    table: "1",
    first_line_at: null,
  });
}

function tokenTypeQueryResult(rows: QueryResult["rows"]): QueryResult {
  return compositionResult(rows.map((row) => [...row, "person", null]));
}

function renderComposition(
  metric: "spend" | "tokens",
  url = "/",
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } }),
) {
  return renderInRouter(
    <QueryClientProvider client={client}>
      <Composition
        timeWindow={DEFAULT_WINDOW}
        nowMs={Date.parse(TO)}
        timeZone="UTC"
        metric={metric}
      />
    </QueryClientProvider>,
    url,
  );
}

test("waits until scrolled into view before running /api/v0/query in spend mode", async () => {
  const { show } = stubHasShown({ hasShown: false });
  let queryCalls = 0;
  let requested: unknown;

  server.use(
    figuresHandler(
      spendAnswer([
        { speed: "standard", kind: "metered", dollars: 30 },
        { speed: "fast", kind: "metered", dollars: 10 },
      ]),
      tokensAnswer([
        { kind: "cache_read", speed: "standard", tokens: 90_000 },
        { kind: "input_uncached", speed: "standard", tokens: 5_000 },
        { kind: "output", speed: "fast", tokens: 5_000 },
      ]),
    ),
    http.post(`*${getRunQueryUrl()}`, async ({ request }) => {
      queryCalls += 1;
      requested = await request.json();
      return HttpResponse.json(tokenTypeQueryResult([["metered", 5, 5, 10, 20, 45, 2, 0]]));
    }),
  );

  await renderComposition("spend");

  // Speed renders immediately from useHomeFigures while token-type costs stay idle before scroll.
  const speedList = await screen.findByRole("list", { name: "Cost by speed" });
  expect(within(speedList).getByText("Standard")).toBeTruthy();
  expect(within(speedList).getByText("Fast")).toBeTruthy();
  expect(queryCalls).toBe(0);
  expect(screen.getByText("Loading Cost by token type")).toBeTruthy();

  act(() => {
    show();
  });

  const tokenTypeList = await screen.findByRole("list", { name: "Cost by token type" });
  expect(queryCalls).toBe(1);
  expect(requested).toMatchObject({ range_start: FROM, range_end: TO });
  expect(within(tokenTypeList).getByText("Uncached input")).toBeTruthy();
  expect(within(tokenTypeList).getByText("Output")).toBeTruthy();
  expect(screen.getByText(/90%/)).toBeTruthy();
  expect(screen.getByText(/API-price difference/)).toBeTruthy();
});

test.each([
  {
    url: "/",
    share: "80%",
    tokenRows: [
      "Uncached input≈Total at API prices, $24.0026%",
      "Cache reads≈Total at API prices, $6.007%",
      "Cache writes≈Total at API prices, $12.0013%",
      "Output≈Total at API prices, $50.0054%",
    ],
    speedRows: ["Standard≈Total at API prices, $80.0087%", "Fast≈Total at API prices, $12.0013%"],
    diffText: "≈$51.00",
  },
  {
    url: "/?basis=spent",
    share: "0%",
    tokenRows: [
      "Uncached input$4.0024%",
      "Cache reads$1.006%",
      "Cache writes$2.0012%",
      "Output$10.0059%",
    ],
    speedRows: ["Fast$12.0071%", "Standard$5.0029%"],
    diffText: "≈$8.50",
  },
  {
    url: "/?basis=plan_value",
    share: "100%",
    tokenRows: [
      "Uncached input≈Plan value, $20.0027%",
      "Cache reads≈Plan value, $5.007%",
      "Cache writes≈Plan value, $10.0013%",
      "Output≈Plan value, $40.0053%",
    ],
    speedRows: ["Standard≈Plan value, $75.00100%"],
    diffText: "≈$42.50",
  },
])(
  "follows the top bar cost basis at $url for token types, speed and API-price difference",
  async ({ url, share, tokenRows, speedRows, diffText }) => {
    stubHasShown({ hasShown: true });
    server.use(
      figuresHandler(
        spendAnswer([
          { speed: "standard", kind: "metered", dollars: 5 },
          { speed: "fast", kind: "metered", dollars: 12 },
          { speed: "standard", kind: "included", dollars: 75 },
        ]),
        tokensAnswer([
          { kind: "cache_read", speed: "standard", tokens: 80_000, billing: "included" },
          { kind: "input_uncached", speed: "standard", tokens: 10_000 },
          { kind: "output", speed: "fast", tokens: 10_000 },
        ]),
      ),
      getRunQueryMockHandler(
        tokenTypeQueryResult([
          ["metered", 4, 1, 2, 10, 9, 0.5, 0],
          ["included", 20, 5, 10, 40, 45, 2.5, 0],
        ]),
      ),
    );

    await renderComposition("spend", url);

    const tokenList = await screen.findByRole("list", { name: "Cost by token type" });
    expect(
      within(tokenList)
        .getAllByRole("listitem")
        .map((item) => item.textContent),
    ).toEqual(tokenRows);

    const speedList = screen.getByRole("list", { name: "Cost by speed" });
    expect(
      within(speedList)
        .getAllByRole("listitem")
        .map((item) => item.textContent),
    ).toEqual(speedRows);

    expect(screen.getByText(diffText)).toBeTruthy();
    expect(tokenList.closest("section")?.querySelector("footer")?.textContent).toContain(
      `Cache reads ${share} of processed`,
    );
  },
);

test("renders all processed tokens by type and new tokens by speed in tokens mode without calling /api/v0/query", async () => {
  stubHasShown({ hasShown: true });
  let queryCalls = 0;

  server.use(
    figuresHandler(
      spendAnswer([]),
      tokensAnswer([
        { kind: "cache_read", speed: "standard", tokens: 800_000 },
        { kind: "input_uncached", speed: "standard", tokens: 50_000 },
        { kind: "cache_write_5m", speed: "fast", tokens: 100_000 },
        { kind: "output", speed: null, tokens: 50_000 },
      ]),
    ),
    http.post(`*${getRunQueryUrl()}`, () => {
      queryCalls += 1;
      return HttpResponse.json(tokenTypeQueryResult([]));
    }),
  );

  await renderComposition("tokens");

  const tokenList = await screen.findByRole("list", { name: "Tokens by type" });
  expect(within(tokenList).getByText("800K")).toBeTruthy();
  expect(within(tokenList).getByText("80%")).toBeTruthy();

  // New tokens exclude the 800K cache reads, leaving 100K Fast (50%), 50K Standard (25%), 50K Unassigned (25%).
  const speedList = screen.getByRole("list", { name: "Tokens by speed" });
  expect(within(speedList).getByText("Fast")).toBeTruthy();
  expect(within(speedList).getByText("50%")).toBeTruthy();
  expect(within(speedList).getByText("Unassigned")).toBeTruthy();

  expect(screen.getByText(/800K \/ 1M/).closest("section")).toBe(tokenList.closest("section"));
  expect(screen.queryByText(/API-price difference/)).toBeNull();
  expect(queryCalls).toBe(0);
});

test("withholds the API-price difference when unpriced cache lines are present", async () => {
  stubHasShown({ hasShown: true });
  server.use(
    figuresHandler(
      spendAnswer([{ speed: "standard", kind: "metered", dollars: 20 }]),
      tokensAnswer([
        { kind: "cache_read", speed: "standard", tokens: 70_000 },
        { kind: "output", speed: "standard", tokens: 30_000 },
      ]),
    ),
    getRunQueryMockHandler(tokenTypeQueryResult([["metered", 4, 2, 4, 10, 18, 1, 2]])),
  );

  await renderComposition("spend");

  await screen.findByRole("list", { name: "Cost by token type" });
  expect(screen.getByText(/70K \/ 100K/)).toBeTruthy();
  expect(screen.queryByText(/API-price difference/)).toBeNull();
});

test("shows the empty-basis message when spend exists only outside the selected basis", async () => {
  stubHasShown({ hasShown: true });
  server.use(
    figuresHandler(
      spendAnswer([{ speed: "standard", kind: "included", dollars: 40 }]),
      tokensAnswer([{ kind: "output", speed: "standard", tokens: 5_000 }]),
    ),
    getRunQueryMockHandler(tokenTypeQueryResult([["included", 10, 5, 5, 20, 45, 1, 0]])),
  );

  await renderComposition("spend", "/?basis=spent");

  const messages = await screen.findAllByText("No money spent in this range");
  expect(messages).toHaveLength(2);
});

test("keeps speed visible and lets the user retry when token-type SQL fails", async () => {
  stubHasShown({ hasShown: true });
  let attempts = 0;

  server.use(
    figuresHandler(
      spendAnswer([{ speed: "standard", kind: "metered", dollars: 20 }]),
      tokensAnswer([
        { kind: "cache_read", speed: "standard", tokens: 50_000 },
        { kind: "output", speed: "standard", tokens: 50_000 },
      ]),
    ),
    http.post(`*${getRunQueryUrl()}`, () => {
      attempts += 1;
      if (attempts === 1) {
        return HttpResponse.json(
          { type: "/problems/busy", title: "Busy", status: 503, detail: "busy" },
          { status: 503 },
        );
      }
      return HttpResponse.json(tokenTypeQueryResult([["metered", 4, 2, 4, 10, 18, 1, 0]]));
    }),
  );

  await renderComposition("spend");

  // Speed stays loaded while token-type costs shows its error row and Retry button.
  const speedList = await screen.findByRole("list", { name: "Cost by speed" });
  expect(within(speedList).getByText("Standard")).toBeTruthy();

  const retryButton = await screen.findByRole("button", { name: "Retry" });
  fireEvent.click(retryButton);

  const tokenList = await screen.findByRole("list", { name: "Cost by token type" });
  expect(within(tokenList).getByText("Output")).toBeTruthy();
  expect(attempts).toBe(2);
});

test("shows empty messages when a range has no spend or no tokens", async () => {
  stubHasShown({ hasShown: true });
  server.use(
    figuresHandler(spendAnswer([]), tokensAnswer([])),
    getRunQueryMockHandler(tokenTypeQueryResult([])),
  );

  await renderComposition("spend");
  expect(await screen.findAllByText("No spend in this range")).toHaveLength(2);

  cleanup();
  await renderComposition("tokens");
  expect(await screen.findAllByText("No tokens in this range")).toHaveLength(2);
  expect(document.querySelector("footer")).toBeNull();
});

test("rolling token costs keep their own cache counts until a failed refresh recovers", async () => {
  stubHasShown({ hasShown: true });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const spend = spendAnswer([{ speed: "standard", kind: "metered", dollars: 10 }]);
  const tokens = tokensAnswer([{ kind: "cache_read", speed: "standard", tokens: 900 }]);
  server.use(
    figuresHandler(spend, tokens),
    getRunQueryMockHandler(tokenTypeQueryResult([["metered", 0, 10, 0, 0, 20, 0, 0]])),
  );
  await renderComposition("spend", "/", client);
  const amounts = () => screen.getByRole("list", { name: "Cost by token type" }).textContent;
  await screen.findByText(/900 \/ 900/);
  expect(amounts()).toContain("$10.00");

  const to = "2026-11-10T00:01:00Z";
  const nextSpend = spendAnswer([{ speed: "fast", kind: "metered", dollars: 12 }]);
  const nextTokens = tokensAnswer([{ kind: "cache_read", speed: "standard", tokens: 950 }]);
  let release = () => {};
  const released = new Promise<void>((resolve) => {
    release = resolve;
  });
  server.use(
    figuresHandler({ ...nextSpend, to }, { ...nextTokens, to }),
    http.post(`*${getRunQueryUrl()}`, async () => {
      await released;
      return HttpResponse.json({ title: "Read failed", status: 500 }, { status: 500 });
    }),
  );
  await client.invalidateQueries();
  await screen.findByText("Fast");
  expect(amounts()).toContain("$10.00");
  expect(screen.getByText(/900 \/ 900/)).toBeTruthy();
  release();
  fireEvent.click(await screen.findByRole("button", { name: /Showing data from/ }));
  expect(amounts()).toContain("$10.00");
  expect(screen.getByText(/900 \/ 900/)).toBeTruthy();

  server.use(getRunQueryMockHandler(tokenTypeQueryResult([["metered", 0, 12, 0, 0, 24, 0, 0]])));
  fireEvent.click(await screen.findByRole("button", { name: "Retry" }));
  await screen.findByText(/950 \/ 950/);
  expect(amounts()).toContain("$12.00");
  expect(screen.queryByRole("button", { name: /Showing data from/ })).toBeNull();
});
