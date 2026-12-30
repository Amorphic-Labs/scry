import { getRunQueryMockHandler } from "@scry/api/endpoints/monitors/monitors.msw";
import type {
  QueryRequest,
  QueryResult,
  MetricResponse,
  RouteHint,
  WindowOutlookOutput,
} from "@scry/api/model";
import { getRouteHintUrl } from "@scry/api/endpoints/quota/quota";
import { getRouteHintMockHandler } from "@scry/api/endpoints/quota/quota.msw";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { stubHasShown } from "#/lib/has-shown-stub";
import { HOUR_MS, MINUTE_MS } from "#/lib/time-range";
import { renderInRouter } from "#/test-router";
import { QuotaBlock } from "./quota-block";

const server = setupServer(getRunQueryMockHandler(() => historyResponse([])));

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.useRealTimers();
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

const NOW_MS = Date.parse("2026-11-05T12:00:00Z");
const NANO_USD = 1e9;

function windowOutlook(
  name: string,
  usedPercent: number | null,
  resetsInHours: number | null,
): WindowOutlookOutput {
  return {
    window: name,
    used_percent: usedPercent,
    tightness: {
      kind: "lasts",
      runway_hours: null,
      resets_at:
        resetsInHours === null ? null : new Date(NOW_MS + resetsInHours * HOUR_MS).toISOString(),
    },
  };
}

function renderQuota(url = "/") {
  return renderInRouter(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <QuotaBlock timeZone="UTC" />
    </QueryClientProvider>,
    url,
  );
}

function historyResponse(periods: Array<[number, number, number]>): QueryResult {
  return {
    columns: ["quota_periods"],
    column_types: ["Array(Tuple(Int64, Int64, Nullable(Float64), Int64))"],
    rows: [[periods.map(([first, reset, used]) => [first, reset, used, first])]],
    is_truncated: false,
    read: { rows_read: periods.length, bytes_read: 0, elapsed_ms: 1 },
  };
}

function modelSpendResponse(
  from: string,
  to: string,
  rows: ReadonlyArray<{
    readonly account: string | null;
    readonly harness: string;
    readonly model: string | null;
    readonly billingKind: string;
    readonly dollars: number;
  }>,
): MetricResponse {
  return {
    metric: "usage.cost_estimated",
    from,
    to,
    bucket: null,
    dimensions: ["account", "harness", "model", "billing_kind"],
    values: [
      {
        name: "cost_estimated",
        description: "",
        unit: "nano_usd",
        is_additive: true,
        empty_bucket: "zero",
      },
    ],
    series: rows.map((row) => ({
      dimensions: [row.account, row.harness, row.model, row.billingKind],
      points: [{ start: from, samples: 1, values: [row.dollars * NANO_USD] }],
    })),
    next_page_token: null,
  };
}

test("shows harness and account label even for a single account, with Usage link and no lazy reads until expanded", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);
  const metricRequests: string[] = [];

  const fiveHour = windowOutlook("five_hour", 62, 2.5);
  const hint: RouteHint = {
    options: [
      {
        harness: "codex",
        account: "0123456789abcdef",
        email: null,
        tightest: fiveHour,
        windows: [fiveHour, windowOutlook("seven_day", 30, 72)],
        reason: "",
      },
    ],
    readings_days: 8,
  };
  server.use(
    getRouteHintMockHandler(hint),
    getRunQueryMockHandler(() => {
      metricRequests.push("periods");
      return historyResponse([]);
    }),
    http.get("*/api/v0/metrics/:metric", ({ params }) => {
      metricRequests.push(String(params["metric"]));
      return HttpResponse.json({});
    }),
  );

  await renderQuota();

  const table = await screen.findByRole("table", { name: "Quota windows" });
  expect(screen.getByRole("heading", { name: "Quota" })).toBeDefined();
  const usageLink = screen.getByRole("link", { name: "Usage" });
  expect(usageLink.getAttribute("href")).toBe("/usage#quota");

  // Single account still shows both harness name and short 8-char account ID.
  expect(within(table).getByText("Codex")).toBeDefined();
  expect(within(table).getByText("01234567")).toBeDefined();
  expect(within(table).getByText("ahead of pace")).toBeDefined();
  expect(within(table).getByText("within pace")).toBeDefined();
  expect(within(table).getByRole("meter", { name: "Codex (01234567) 5-hour" })).toBeDefined();

  // Strictly lazy: zero metric requests fire while every window is collapsed.
  expect(metricRequests).toEqual([]);
});

test.each([
  {
    url: "/",
    label: "Total (API prices)",
    expectedModels: ["Opus 5.5", "Sonnet 5.5"],
    expectedText: ["$15.00", "$4.00"],
  },
  {
    url: "/?basis=spent",
    label: "Spent",
    expectedModels: ["Sonnet 5.5", "Opus 5.5"],
    expectedText: ["$4.00", "$3.00"],
  },
  {
    url: "/?basis=plan_value",
    label: "Plan value",
    expectedModels: ["Opus 5.5"],
    expectedText: ["$12.00"],
  },
])(
  "expanding a window at $url lazily loads last 3 earlier periods and current-window model breakdown on the global basis",
  async ({ url, label, expectedModels, expectedText }) => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(NOW_MS);

    const requested: Array<{ metric: string; search: URLSearchParams }> = [];
    // Resets in 2 hours (14:00Z), so nominal start is 09:00Z.
    const fiveHour = windowOutlook("five_hour", 65, 2);
    const histories: QueryRequest[] = [];
    server.use(
      getRunQueryMockHandler(async ({ request }) => {
        histories.push(await request.json());
        const at = (hoursAgo: number) => NOW_MS - hoursAgo * HOUR_MS;
        return historyResponse([
          [at(25), at(24), 19],
          [at(19), at(18), 41],
          [at(13), at(12), 54],
          [at(7), at(6), 88],
          [at(1), at(-2), 65],
        ]);
      }),
      getRouteHintMockHandler({
        options: [
          {
            harness: "claude-code",
            account: "acct-alpha",
            email: "dev@example.com",
            tightest: fiveHour,
            windows: [fiveHour],
            reason: "",
          },
        ],
        readings_days: 8,
      }),
      http.get("*/api/v0/metrics/:metric", ({ params, request }) => {
        const metric = String(params["metric"]);
        const search = new URL(request.url).searchParams;
        requested.push({ metric, search });

        if (metric === "usage.cost_estimated") {
          return HttpResponse.json(
            modelSpendResponse(search.get("from") ?? "", search.get("to") ?? "", [
              {
                account: "acct-alpha",
                harness: "claude-code",
                model: "claude-opus-5-5",
                billingKind: "included",
                dollars: 12,
              },
              {
                account: "acct-alpha",
                harness: "claude-code",
                model: "claude-opus-5-5",
                billingKind: "overflow",
                dollars: 3,
              },
              {
                account: "acct-alpha",
                harness: "claude-code",
                model: "claude-sonnet-5-5",
                billingKind: "metered",
                dollars: 4,
              },
              // Null account row must never be attributed.
              {
                account: null,
                harness: "claude-code",
                model: "claude-haiku-5-5",
                billingKind: "metered",
                dollars: 99,
              },
            ]),
          );
        }

        return HttpResponse.json({}, { status: 404 });
      }),
    );

    await renderQuota(url);

    const toggle = await screen.findByRole("button", {
      name: "5-hour, Claude Code dev@example.com",
    });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(requested).toHaveLength(0);
    expect(histories).toHaveLength(0);

    // Expand via click (keyboard Enter/Space triggers the native button's click).
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");

    const periodsSection = await screen.findByRole("region", { name: "Previous periods" });
    expect(within(periodsSection).getByText("Quota used at last reading")).toBeDefined();
    await within(periodsSection).findByText("88%");
    expect(histories).toHaveLength(1);
    const query = histories[0]?.query;
    expect(query?.source === "sql" && query.sql).toContain("argMax(used, at)");
    expect(query).toMatchObject({
      parameters: [
        { name: "harness", value: "claude-code" },
        { name: "window_name", value: "five_hour" },
        { name: "login_id", value: "acct-alpha" },
      ],
    });
    expect(within(periodsSection).getByText("54%")).toBeDefined();
    expect(within(periodsSection).getByText("41%")).toBeDefined();
    // 4th earlier period (19%) and current period (65%) are not listed as earlier periods.
    expect(within(periodsSection).queryByText("19%")).toBeNull();
    expect(within(periodsSection).queryByText("65%")).toBeNull();

    const modelsSection = screen.getByRole("region", { name: "Models in current window" });
    expect(modelsSection.textContent).toContain(`${label} since`);
    await Promise.all(
      expectedModels.map(async (model) => {
        expect(await within(modelsSection).findByText(model)).toBeDefined();
      }),
    );
    for (const amount of expectedText) {
      expect(modelsSection.textContent).toContain(amount);
    }
    // Missing-account Haiku row is never attributed, and no quota % is inferred from dollars.
    expect(within(modelsSection).queryByText("Haiku 5.5")).toBeNull();
    expect(modelsSection.textContent).not.toContain("%");

    // Verify usage.cost_estimated queried since nominal start (09:00Z) with exact dimensions & filters.
    const modelRead = requested.find((call) => call.metric === "usage.cost_estimated");
    expect(modelRead?.search.get("from")).toBe("2026-11-05T09:00:00.000Z");
    expect(modelRead?.search.get("to")).toBe("2026-11-05T12:00:00.000Z");
    expect(modelRead?.search.getAll("group_by")).toEqual([
      "account",
      "harness",
      "model",
      "billing_kind",
    ]);
    expect(modelRead?.search.getAll("filter")).toEqual([
      "harness:claude-code",
      "account:acct-alpha",
    ]);

    // Collapsing hides the detail region again.
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("region", { name: "Previous periods" })).toBeNull();
  },
);

test("an expanded row refreshes model costs each minute and earlier periods at rollover", async () => {
  vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
  vi.setSystemTime(NOW_MS);
  let outlook = windowOutlook("five_hour", 65, 2);
  const modelEnds: string[] = [];
  const history: Request[] = [];
  server.use(
    getRunQueryMockHandler(({ request }) => {
      history.push(request);
      return historyResponse([]);
    }),
    getRouteHintMockHandler(() => ({
      options: [
        {
          harness: "codex",
          account: "acct-alpha",
          email: "dev@example.com",
          tightest: outlook,
          windows: [outlook],
          reason: "",
        },
      ],
      readings_days: 8,
    })),
    http.get("*/api/v0/metrics/:metric", ({ request }) => {
      const search = new URL(request.url).searchParams;
      const to = search.get("to") ?? "";
      modelEnds.push(to);
      return HttpResponse.json(modelSpendResponse(search.get("from") ?? "", to, []));
    }),
  );

  await renderQuota();
  const toggle = await screen.findByRole("button", { name: "5-hour, Codex dev@example.com" });
  fireEvent.click(toggle);
  await waitFor(() => expect(modelEnds).toHaveLength(1));
  const tick = async () => {
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MINUTE_MS);
    });
  };
  await tick();
  await waitFor(() => expect(modelEnds.at(-1)).toBe(new Date(NOW_MS + MINUTE_MS).toISOString()));
  expect(history).toHaveLength(1);

  outlook = windowOutlook("five_hour", 1, 5);
  await tick();
  await waitFor(() => expect(history).toHaveLength(2));
  fireEvent.click(toggle);
  const calls = modelEnds.length;
  await tick();
  expect(modelEnds).toHaveLength(calls);
});

test("a login with a missing account never queries or attributes model spend", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);

  const metricsRequested: string[] = [];
  const fiveHour = windowOutlook("five_hour", 40, 2);
  server.use(
    getRouteHintMockHandler({
      options: [
        {
          harness: "claude-code",
          account: null,
          email: null,
          tightest: fiveHour,
          windows: [fiveHour],
          reason: "",
        },
      ],
      readings_days: 8,
    }),
    http.get("*/api/v0/metrics/:metric", ({ params }) => {
      const metric = String(params["metric"]);
      metricsRequested.push(metric);
      return HttpResponse.json({}, { status: 500 });
    }),
  );

  await renderQuota();
  expect(await screen.findByText("Account unknown")).toBeDefined();

  const toggle = screen.getByRole("button", { name: "5-hour, Claude Code Account unknown" });
  fireEvent.click(toggle);

  expect(await screen.findByText("Account unknown — model cost not attributed")).toBeDefined();
  await screen.findByText("No earlier periods in the last 14 days");
  expect(metricsRequested).not.toContain("usage.cost_estimated");
});

test("preserves route-hint error handling and allows retrying failed expanded reads", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);

  server.use(
    http.get(`*${getRouteHintUrl()}`, () =>
      HttpResponse.json({ title: "Database busy", status: 503 }, { status: 503 }),
    ),
  );

  await renderQuota();
  expect(await screen.findByRole("alert")).toBeDefined();
  expect(screen.getByRole("button", { name: "Retry" })).toBeDefined();

  // Now let route hint succeed and fail only the expanded model breakdown read.
  const fiveHour = windowOutlook("five_hour", 50, 2);
  let failModels = true;
  server.use(
    getRouteHintMockHandler({
      options: [
        {
          harness: "claude-code",
          account: "acct-1",
          email: "a@example.com",
          tightest: fiveHour,
          windows: [fiveHour],
          reason: "",
        },
      ],
      readings_days: 8,
    }),
    http.get("*/api/v0/metrics/:metric", ({ params, request }) => {
      const metric = String(params["metric"]);
      if (metric === "usage.cost_estimated") {
        if (failModels) {
          failModels = false;
          return HttpResponse.json({ title: "Internal error", status: 500 }, { status: 500 });
        }
        const search = new URL(request.url).searchParams;
        return HttpResponse.json(
          modelSpendResponse(search.get("from") ?? "", search.get("to") ?? "", [
            {
              account: "acct-1",
              harness: "claude-code",
              model: "claude-sonnet-5-5",
              billingKind: "metered",
              dollars: 2.5,
            },
          ]),
        );
      }
      return HttpResponse.json({}, { status: 404 });
    }),
  );

  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  const toggle = await screen.findByRole("button", { name: "5-hour, Claude Code a@example.com" });
  fireEvent.click(toggle);

  const modelsSection = await screen.findByRole("region", { name: "Models in current window" });
  const retryButton = await within(modelsSection).findByRole("button", { name: "Retry" });
  fireEvent.click(retryButton);
  expect(await within(modelsSection).findByText("Sonnet 5.5")).toBeDefined();
});

test("defers the route-hint read on narrow screens until the panel scrolls into view", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);

  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("max-width"),
    media: query,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    addListener: vi.fn(),
    removeListener: vi.fn(),
    dispatchEvent: vi.fn(),
    onchange: null,
  }));
  const { show } = stubHasShown({ hasShown: false });

  let reads = 0;
  const fiveHour = windowOutlook("five_hour", 25, 3);
  server.use(
    http.get(`*${getRouteHintUrl()}`, () => {
      reads += 1;
      return HttpResponse.json({
        options: [
          {
            harness: "codex",
            account: "acct-narrow",
            email: "narrow@example.com",
            tightest: fiveHour,
            windows: [fiveHour],
            reason: "",
          },
        ],
        readings_days: 8,
      });
    }),
  );

  await renderQuota();
  expect(reads).toBe(0);

  show();
  await waitFor(() => expect(reads).toBe(1));
  expect(await screen.findByText("narrow@example.com")).toBeDefined();
});

test("keeps multiple accounts separate and expands only the tapped window row", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);

  const requestedFilters: string[][] = [];
  const historyRequests: QueryRequest[] = [];
  const fiveHourA = windowOutlook("five_hour", 30, 2);
  const fiveHourB = windowOutlook("five_hour", 80, 3);
  server.use(
    getRunQueryMockHandler(async ({ request }) => {
      historyRequests.push(await request.json());
      return historyResponse([]);
    }),
    getRouteHintMockHandler({
      options: [
        {
          harness: "claude-code",
          account: "acct-a",
          email: "alice@example.com",
          tightest: fiveHourA,
          windows: [fiveHourA],
          reason: "",
        },
        {
          harness: "claude-code",
          account: "acct-b",
          email: "bob@example.com",
          tightest: fiveHourB,
          windows: [fiveHourB],
          reason: "",
        },
      ],
      readings_days: 8,
    }),
    http.get("*/api/v0/metrics/:metric", ({ request }) => {
      const search = new URL(request.url).searchParams;
      requestedFilters.push(search.getAll("filter"));
      return HttpResponse.json(
        modelSpendResponse(search.get("from") ?? "", search.get("to") ?? "", []),
      );
    }),
  );

  await renderQuota();
  expect(await screen.findByText("alice@example.com")).toBeDefined();
  expect(screen.getByText("bob@example.com")).toBeDefined();

  // Tapping the meter cell of Bob's row opens only Bob's window via TableRow's stretched button.
  fireEvent.click(screen.getByRole("meter", { name: "Claude Code (bob@example.com) 5-hour" }));
  expect(
    screen
      .getByRole("button", { name: "5-hour, Claude Code bob@example.com" })
      .getAttribute("aria-expanded"),
  ).toBe("true");
  expect(
    screen
      .getByRole("button", { name: "5-hour, Claude Code alice@example.com" })
      .getAttribute("aria-expanded"),
  ).toBe("false");

  await screen.findByText("No earlier periods in the last 14 days");
  expect(historyRequests).toHaveLength(1);
  const query = historyRequests[0]?.query;
  expect(query?.source === "sql" && query.parameters).toContainEqual({
    name: "login_id",
    type: "String",
    value: "acct-b",
    default: "",
  });
  expect(requestedFilters.every((filters) => filters.includes("account:acct-b"))).toBe(true);
});
