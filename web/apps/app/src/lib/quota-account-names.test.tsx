import { getRouteHintQueryKey, getRouteHintUrl } from "@scry/api/endpoints/quota/quota";
import { getRouteHintMockHandler } from "@scry/api/endpoints/quota/quota.msw";
import type { RouteHintOutput } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { formatGroupLabel } from "./group-label";
import { useQuotaAccountNames } from "./quota-account-names";

const server = setupServer();
const ACCOUNT_UUID = "d882a1b2-3c4d-5e6f-7a8b-9c0d1e2f3a4b";

const HINT: RouteHintOutput = {
  readings_days: 7,
  options: [
    {
      harness: "claude-code",
      account: ACCOUNT_UUID,
      email: "odile@larkspur.example",
      reason: "test",
      tightest: {
        window: "five_hour",
        used_percent: 91,
        tightness: { kind: "lasts", resets_at: null, runway_hours: null },
      },
      windows: [
        {
          window: "five_hour",
          used_percent: 91,
          tightness: { kind: "lasts", resets_at: null, runway_hours: null },
        },
      ],
    },
  ],
};

function Probe({ isEnabled }: { isEnabled: boolean }) {
  const accountNames = useQuotaAccountNames({ isEnabled });
  return (
    <p>
      {formatGroupLabel(
        [
          { dimension: "harness", value: "claude-code" },
          { dimension: "account", value: ACCOUNT_UUID },
        ],
        { accountNames },
      )}
    </p>
  );
}

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => server.close());

test("makes no quota route-hint read when disabled", () => {
  let calls = 0;
  server.use(
    getRouteHintMockHandler(() => {
      calls += 1;
      return HINT;
    }),
  );
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <Probe isEnabled={false} />
    </QueryClientProvider>,
  );

  expect(screen.getByText("Claude Code, account d882a1b2")).toBeDefined();
  expect(calls).toBe(0);
});

test("resolves account display names once enabled and reuses the shared route-hint cache", async () => {
  let calls = 0;
  server.use(
    getRouteHintMockHandler(() => {
      calls += 1;
      return HINT;
    }),
  );
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const { unmount } = render(
    <QueryClientProvider client={client}>
      <Probe isEnabled />
    </QueryClientProvider>,
  );

  await screen.findByText("Claude Code, odile@larkspur.example");
  expect(calls).toBe(1);
  expect(client.getQueryData(getRouteHintQueryKey())).toBeDefined();

  // A second consumer mounting within staleTime reuses the cached route hint without refetching.
  unmount();
  render(
    <QueryClientProvider client={client}>
      <Probe isEnabled />
    </QueryClientProvider>,
  );
  expect(screen.getByText("Claude Code, odile@larkspur.example")).toBeDefined();
  expect(calls).toBe(1);
});

test("falls back to short account identifiers when the route-hint read fails", async () => {
  let calls = 0;
  server.use(
    http.get(`*${getRouteHintUrl()}`, () => {
      calls += 1;
      return HttpResponse.json({}, { status: 503 });
    }),
  );
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <Probe isEnabled />
    </QueryClientProvider>,
  );

  await waitFor(() => expect(client.getQueryState(getRouteHintQueryKey())?.status).toBe("error"));
  expect(screen.getByText("Claude Code, account d882a1b2")).toBeDefined();
  expect(calls).toBe(1);
});
