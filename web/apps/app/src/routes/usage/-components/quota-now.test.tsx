import { getRouteHintMockHandler } from "@scry/api/endpoints/quota/quota.msw";
import type { WindowOutlookOutput } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { HOUR_MS } from "#/lib/time-range";
import { QuotaNow } from "./quota-now";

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

/** A window `usedPercent` percent used, not being used up, resetting `resetsInHours` from now. */
function outlook(
  name: string,
  usedPercent: number | null,
  resetsInHours: number,
): WindowOutlookOutput {
  return {
    window: name,
    used_percent: usedPercent,
    tightness: {
      kind: "lasts",
      runway_hours: null,
      resets_at: new Date(Date.now() + resetsInHours * HOUR_MS).toISOString(),
    },
  };
}

test("lists every window with a length, a missing used share as a row, and counts what it lists", async () => {
  // Half the 5-hour window has passed, so 62% used is 12 points over even pace.
  const fiveHour = outlook("five_hour", 62, 2.5);
  server.use(
    getRouteHintMockHandler({
      options: [
        {
          harness: "codex",
          account: "a",
          email: null,
          tightest: fiveHour,
          windows: [fiveHour, outlook("seven_day", null, 72), outlook("minutes_0", 0, 1)],
          reason: "",
        },
      ],
      readings_days: 8,
    }),
  );
  render(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <QuotaNow isEnabled />
    </QueryClientProvider>,
  );

  await screen.findByText("now, 1 login, 2 windows");
  const table = screen.getByRole("table", { name: "Quota windows" });
  const rows = within(table).getAllByRole("row").slice(1);
  expect(rows.map((row) => within(row).getAllByRole("cell")[0]?.textContent)).toEqual([
    "Codex: 5-hour",
    "Codex: 7-day",
  ]);
  expect(rows[1]?.textContent).toContain("no used share in the reading");

  // The meter's hover reads its distance from even pace in points.
  const meter = within(table).getByRole("meter", { name: "Codex 5-hour" });
  fireEvent.pointerEnter(meter, { pointerType: "mouse" });
  expect(await screen.findByText("12.0 pts over")).toBeDefined();
});
