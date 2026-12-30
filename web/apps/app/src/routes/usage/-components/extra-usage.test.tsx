import { getMetricUrl } from "@scry/api/endpoints/metrics/metrics";
import { getMetricMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import { getExtraUsageMockHandler } from "@scry/api/endpoints/quota/quota.msw";
import type { ExtraUsage as ExtraUsageAnswer, MetricResponse } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { isDueForLiveRefresh } from "#/lib/slow-read";
import { ExtraUsage } from "./extra-usage";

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

const READING_HOUR = "2026-11-09T18:00:00Z";
const STATE_FIELDS = {
  is_spend_limit_reached: false,
  is_user_disabled: false,
  monthly_limit_cents: null,
  currency: "USD",
  fetched_at: "2026-11-11T12:00:00Z",
};

/** Account `acct-a`'s extra-usage counter, last read in the hour from `READING_HOUR` at $12.34. */
const HISTORY: MetricResponse = {
  metric: "quota.extra_usage_spent",
  from: READING_HOUR,
  to: "2026-11-09T19:00:00Z",
  bucket: { count: 1, unit: "hour", time_zone: "UTC" },
  dimensions: ["harness", "account", "email", "billing_kind"],
  values: [
    { name: "spent", description: "", unit: "nano_usd", is_additive: false, empty_bucket: "gap" },
  ],
  series: [
    {
      dimensions: ["claude-code", "acct-a", "a@example.com", "overflow"],
      points: [{ start: READING_HOUR, samples: 1, values: [12.34e9] }],
    },
  ],
  next_page_token: null,
};

/** `acct-a` off since 19:22 UTC by its organisation; `acct-b`, with no counter, off by its user through every reading. */
const STATES: ExtraUsageAnswer = {
  accounts: [
    {
      ...STATE_FIELDS,
      account: "acct-a",
      is_enabled: false,
      disabled_reason: "org_level_disabled_until",
      since: "2026-11-09T19:22:00Z",
    },
    {
      ...STATE_FIELDS,
      account: "acct-b",
      is_enabled: false,
      disabled_reason: null,
      is_user_disabled: true,
      since: null,
    },
  ],
  readings_days: 30,
};

function desktopPanel(client: QueryClient, { hasShown }: { hasShown: boolean }) {
  return (
    <QueryClientProvider client={client}>
      <ExtraUsage
        at={{ nowMs: Date.parse(READING_HOUR), timeZone: "UTC" }}
        timeZone="UTC"
        isPageStale={false}
        hasShown={hasShown}
        isPageReady
      />
    </QueryClientProvider>
  );
}

test("desktop preloads the counter once, then live refresh waits for the panel", async () => {
  let reads = 0;
  server.use(
    getMetricMockHandler(() => {
      reads += 1;
      return HISTORY;
    }),
    getExtraUsageMockHandler(STATES),
  );
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const tick = () =>
    client.invalidateQueries({
      predicate: (query) => isDueForLiveRefresh(query, Date.now(), { isSlowPage: false }),
    });
  const { rerender } = render(desktopPanel(client, { hasShown: false }));
  await waitFor(() => {
    expect(reads).toBe(1);
    expect(client.isFetching()).toBe(0);
  });
  await act(tick);
  expect(reads).toBe(1);
  await act(() => client.invalidateQueries());
  expect(reads).toBe(2);

  // With Query's default stale time of zero, the first view needs a fresh reading.
  rerender(desktopPanel(client, { hasShown: true }));
  await screen.findByRole("table", { name: "Extra usage by account" });
  await waitFor(() => expect(reads).toBe(3));
  await act(tick);
  expect(reads).toBe(4);
});

test.each(["preload", "refresh"])(
  "a failed desktop %s waits for the panel to appear, then retries",
  async (failure) => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const path = getMetricUrl(HISTORY.metric, { from: HISTORY.from, to: HISTORY.to }).split("?")[0];
    const failedRead = failure === "preload" ? 1 : 2;
    let reads = 0;
    server.use(
      http.get(`*${path}`, () => {
        reads += 1;
        return reads === failedRead ? HttpResponse.error() : HttpResponse.json(HISTORY);
      }),
      getExtraUsageMockHandler(STATES),
    );

    const { rerender } = render(desktopPanel(client, { hasShown: false }));
    await waitFor(() => {
      expect(reads).toBe(1);
      expect(client.isFetching()).toBe(0);
    });
    if (failure === "refresh") await act(() => client.invalidateQueries());

    // Active failures also mark the time picker stale, even while the panel is hidden.
    expect(client.getQueryCache().findAll({ type: "active" })).toHaveLength(0);
    rerender(desktopPanel(client, { hasShown: true }));
    await screen.findByRole("table", { name: "Extra usage by account" });
    await waitFor(() => expect(reads).toBe(failedRead + 1));
    expect(screen.queryByRole("alert")).toBeNull();
  },
);

test("an account that is off says since when and why, instead of when its counter was last read", async () => {
  server.use(getMetricMockHandler(HISTORY), getExtraUsageMockHandler(STATES));
  render(
    <QueryClientProvider client={new QueryClient()}>
      <ExtraUsage
        at={{ nowMs: Date.parse("2026-11-11T12:00:00Z"), timeZone: "UTC" }}
        timeZone="America/Los_Angeles"
        isPageStale={false}
        hasShown
        isPageReady
      />
    </QueryClientProvider>,
  );

  // An off account's note is a warning icon beside its name, whose label says since when and why.
  await screen.findByRole("button", {
    name: "Extra usage off since Nov 9, 11:22 (organisation limit)",
  });
  screen.getByRole("button", {
    name: "Extra usage off for at least 30 days (switched off by its user)",
  });
  expect(screen.getByText("a@example.com")).toBeDefined();
  expect(screen.queryByRole("button", { name: /^No reading since/u })).toBeNull();
});

test("the bars' scale covers the accounts that draw one, not a stale account's old reading", async () => {
  const freshMs = Math.floor(Date.now() / 3_600_000) * 3_600_000;
  const at = (hour: number) => new Date(freshMs + (hour - 3) * 3_600_000).toISOString();
  // Hours 0 to 3, every one in each series: `acct-a` last read in hour 0 at $500, `acct-b` in hour 3 at $50.
  const points = (reading: { hour: number; nanoUsd: number }) =>
    [0, 1, 2, 3].map((hour) =>
      hour === reading.hour
        ? { start: at(hour), samples: 1, values: [reading.nanoUsd] }
        : { start: at(hour), samples: 0, values: [null] },
    );
  const history: MetricResponse = {
    ...HISTORY,
    from: at(0),
    to: at(4),
    series: [
      {
        dimensions: ["claude-code", "acct-a", "a@example.com", "overflow"],
        points: points({ hour: 0, nanoUsd: 500e9 }),
      },
      {
        dimensions: ["claude-code", "acct-b", "b@example.com", "overflow"],
        points: points({ hour: 3, nanoUsd: 50e9 }),
      },
    ],
  };
  server.use(
    getMetricMockHandler(history),
    getExtraUsageMockHandler({ accounts: [], readings_days: 30 }),
  );
  const { container } = render(
    <QueryClientProvider client={new QueryClient()}>
      <ExtraUsage
        at={{ nowMs: Date.now(), timeZone: "UTC" }}
        timeZone="UTC"
        isPageStale={false}
        hasShown
        isPageReady
      />
    </QueryClientProvider>,
  );

  await screen.findByText("b@example.com");
  const bars = container.querySelectorAll<HTMLElement>("[style*='--w']");
  expect(bars).toHaveLength(1);
  expect(bars[0]?.style.getPropertyValue("--w")).toBe("100%");
});
