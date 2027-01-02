import { getUsageFiguresMockHandler } from "@scry/api/endpoints/usage-cost/usage-cost.msw";
import type { MetricResponse } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { DEFAULT_WINDOW } from "#/lib/time-range";
import { renderInRouter } from "#/test-router";
import { prefetchHomeZoned } from "./home-queries";
import { SpendTrack } from "./spend-track";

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

const FROM = "2026-11-03T00:00:00Z";
const START_MS = Date.parse(FROM);
const DAY_MS = 86_400_000;

type SpendRows = ReadonlyArray<{ readonly kind: string; readonly dollars: readonly number[] }>;

/** A spend answer of one series per billing kind, `dollars` per day over two days. */
function spendAnswer(rows: SpendRows, { isBucketed }: { isBucketed: boolean }): MetricResponse {
  return {
    metric: "usage.cost_estimated",
    from: FROM,
    to: "2026-11-05T00:00:00Z",
    bucket: isBucketed ? { count: 1, unit: "day", time_zone: "UTC" } : null,
    dimensions: ["billing_kind"],
    values: [
      {
        name: "cost_estimated",
        description: "",
        unit: "nano_usd",
        is_additive: true,
        empty_bucket: "zero",
      },
    ],
    series: rows.map(({ kind, dollars }) => ({
      dimensions: [kind],
      points: (isBucketed ? dollars : [dollars.reduce((sum, value) => sum + value, 0)]).map(
        (value, index) => ({
          start: new Date(START_MS + index * DAY_MS).toISOString(),
          samples: 1,
          values: [value * 1e9],
        }),
      ),
    })),
    next_page_token: null,
  };
}

async function renderTrack(
  rows: SpendRows,
  url: string,
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } }),
) {
  const total = spendAnswer(rows, { isBucketed: false });
  server.use(
    getUsageFiguresMockHandler({
      figures: [
        {
          metric: "usage.cost_estimated",
          current: {
            total,
            buckets: spendAnswer(rows, { isBucketed: true }),
            headline: total,
            groupings: null,
          },
          compared: null,
        },
      ],
      table: "1",
      first_line_at: null,
    }),
  );
  await renderInRouter(
    <QueryClientProvider client={client}>
      <SpendTrack
        metric="spend"
        group="model"
        timeWindow={DEFAULT_WINDOW}
        nowMs={Date.now()}
        timeZone="UTC"
        span={{ startMs: START_MS, durationMs: 2 * DAY_MS }}
        actions={<button type="button">By model</button>}
      />
    </QueryClientProvider>,
    url,
  );
}

test("a failed figures preload keeps the trend heading and waits for Retry", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  server.use(http.get("*/api/v0/usage/figures", () => new HttpResponse(null, { status: 500 })));
  prefetchHomeZoned(client, DEFAULT_WINDOW, Date.now(), "UTC");
  await waitFor(() => expect(client.isFetching()).toBe(0));

  await renderTrack([{ kind: "metered", dollars: [1, 2] }], "/", client);
  const alert = await screen.findByRole("alert");
  expect(screen.getByRole("heading", { name: "Money over time" })).toBeDefined();
  expect(screen.getByRole("button", { name: "By model" })).toBeDefined();
  expect(client.isFetching()).toBe(0);

  fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
  await screen.findByText("1-day buckets");
  expect(screen.queryByRole("alert")).toBeNull();
});

test("a range of plan usage alone keeps Money over time and says nothing was spent, under Spent", async () => {
  await renderTrack([{ kind: "included", dollars: [3, 4] }], "/?basis=spent");

  await screen.findByText("No money spent in this range");
  expect(screen.getByRole("heading", { name: "Money over time" })).toBeDefined();
});

test("the money chart names the interval from the response", async () => {
  await renderTrack([{ kind: "metered", dollars: [1, 2] }], "/");
  await screen.findByText("1-day buckets");
});

test("the highest labelled gridline reaches the top of the money plot", async () => {
  await renderTrack([{ kind: "metered", dollars: [1, 2] }], "/");
  const top = await screen.findByText("$2.50");
  expect(top.parentElement?.style.getPropertyValue("--y")).toBe("100%");
});

test("the key reads the basis's one line, which it can't hide", async () => {
  await renderTrack(
    [
      { kind: "metered", dollars: [1, 2] },
      { kind: "included", dollars: [3, 4] },
    ],
    "/",
  );

  const key = await screen.findByRole("list", { name: "Lines" });
  expect(
    within(key)
      .getAllByRole("listitem")
      .map((line) => line.textContent),
  ).toEqual(["Total≈$10.00"]);
  expect(within(key).queryByRole("button")).toBeNull();
});
