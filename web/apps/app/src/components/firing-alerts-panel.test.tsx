import {
  getGetNotificationsMockHandler,
  getSnoozeWaitMockHandler,
} from "@scry/api/endpoints/notifications/notifications.msw";
import {
  getAcknowledgeMockHandler,
  getInboxMockHandler,
  getLookedMockHandler,
} from "@scry/api/endpoints/attention/attention.msw";
import { getRouteHintQueryKey, getRouteHintUrl } from "@scry/api/endpoints/quota/quota";
import { getRouteHintMockHandler } from "@scry/api/endpoints/quota/quota.msw";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import type { RouteComponent } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import type { AlertTargetOutput, InboxItemOutput, RouteHintOutput } from "@scry/api/model";
import { SESSION, alertItem, waitItem } from "#/lib/inbox-fixtures";
import { HOUR_MS } from "#/lib/time-range";
import { FiringAlertsPanel } from "./firing-alerts-panel";

const server = setupServer(getGetNotificationsMockHandler({ destinations: [] }));

/** The six most recent alerts in the bell dropdown. */
function Notifications() {
  return <FiringAlertsPanel title="Needs action" rowLimit={6} />;
}

/** The panel as Monitors shows it, listing every alert. */
function MonitorsFiring() {
  return <FiringAlertsPanel title="Firing" rowLimit={null} />;
}

/** Renders `panel`, under a router since it links to Monitors, with the inbox holding `items`. */
function renderPanel(panel: RouteComponent, items: InboxItemOutput[]) {
  server.use(getInboxMockHandler({ items }));
  const rootRoute = createRootRoute({ component: panel });
  const router = createRouter({
    routeTree: rootRoute,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return client;
}

/** `item`, a firing alert, about `target` in place of its group. */
function aboutTarget(item: InboxItemOutput, target: AlertTargetOutput): InboxItemOutput {
  const { detail } = item;
  if (detail.kind !== "alert" || detail.alert.state.kind !== "firing") {
    throw new Error("the item is no firing alert");
  }
  const state = { ...detail.alert.state, target };
  return { ...item, detail: { ...detail, alert: { ...detail.alert, state } } };
}

/** The visible text of each row's Alert cell, top to bottom, and each row's button's name. */
async function alertCells(): Promise<Array<[string | null, string | null]>> {
  const table = await screen.findByRole("table");
  return within(table)
    .getAllByRole("row")
    .slice(1)
    .map((row) => [
      within(row).getAllByRole("cell")[0]?.textContent ?? null,
      within(row).getByRole("button").getAttribute("aria-label"),
    ]);
}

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

test.each([
  { openHours: 0.001, reads: "1 min" },
  { openHours: 3, reads: "3 h" },
  { openHours: 23.4, reads: "23 h" },
  { openHours: 23.6, reads: "1 d" },
  { openHours: 49, reads: "2 d" },
])(
  "an alert firing for $openHours hours reads $reads in Firing for",
  async ({ openHours, reads }) => {
    renderPanel(Notifications, [
      {
        ...alertItem(1, "critical"),
        opened_at: new Date(Date.now() - openHours * HOUR_MS).toISOString(),
      },
    ]);

    const row = (
      await screen.findByRole("button", {
        name: "Agent stuck, tool_call_id call1, session Fix the build",
      })
    ).closest("tr");
    if (row === null) throw new Error("the alert has no row");
    expect(within(row).getAllByRole("cell").at(-1)?.textContent).toBe(reads);
  },
);

test("each row names its group and the session it happened in, by id where two sessions read alike", async () => {
  const untitled = { ...SESSION, title: null };
  const sessionB = "000000000000000000000000000000b2";
  const sessionC = "000000000000000000000000000000c3";
  renderPanel(MonitorsFiring, [
    alertItem(1, "critical"),
    // Two untitled sessions in one folder and branch read alike, so their ids tell them apart.
    { ...alertItem(2, "critical"), session: { ...untitled, id: sessionB } },
    { ...alertItem(3, "critical"), session: { ...untitled, id: sessionC } },
    {
      ...aboutTarget(alertItem(4, "critical"), {
        kind: "group",
        group: [{ dimension: "tool", value: "Bash" }],
      }),
      session: null,
    },
    { ...aboutTarget(alertItem(5, "critical"), { kind: "no_data" }), session: null },
  ]);
  expect(await alertCells()).toEqual([
    [
      "Agent stucktool_call_id call1, session Fix the build",
      "Agent stuck, tool_call_id call1, session Fix the build",
    ],
    [
      `Agent stucktool_call_id call2, session ${sessionB}`,
      `Agent stuck, tool_call_id call2, session ${sessionB}`,
    ],
    [
      `Agent stucktool_call_id call3, session ${sessionC}`,
      `Agent stuck, tool_call_id call3, session ${sessionC}`,
    ],
    ["Agent stucktool Bash", "Agent stuck, tool Bash"],
    ["Agent stuckNo data", "Agent stuck, No data"],
  ]);
});

test("an alert's session that scry holds no row for reads as text, with no session page to open", async () => {
  const unknown = "000000000000000000000000000000d4";
  renderPanel(MonitorsFiring, [
    alertItem(1, "critical"),
    {
      ...alertItem(2, "critical"),
      session: {
        id: unknown,
        harness: null,
        title: null,
        first_prompt: null,
        cwd: null,
        git_branch: null,
      },
    },
  ]);
  const sheetOf = async (name: string) => {
    fireEvent.click(await screen.findByRole("button", { name }));
    return screen.findByRole("dialog");
  };

  const known = await sheetOf("Agent stuck, tool_call_id call1, session Fix the build");
  expect(within(known).getByLabelText("Open session").getAttribute("href")).toBe(
    `/sessions/${SESSION.id}`,
  );
  expect(within(known).getByRole("link", { name: "Fix the build" })).toBeDefined();
  fireEvent.keyDown(known, { key: "Escape" });
  await waitFor(() => {
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  const missing = await sheetOf(`Agent stuck, tool_call_id call2, session ${unknown}`);
  expect(within(missing).queryByLabelText("Open session")).toBeNull();
  expect(within(missing).queryByRole("link", { name: unknown })).toBeNull();
  expect(within(missing).getAllByText(unknown).length).toBeGreaterThan(0);
});

test("a question and its session read separately and opening it identifies the call", async () => {
  const wait = waitItem();
  if (wait.detail.kind !== "wait") throw new Error("expected a wait");
  const question = {
    ...wait,
    title: "Asked a question",
    detail: { ...wait.detail, wait_kind: "user_input", question: "Keep the changes?", tool: null },
  } satisfies InboxItemOutput;
  let episode: string | null = null;
  server.use(
    getLookedMockHandler(({ request }) => {
      episode = new URL(request.url).searchParams.get("episode");
      server.use(getInboxMockHandler({ items: [{ ...question, id: "second" }] }));
    }),
  );
  renderPanel(Notifications, [question]);
  const label = "Keep the changes? · Fix the build";
  expect(await screen.findByText(label)).toBeDefined();
  fireEvent.click(screen.getByRole("button", { name: `Asked a question, ${label}` }));
  await waitFor(() => expect(episode).toBe(wait.id));
  expect(within(await screen.findByRole("dialog")).getByText("Keep the changes?")).toBeDefined();
});

test("opening a wait marks just that episode as seen and leaves its details readable", async () => {
  const wait = waitItem();
  let seen: string | null = null;
  server.use(
    getLookedMockHandler(({ request }) => {
      const url = new URL(request.url);
      seen = url.pathname;
      expect(url.searchParams.get("since")).toBe(wait.opened_at);
      server.use(getInboxMockHandler({ items: [] }));
    }),
  );
  renderPanel(Notifications, [wait]);
  fireEvent.click(await screen.findByRole("button", { name: /Bash waits for permission/u }));
  await waitFor(() => expect(seen).toBe(`/api/v0/sessions/${SESSION.id}/looked`));
  await waitFor(() => expect(screen.queryByRole("table")).toBeNull());
  expect(within(await screen.findByRole("dialog")).getByText("Bash")).toBeDefined();
});

test("Monitors' Firing lists every alert, while Home's stops at 6 and links to Monitors", async () => {
  const items = Array.from({ length: 7 }, (_, index) => alertItem(index + 1, "warning"));
  renderPanel(MonitorsFiring, items);
  await screen.findByText("7 alerts firing");
  expect((await alertCells()).map(([, name]) => name)).toEqual(
    items.map(
      (_, index) => `Agent stuck, tool_call_id call${String(index + 1)}, session Fix the build`,
    ),
  );
  expect(screen.queryByRole("link", { name: "All in Monitors" })).toBeNull();
  cleanup();

  renderPanel(Notifications, items);
  await screen.findByText("7 alerts firing");
  expect(await alertCells()).toHaveLength(6);
  expect(screen.getByRole("link", { name: "All in Monitors" }).getAttribute("href")).toBe(
    "/monitors",
  );
});

const CLAUDE_ACCOUNT = "d882a1b2-3c4d-5e6f-7a8b-9c0d1e2f3a4b";
const QUOTA_HINT: RouteHintOutput = {
  readings_days: 7,
  options: [
    {
      harness: "claude-code",
      account: CLAUDE_ACCOUNT,
      email: "odile@larkspur.example",
      reason: "test",
      tightest: {
        window: "five_hour",
        used_percent: 94,
        tightness: { kind: "lasts", resets_at: null, runway_hours: null },
      },
      windows: [
        {
          window: "five_hour",
          used_percent: 94,
          tightness: { kind: "lasts", resets_at: null, runway_hours: null },
        },
      ],
    },
  ],
};

test("quota account alerts show friendly harness and email, keep raw group diagnostics and raw action identifiers, and never cross-match harnesses", async () => {
  let routeHintCalls = 0;
  let acknowledgedBody: unknown = null;
  server.use(
    getRouteHintMockHandler(() => {
      routeHintCalls += 1;
      return QUOTA_HINT;
    }),
    getAcknowledgeMockHandler(async ({ request }) => {
      acknowledgedBody = await request.json();
    }),
  );

  const claudeQuota: InboxItemOutput = {
    ...aboutTarget(alertItem(1, "critical"), {
      kind: "group",
      group: [
        { dimension: "harness", value: "claude-code" },
        { dimension: "account", value: CLAUDE_ACCOUNT },
        { dimension: "window", value: "five_hour" },
      ],
    }),
    title: "Quota window nearly used",
    session: null,
  };
  const codexSameUuid: InboxItemOutput = {
    ...aboutTarget(alertItem(2, "warning"), {
      kind: "group",
      group: [
        { dimension: "harness", value: "codex" },
        { dimension: "account", value: CLAUDE_ACCOUNT },
      ],
    }),
    title: "Quota runs out before it resets",
    session: null,
  };

  renderPanel(MonitorsFiring, [claudeQuota, codexSameUuid]);

  const claudeRowButton = await screen.findByRole("button", {
    name: "Quota window nearly used, Claude Code, odile@larkspur.example, 5-hour window",
  });
  expect(await alertCells()).toEqual([
    [
      "Quota window nearly usedClaude Code, odile@larkspur.example, 5-hour window",
      "Quota window nearly used, Claude Code, odile@larkspur.example, 5-hour window",
    ],
    [
      "Quota runs out before it resetsCodex, account d882a1b2",
      "Quota runs out before it resets, Codex, account d882a1b2",
    ],
  ]);
  expect(routeHintCalls).toBe(1);

  fireEvent.click(claudeRowButton);
  const sheet = await screen.findByRole("dialog");
  expect(
    within(sheet).getAllByText("Claude Code, odile@larkspur.example, 5-hour window").length,
  ).toBeGreaterThan(0);
  expect(within(sheet).getByText("Raw group")).toBeDefined();
  expect(
    within(sheet).getByText(`harness claude-code, account ${CLAUDE_ACCOUNT}, window five_hour`),
  ).toBeDefined();

  fireEvent.click(within(sheet).getByRole("button", { name: "Acknowledge" }));
  await waitFor(() => {
    expect(acknowledgedBody).toEqual({ fingerprint: claudeQuota.fingerprint });
  });
  expect(routeHintCalls).toBe(1);
});

test("firing rows and the selected sheet distinguish accounts sharing the first eight characters", async () => {
  server.use(getRouteHintMockHandler({ readings_days: 7, options: [] }));
  const accounts = ["account-1", "account-2", CLAUDE_ACCOUNT, `${CLAUDE_ACCOUNT.slice(0, -4)}9876`];
  renderPanel(
    Notifications,
    accounts.map((value, index) => ({
      ...aboutTarget(alertItem(index + 1, "critical"), {
        kind: "group",
        group: [
          { dimension: "harness", value: "codex" },
          { dimension: "account", value },
          { dimension: "window", value: "five_hour" },
        ],
      }),
      title: "Quota low",
      session: null,
    })),
  );
  expect(await alertCells()).toEqual(
    ["account-1", "account-2", "d882a1b2…3a4b", "d882a1b2…9876"].map((name) => [
      `Quota lowCodex, ${name}, 5-hour window`,
      `Quota low, Codex, ${name}, 5-hour window`,
    ]),
  );
  fireEvent.click(
    screen.getByRole("button", { name: "Quota low, Codex, account-2, 5-hour window" }),
  );
  const sheet = await screen.findByRole("dialog");
  expect(within(sheet).getAllByText("Codex, account-2, 5-hour window").length).toBeGreaterThan(0);
});

test("account alerts fall back to short account ids when route hints fail, and non-account alerts skip route hints", async () => {
  let routeHintCalls = 0;
  server.use(
    http.get(`*${getRouteHintUrl()}`, () => {
      routeHintCalls += 1;
      return HttpResponse.json({}, { status: 503 });
    }),
  );

  // Non-account alert: zero quota route-hint requests.
  renderPanel(MonitorsFiring, [alertItem(1, "warning")]);
  await screen.findByRole("button", {
    name: "Agent stuck, tool_call_id call1, session Fix the build",
  });
  expect(routeHintCalls).toBe(0);
  cleanup();

  // Account alert when route-hint returns 503: falls back to short 8-char prefix.
  const client = renderPanel(MonitorsFiring, [
    {
      ...aboutTarget(alertItem(2, "critical"), {
        kind: "group",
        group: [
          { dimension: "harness", value: "claude-code" },
          { dimension: "account", value: CLAUDE_ACCOUNT },
        ],
      }),
      title: "Quota window nearly used",
      session: null,
    },
  ]);
  await waitFor(() => expect(client.getQueryState(getRouteHintQueryKey())?.status).toBe("error"));
  await screen.findByRole("button", {
    name: "Quota window nearly used, Claude Code, account d882a1b2",
  });
  expect(routeHintCalls).toBe(1);
});

test("the bell points to the failed destination even when no alerts fire", async () => {
  server.use(
    getGetNotificationsMockHandler({
      destinations: [
        {
          name: "Phone",
          host: "notify.example.com",
          format: "ntfy",
          destination_id: "00000000-0000-4000-8000-000000000001",
          alerts: "all",
          sends_waits: true,
          wait_seconds: 3,
          include_question: false,
          last_delivery: {
            attempted_at: "2026-11-01T00:00:00Z",
            error: "It refused access (status 403). Check the address.",
          },
        },
      ],
    }),
  );
  renderPanel(Notifications, []);
  await screen.findByText(/Phone isn't getting messages: It refused access/u);
  expect(screen.getByRole("link", { name: "Open Settings" }).getAttribute("href")).toContain(
    "#monitors-notifications",
  );
});

test.each([
  ["For an hour", 1],
  ["For a day", 24],
] as const)("snooze %s holds only the selected wait", async (label, hours) => {
  const item = waitItem();
  const requests: unknown[] = [];
  server.use(
    getLookedMockHandler(),
    getSnoozeWaitMockHandler(async ({ request }) => {
      requests.push(await request.json());
    }),
  );
  renderPanel(Notifications, [item]);
  fireEvent.click(await screen.findByRole("button", { name: /Bash waits for permission/u }));
  fireEvent.click(await screen.findByRole("button", { name: "Snooze" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: label }));
  await screen.findByRole("button", { name: "Snoozed" });
  expect(requests).toEqual([{ id: item.id, hours }]);
});
