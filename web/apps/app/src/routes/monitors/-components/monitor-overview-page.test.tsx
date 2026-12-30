import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import { getInboxMockHandler } from "@scry/api/endpoints/attention/attention.msw";
import { getRouteHintMockHandler } from "@scry/api/endpoints/quota/quota.msw";
import { getErrorGroupsMockHandler } from "@scry/api/endpoints/tools/tools.msw";
import {
  getCreateMonitorMockHandler,
  getDescribeSchemaMockHandler,
  getListActivityMockHandler,
  getListAlertsMockHandler,
  getListChangesMockHandler,
  getListMatchesMockHandler,
  getListMonitorsMockHandler,
  getListRunsMockHandler,
  getPatchMonitorMockHandler,
  getRunQueryMockHandler,
} from "@scry/api/endpoints/monitors/monitors.msw";
import {
  getListActivityUrl,
  getListAlertsQueryKey,
  getListAlertsUrl,
  getListMatchesUrl,
} from "@scry/api/endpoints/monitors/monitors";
import { MonitorPatch, NewMonitor } from "@scry/api/model";
import type {
  AlertOutput,
  InboxItemOutput,
  MonitorMatchRunOutput,
  MonitorOutput,
  MonitorRunOutput,
  MonitorPatchOutput,
  NewMonitorOutput,
} from "@scry/api/model";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import {
  act,
  cleanup,
  configure,
  fireEvent,
  render,
  screen,
  within,
  waitFor,
} from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { shellHandlers } from "#/test-shell";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import {
  monitorFixture,
  stateFixture,
  snoozedFixture,
  firingFixture,
} from "#/lib/monitor-fixtures";
import { DAY_MS } from "#/lib/time-range";
import { getRouter } from "#/router";

// happy-dom has no canvas, so only the chart engine is replaced, as in other page tests.
vi.mock(import("#/components/charts/echarts-engine"));
vi.mocked(mountChart).mockReturnValue({
  setOption: () => undefined,
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
});

const server = setupServer(...shellHandlers);
const RENDER_TIMEOUT = { timeout: 20_000 };
configure({ asyncUtilTimeout: 15_000 });
beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.useRealTimers();
});
afterAll(() => server.close());

const NOW = Date.parse("2026-01-05T12:00:00Z");
const threshold = monitorFixture("00000000-0000-4000-8000-000000000001", "Failing tools", {
  isCustom: true,
});
const matching: MonitorOutput = {
  ...threshold,
  name: "Looping tools",
  condition: { kind: "match", severity: "warning" },
  query: { source: "sql", sql: "SELECT tool FROM tool_calls", parameters: [] },
};

function run(tool: string, hoursAgo: number): MonitorRunOutput {
  const at = new Date(NOW - hoursAgo * 3_600_000).toISOString();
  return {
    scheduled_at: at,
    ran_at: at,
    range_start: at,
    range_end: at,
    status: { kind: "ok" },
    groups_returned: 1,
    crossing: [{ group: [{ dimension: "tool", value: tool }], severity: "warning", value: null }],
    alert_ids: [],
    read: { elapsed_ms: 84, rows_read: 1400, bytes_read: 62_100 },
  };
}

function serve(monitors: MonitorOutput[], runs: MonitorRunOutput[] = []) {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW);
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getInboxMockHandler({ items: [] }),
    getListMonitorsMockHandler(() => ({ monitors })),
    getListAlertsMockHandler(() => ({
      alerts: monitors.map((monitor) =>
        monitor.disabled_until === null
          ? stateFixture(monitor, monitor.is_enabled ? "ok" : "disabled")
          : snoozedFixture(monitor, monitor.disabled_until),
      ),
    })),
    getListActivityMockHandler({ monitors: [] }),
    getListRunsMockHandler({ runs, next_page_token: null, next_run_at: null }),
    getListChangesMockHandler({ changes: [], next_page_token: null }),
    getListMatchesMockHandler({
      certification: { kind: "uncertified" },
      runs: [],
      next_page_token: null,
    }),
  );
}

function renderAt(id = threshold.id, search = "") {
  const router = getRouter();
  router.options.context.queryClient.setDefaultOptions({ queries: { retry: false } });
  router.update({
    ...router.options,
    history: createMemoryHistory({ initialEntries: [`/monitors/${id}${search}`] }),
  });
  render(<RouterProvider router={router} />, { container: document });
  return router;
}

// The failed read's caveat after the state's label, which holds its Retry.
const STATE_WARNING = /The state may be out of date/u;

/** Opens the warning whose message matches `name`, whose card holds the failure's Retry. */
async function openWarning(name: RegExp) {
  // The state shows in the facts and in the history's table, each with its own warning.
  const [warning] = await screen.findAllByRole("button", { name });
  if (warning === undefined) throw new Error("No warning button");
  fireEvent.click(warning);
}

/** Waits for the facts' Next run to read Off. */
async function expectNextRunOff() {
  const fact = (await screen.findByText("Next run")).closest("div");
  if (fact === null) throw new Error("The Next run fact has no box");
  expect(await within(fact).findByText("Off")).toBeTruthy();
}

function inboxItem(alert: AlertOutput): InboxItemOutput {
  const { state } = alert;
  if (state.kind !== "firing" && state.kind !== "resolved")
    throw new Error("fixture must have fired");
  return {
    id: state.alert_id,
    fingerprint: alert.fingerprint ?? "monitor:fixture",
    title: alert.name,
    subjects: [{ kind: "monitor", id: alert.monitor_id }],
    session: null,
    is_urgent: true,
    opened_at: state.fired_at,
    resolved_at: state.kind === "resolved" ? state.resolved_at : null,
    acknowledged_at: null,
    mute: null,
    detail: { kind: "alert", alert },
  };
}

test(
  "a match monitor without key columns opens one alert for all rows",
  RENDER_TIMEOUT,
  async () => {
    serve([{ ...matching, group_by: [], is_per_group: true }]);
    renderAt();
    expect(
      await screen.findByText("Every row opens a Warning alert, one for all rows."),
    ).toBeTruthy();
    expect(screen.getByText("Match")).toBeTruthy();
  },
);

test.each(["firing", "resolved"] as const)(
  "%s episodes open their actual inbox sheet",
  RENDER_TIMEOUT,
  async (kind) => {
    serve([matching], [run("tool1", 1)]);
    const firing = firingFixture(matching, "critical", 1);
    if (firing.state.kind !== "firing") throw new Error("fixture must be firing");
    const alert: AlertOutput =
      kind === "firing"
        ? firing
        : {
            ...firing,
            state: {
              ...firing.state,
              kind,
              fired_at: "2025-11-30T00:00:00Z",
              resolved_at: "2025-12-01T00:00:00Z",
            },
          };
    server.use(
      getListAlertsMockHandler({ alerts: [alert] }),
      getInboxMockHandler(({ request }) => {
        const params = new URL(request.url).searchParams;
        const isIncluded =
          kind === "firing" ||
          (Date.parse(params.get("from") ?? "") <= Date.parse("2025-12-01T00:00:00Z") &&
            Date.parse(params.get("to") ?? "") > Date.parse("2025-11-30T00:00:00Z"));
        return { items: isIncluded ? [inboxItem(alert)] : [] };
      }),
      getErrorGroupsMockHandler({ error_groups: [], is_truncated: false, probe_totals: [] }),
    );
    renderAt();
    fireEvent.click(await screen.findByRole("button", { name: "Open" }));
    // The sheet names its source after the monitor, as "Monitor: <name>".
    expect(
      await screen.findByRole("dialog", { name: new RegExp(matching.name, "u") }),
    ).toBeTruthy();
  },
);

test.each(["pending", "resource", "capped", "failed"] as const)(
  "%s episodes remain visible without an Open button",
  RENDER_TIMEOUT,
  async (kind) => {
    serve([matching]);
    const firing = firingFixture(matching, "warning", 1);
    if (firing.state.kind !== "firing") throw new Error("fixture must be firing");
    const { fired_at, ...state } = firing.state;
    let alert: AlertOutput = firing;
    if (kind === "pending")
      alert = { ...firing, state: { ...state, kind, pending_since: fired_at } };
    else if (kind === "resource") alert = { ...firing, category: "resource" };
    else
      alert = {
        ...firing,
        state: { ...firing.state, kind: "resolved", resolved_at: "2026-01-05T10:00:00Z" },
      };
    const cappedState = alert.state;
    const items =
      cappedState.kind === "resolved"
        ? Array.from({ length: 200 }, (_, index) =>
            inboxItem({
              ...alert,
              state: {
                ...cappedState,
                alert_id: `00000000-0000-4000-8000-${String(index + 100).padStart(12, "0")}`,
              },
            }),
          )
        : [];
    server.use(
      getListAlertsMockHandler({ alerts: [alert] }),
      getListMonitorsMockHandler({
        monitors: [{ ...matching, category: alert.category, condition: threshold.condition }],
      }),
      getInboxMockHandler({ items }),
    );
    if (kind === "failed")
      server.use(
        http.get("*/api/v0/attention/inbox", () => HttpResponse.json({}, { status: 503 })),
      );
    renderAt();
    expect(await screen.findByText("tool: tool1")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open" })).toBeNull();
    if (kind === "capped") expect(await screen.findByText("Unavailable in the inbox")).toBeTruthy();
    if (kind === "failed") {
      await openWarning(/Couldn't read the inbox/u);
      server.use(getInboxMockHandler({ items: [inboxItem(alert)] }));
      fireEvent.click(screen.getByRole("button", { name: "Retry" }));
      expect(await screen.findByRole("button", { name: "Open" })).toBeTruthy();
    }
  },
);

test("a failed activity read shows unavailable state and retries", RENDER_TIMEOUT, async () => {
  serve([matching], [{ ...run("shell", 1), status: { kind: "query_failed", error: "timeout" } }]);
  server.use(http.get("*/api/v0/monitors/activity", () => HttpResponse.json({}, { status: 503 })));
  renderAt();
  await openWarning(STATE_WARNING);
  expect(screen.getAllByText("State unavailable").length).toBeGreaterThan(0);
  server.use(getListActivityMockHandler({ monitors: [] }));
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() =>
    expect(screen.queryAllByRole("button", { name: STATE_WARNING })).toHaveLength(0),
  );
});

test("a failed alerts read on Matches retries and recovers its state", RENDER_TIMEOUT, async () => {
  serve([matching], [run("tool1", 1)]);
  let reads = 0;
  server.use(
    http.get(`*${getListAlertsUrl()}`, () => {
      reads += 1;
      return reads === 1
        ? HttpResponse.json({}, { status: 503 })
        : HttpResponse.json({ alerts: [firingFixture(matching, "warning", 1)] });
    }),
  );
  renderAt();
  expect((await screen.findAllByText("State unavailable")).length).toBeGreaterThan(0);
  expect(await screen.findByText("tool1")).toBeTruthy();
  expect(reads).toBe(1);

  await openWarning(STATE_WARNING);
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryAllByText("State unavailable")).toHaveLength(0));
  expect(within(screen.getByRole("table")).getByText("Firing")).toBeTruthy();
  expect(screen.queryAllByRole("button", { name: STATE_WARNING })).toHaveLength(0);
  expect(reads).toBe(2);
});

test.each(["alerts", "activity"] as const)(
  "pending %s shows Loading until it actually fails",
  RENDER_TIMEOUT,
  async (read) => {
    serve([matching], [run("tool1", 1)]);
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const path = read === "alerts" ? getListAlertsUrl() : getListActivityUrl();
    server.use(
      http.get(`*${path}`, async () => {
        await answered;
        return HttpResponse.json({}, { status: 503 });
      }),
    );
    try {
      renderAt();
      expect(await screen.findByText("tool1")).toBeTruthy();
      expect(screen.queryAllByText("State unavailable")).toHaveLength(0);
      expect(screen.getAllByText("Loading the state").length).toBeGreaterThan(0);
      expect(screen.queryAllByRole("button", { name: STATE_WARNING })).toHaveLength(0);

      answer();
      expect((await screen.findAllByText("State unavailable")).length).toBeGreaterThan(0);
      expect(screen.queryAllByText("Loading the state")).toHaveLength(0);
      expect(screen.getAllByRole("button", { name: STATE_WARNING }).length).toBeGreaterThan(0);
    } finally {
      answer();
    }
  },
);

test("a failed alerts refresh retains matches and retries visibly", RENDER_TIMEOUT, async () => {
  serve([matching], [run("tool1", 1)]);
  server.use(getListAlertsMockHandler({ alerts: [firingFixture(matching, "warning", 1)] }));
  const router = renderAt();
  await waitFor(() => expect(within(screen.getByRole("table")).getByText("Firing")).toBeTruthy());

  server.use(http.get(`*${getListAlertsUrl()}`, () => HttpResponse.json({}, { status: 503 })));
  await act(() =>
    router.options.context.queryClient.refetchQueries({ queryKey: getListAlertsQueryKey() }),
  );
  await openWarning(STATE_WARNING);
  expect(screen.getAllByText("State unavailable").length).toBeGreaterThan(0);
  expect(within(screen.getByRole("table")).getByText("Firing")).toBeTruthy();

  server.use(getListAlertsMockHandler({ alerts: [firingFixture(matching, "warning", 1)] }));
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(screen.queryAllByText("State unavailable")).toHaveLength(0));
  expect(screen.queryAllByRole("button", { name: STATE_WARNING })).toHaveLength(0);
});

test("a failed registry read shows its error and offers retry", RENDER_TIMEOUT, async () => {
  serve([threshold]);
  server.use(http.get("*/api/v0/metrics", () => HttpResponse.json({}, { status: 503 })));
  renderAt();
  expect((await screen.findAllByText("Couldn't read the metric registry.")).length).toBeGreaterThan(
    0,
  );
  expect(screen.queryByText("Metric value unavailable")).toBeNull();
  server.use(getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }));
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(await screen.findByText("Metric value unavailable")).toBeTruthy();
});

test("an expired snooze keeps the actual next run", RENDER_TIMEOUT, async () => {
  const monitor = { ...matching, disabled_until: "2026-01-04T12:00:00Z" };
  serve([monitor]);
  server.use(
    getListAlertsMockHandler({ alerts: [stateFixture(monitor, "ok")] }),
    getListRunsMockHandler({
      runs: [],
      next_page_token: null,
      next_run_at: "2026-01-05T12:01:00Z",
    }),
  );
  renderAt();
  expect(await screen.findByText("in 1 min")).toBeTruthy();
  expect(screen.queryByText(/^After /u)).toBeNull();
});

test(
  "a custom snooze refuses a past time and sends a future local time as an instant",
  RENDER_TIMEOUT,
  async () => {
    serve([matching]);
    const saved: MonitorPatchOutput[] = [];
    server.use(
      getPatchMonitorMockHandler(async ({ request }) => {
        const patch = MonitorPatch.parse(await request.json());
        saved.push(patch);
        return { ...matching, disabled_until: patch.disabled_until ?? null };
      }),
    );
    renderAt();
    fireEvent.click(await screen.findByRole("button", { name: "Snooze" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Snooze until…" }));
    const input = screen.getByLabelText("Snooze until, local time");
    const form = input.closest("form");
    if (form === null) throw new Error("missing custom snooze form");
    fireEvent.change(input, { target: { value: "2026-01-01T00:00" } });
    fireEvent.submit(form);
    expect(await screen.findByText("Choose a future time.")).toBeTruthy();
    expect(saved).toEqual([]);
    fireEvent.change(input, { target: { value: "2026-01-06T00:00" } });
    fireEvent.submit(form);
    await waitFor(() =>
      expect(saved).toEqual([{ disabled_until: new Date("2026-01-06T00:00").toISOString() }]),
    );
  },
);

/** Serves one snoozed monitor whose patches it applies. */
function serveSnoozed(): void {
  const monitors: MonitorOutput[] = [
    { ...matching, disabled_until: new Date(NOW + 3_600_000).toISOString() },
  ];
  serve(monitors, [run("shell", 1)]);
  server.use(
    getPatchMonitorMockHandler(async ({ request }) => {
      const patch = MonitorPatch.parse(await request.json());
      const current = monitors[0];
      if (current === undefined) throw new Error("missing monitor fixture");
      monitors[0] = { ...current, disabled_until: patch.disabled_until ?? null };
      return monitors[0];
    }),
  );
}

test("a snoozed monitor keeps history, and Wake clears its snooze", RENDER_TIMEOUT, async () => {
  serveSnoozed();
  renderAt();
  fireEvent.click(await screen.findByRole("button", { name: "Snoozed" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Wake now" }));
  expect(await screen.findByRole("button", { name: "Snooze" })).toBeTruthy();
  expect(screen.getByText("shell")).toBeTruthy();
});

test(
  "a snoozed original creates an off, unsnoozed copy that can run immediately",
  RENDER_TIMEOUT,
  async () => {
    const until = new Date(NOW + DAY_MS).toISOString();
    const original: MonitorOutput = {
      ...threshold,
      query: { source: "sql", sql: "SELECT tool, 1 AS value FROM tool_calls", parameters: [] },
      disabled_until: until,
    };
    const monitors = [original];
    const copyId = "00000000-0000-4000-8000-000000000009";
    const created: NewMonitorOutput[] = [];
    const patches: MonitorPatchOutput[] = [];

    // Store actual request bodies so server defaults cannot hide an inherited snooze.
    serve(monitors);
    server.use(
      getDescribeSchemaMockHandler({ tables: [] }),
      getRunQueryMockHandler({
        columns: ["tool", "value"],
        column_types: ["String", "Float64"],
        rows: [],
        is_truncated: false,
        read: null,
      }),
      getCreateMonitorMockHandler(async ({ request }) => {
        const body = NewMonitor.parse(await request.json());
        created.push(body);
        const copy: MonitorOutput = {
          ...original,
          ...body,
          id: copyId,
          origin: { kind: "custom" },
        };
        monitors.push(copy);
        return copy;
      }),
      getPatchMonitorMockHandler(async ({ params, request }) => {
        if (params.monitorId !== copyId) throw new Error("only the copy may change");
        const current = monitors[1];
        if (current === undefined) throw new Error("missing copy fixture");
        const patch = MonitorPatch.parse(await request.json());
        patches.push(patch);
        monitors[1] = { ...current, is_enabled: patch.is_enabled ?? current.is_enabled };
        return monitors[1];
      }),
    );

    // Copy the live monitor through the overview's create action.
    renderAt();
    expect(await screen.findByRole("button", { name: "Snoozed" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Duplicate" }));
    const copyLink = await screen.findByRole("link", { name: "Failing tools copy" });
    expect(created).toEqual([
      {
        ...NewMonitor.parse(original),
        name: "Failing tools copy",
        is_enabled: false,
        disabled_until: null,
      },
    ]);

    // Turning on the copy must not wait for its source's snooze.
    fireEvent.click(copyLink);
    await expectNextRunOff();
    fireEvent.click(screen.getByRole("switch", { name: "Failing tools copy runs" }));
    expect((await screen.findAllByText("OK")).length).toBeGreaterThan(0);
    expect(screen.queryByText(/Snoozed until/u)).toBeNull();
    expect(patches).toEqual([{ is_enabled: true }]);
    expect(monitors[0]).toMatchObject({ is_enabled: true, disabled_until: until });

    // Reopen the original to prove that enabling its copy did not wake it.
    cleanup();
    renderAt();
    expect(await screen.findByRole("button", { name: "Snoozed" })).toBeTruthy();
  },
);

test(
  "a failed first history read offers Retry and then shows returned keys",
  RENDER_TIMEOUT,
  async () => {
    serve([matching]);
    let isFailing = true;
    server.use(
      http.get(`*/api/v0/monitors/${matching.id}/runs`, () =>
        isFailing
          ? HttpResponse.json(
              { type: "/problems/internal", title: "Internal error", status: 500 },
              { status: 500 },
            )
          : HttpResponse.json({
              runs: [run("shell", 1)],
              next_page_token: null,
              next_run_at: null,
            }),
      ),
    );
    renderAt();
    const retry = (await screen.findAllByRole("button", { name: "Retry" }))[0];
    if (retry === undefined) throw new Error("missing history retry");
    isFailing = false;
    fireEvent.click(retry);
    expect(await screen.findByText("shell")).toBeTruthy();
  },
);

test(
  "a metric overview reads non-crossing values in its own unit even before the first run",
  RENDER_TIMEOUT,
  async () => {
    serve([threshold]);
    const values = [
      {
        name: "failure_rate",
        description: "Failure rate",
        unit: "ratio",
        is_additive: false,
        empty_bucket: "gap",
      },
    ] as const;
    server.use(
      getListMetricsMockHandler({
        metrics: [
          {
            id: "tools.calls",
            description: "Tool calls",
            dimensions: [{ name: "tool", description: "Tool", class: "meta", is_required: false }],
            values: [...values],
          },
        ],
        time_zones: ["UTC"],
      }),
      getMetricMockHandler(({ request }) => {
        const params = new URL(request.url).searchParams;
        const from = params.get("from") ?? "";
        const to = params.get("to") ?? "";
        return {
          metric: "tools.calls",
          from,
          to,
          bucket: { count: 1, unit: "hour", time_zone: "UTC" },
          dimensions: ["tool"],
          values: [...values],
          series: [
            { dimensions: ["shell"], points: [{ start: from, samples: 10, values: [0.2] }] },
          ],
          next_page_token: null,
        };
      }),
    );
    renderAt();
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: /Value per group/u }).textContent).toContain("20.0%"),
    );
    expect(screen.getByText("per group, hourly")).toBeTruthy();
  },
);

test(
  "an overview shows configuration, a truthful empty history and its Edit action",
  RENDER_TIMEOUT,
  async () => {
    serve([threshold]);
    renderAt();
    expect(await screen.findByRole("heading", { name: "Failing tools" })).toBeTruthy();
    expect(screen.getByRole("link", { name: "Edit" }).getAttribute("href")).toContain(
      `/monitors/${threshold.id}/edit`,
    );
    expect(screen.getByRole("heading", { name: "Overview" })).toBeTruthy();
    expect(
      await screen.findByText(
        "The alerts endpoint returned no firing, pending or resolved episode.",
      ),
    ).toBeTruthy();
    expect(screen.getAllByText(/retained for seven days/u).length).toBeGreaterThan(0);
  },
);

test(
  "matches name only retained keys and gain older observations when another page is loaded",
  RENDER_TIMEOUT,
  async () => {
    serve([matching]);
    server.use(
      getListRunsMockHandler(({ request }) =>
        new URL(request.url).searchParams.has("page_token")
          ? { runs: [run("old-tool", 3)], next_page_token: null, next_run_at: null }
          : { runs: [run("shell", 1)], next_page_token: "older", next_run_at: null },
      ),
    );
    renderAt();
    expect(await screen.findByText("shell")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "About matches" }));
    expect(await screen.findByText(/own SQL keeps only each match's key/u)).toBeTruthy();
    // The tip names no bound or days of its own: the Matches tab states the API's.
    const tip = screen.getByText(/first rows each run returned, for the days it keeps runs/u);
    expect(tip.textContent).not.toMatch(/100 rows|7 days/u);
    expect(screen.getByText(/scry keeps no rows of your own SQL/u)).toBeTruthy();
    expect(screen.getByRole("columnheader", { name: "First observed" })).toBeTruthy();
    expect(screen.queryByText("old-tool")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Load older runs" }));
    expect(await screen.findByText("old-tool")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Load older runs" })).toBeNull();
  },
);

const CERTIFIED = {
  kind: "certified",
  sql_sha256: "0".repeat(64),
  days_kept: 7,
  rows_kept_max: 100,
} as const;
const MATCH_COLUMNS = [
  { name: "session_id", type: "String" },
  { name: "failed_calls", type: "UInt64" },
];

function timeAgo(hours: number): string {
  return new Date(NOW - hours * 3_600_000).toISOString();
}

/** A run due and run `hours` ago with `retention`, as the matches API lists it. */
function matchRun(
  hours: number,
  retention: MonitorMatchRunOutput["retention"],
): MonitorMatchRunOutput {
  return { scheduled_at: timeAgo(hours), ran_at: timeAgo(hours), retention };
}

/** A monitor match run due `hours` ago that kept `rows`, one per cell pair. */
function keptRun(hours: number, rows: Array<[string, number]>): MonitorMatchRunOutput {
  return matchRun(hours, {
    kind: "kept",
    columns: MATCH_COLUMNS,
    row_count: rows.length,
    rows_kept: rows.length,
    rows: rows.map((cells, ordinal) => ({ ordinal, alert_id: null, cells })),
  });
}

/** The times of the runs whose lines match `text`, in the order shown. */
function runTimes(text: RegExp): Array<string | null | undefined> {
  return screen
    .getAllByText(text)
    .map((line) => line.querySelector("time")?.getAttribute("datetime"));
}

test(
  "a built-in match monitor's Matches list each kept row's columns, and each run's retention as the API states it",
  RENDER_TIMEOUT,
  async () => {
    serve([matching], [run("shell", 1)]);
    server.use(
      getListMatchesMockHandler({
        certification: CERTIFIED,
        runs: [
          matchRun(1, { kind: "withheld", since: timeAgo(2), row_count: 3 }),
          matchRun(2, { kind: "not_kept" }),
          matchRun(3, {
            kind: "kept",
            columns: MATCH_COLUMNS,
            row_count: 340,
            rows_kept: 100,
            rows: [
              { ordinal: 0, alert_id: null, cells: ["0cdc6e11", 4] },
              { ordinal: 1, alert_id: null, cells: ["0cdc6e11", 3] },
            ],
          }),
          matchRun(200, { kind: "expired" }),
        ],
        next_page_token: null,
      }),
    );
    renderAt(matching.id);
    expect(await screen.findByRole("columnheader", { name: "failed_calls" })).toBeTruthy();
    // Two rows of one key stay apart, each with its own cells.
    expect(screen.getAllByText("0cdc6e11")).toHaveLength(2);
    expect(screen.getByText("4")).toBeTruthy();
    expect(
      screen.getByText(/returned 3 rows and kept none: a purge had been running since/u),
    ).toBeTruthy();
    expect(runTimes(/returned rows it didn't keep/u)).toEqual([timeAgo(2)]);
    expect(screen.getByText(/The run returned 340 rows; it kept the first 100\./u)).toBeTruthy();
    expect(screen.getByText(/A purge removed 98 of its rows\./u)).toBeTruthy();
    expect(
      runTimes(/returned rows over 7 days ago; scry keeps a run's rows only that long/u),
    ).toEqual([timeAgo(200)]);
  },
);

test.each([
  { rowCount: 1, text: /returned 1 row and kept none/u },
  { rowCount: 3, text: /returned 3 rows and kept none/u },
])(
  "a withheld run names how many rows it returned in a sentence that fits the count: $rowCount",
  RENDER_TIMEOUT,
  async ({ rowCount, text }) => {
    serve([matching]);
    server.use(
      getListMatchesMockHandler({
        certification: CERTIFIED,
        runs: [matchRun(1, { kind: "withheld", since: timeAgo(2), row_count: rowCount })],
        next_page_token: null,
      }),
    );
    renderAt(matching.id);
    expect(await screen.findByText(text)).toBeTruthy();
  },
);

test.each([
  {
    runs: [keptRun(1, [["0cdc6e11", 4]])],
    text: /Rows each run returned: the first 50 of each, kept 3 days/u,
  },
  { runs: [], text: /No run in the last 3 days returned a row\./u },
])(
  "the Matches tab names the row bound and the days kept as the API sends them: $text",
  RENDER_TIMEOUT,
  async ({ runs, text }) => {
    serve([matching]);
    server.use(
      getListMatchesMockHandler({
        certification: { ...CERTIFIED, days_kept: 3, rows_kept_max: 50 },
        runs,
        next_page_token: null,
      }),
    );
    renderAt(matching.id);
    expect(await screen.findByText(text)).toBeTruthy();
  },
);

test(
  "a run the runs list shows returning rows, whose rows the matches list doesn't name yet, isn't called not kept",
  RENDER_TIMEOUT,
  async () => {
    // The runs list lists a run whose rows the server was still writing when the matches were
    // read; the server lists a run only once its capture is done.
    serve([matching], [run("shell", 0.1)]);
    server.use(
      getListMatchesMockHandler({
        certification: CERTIFIED,
        runs: [keptRun(3, [["0cdc6e11", 4]])],
        next_page_token: null,
      }),
    );
    renderAt(matching.id);
    expect(await screen.findByText("4")).toBeTruthy();
    expect(screen.queryByText(/didn't keep/u)).toBeNull();
  },
);

test(
  "loading older runs leaves each earlier run's retention as the API stated it",
  RENDER_TIMEOUT,
  async () => {
    serve([matching], [run("shell", 1), run("shell", 3)]);
    server.use(
      getListMatchesMockHandler(({ request }) =>
        new URL(request.url).searchParams.has("page_token")
          ? {
              certification: CERTIFIED,
              runs: [keptRun(6, [["older", 2]]), matchRun(7, { kind: "not_kept" })],
              next_page_token: null,
            }
          : {
              certification: CERTIFIED,
              runs: [matchRun(1, { kind: "not_kept" }), keptRun(3, [["0cdc6e11", 4]])],
              next_page_token: "older",
            },
      ),
    );
    renderAt(matching.id);
    const loadOlder = await screen.findByRole("button", { name: "Load older runs with rows" });
    expect(runTimes(/returned rows it didn't keep/u)).toEqual([timeAgo(1)]);
    fireEvent.click(loadOlder);
    expect(await screen.findByText("older")).toBeTruthy();
    expect(runTimes(/returned rows it didn't keep/u)).toEqual([timeAgo(1), timeAgo(7)]);
    expect(screen.getByText("0cdc6e11")).toBeTruthy();
  },
);

test(
  "a failed read of older runs with rows keeps the rows already shown",
  RENDER_TIMEOUT,
  async () => {
    serve([matching]);
    server.use(
      http.get(`*${getListMatchesUrl(matching.id)}`, ({ request }) =>
        new URL(request.url).searchParams.has("page_token")
          ? HttpResponse.json(
              { type: "/problems/internal", title: "Internal error", status: 500 },
              { status: 500 },
            )
          : HttpResponse.json({
              certification: CERTIFIED,
              runs: [keptRun(1, [["0cdc6e11", 4]])],
              next_page_token: "older",
            }),
      ),
    );
    renderAt(matching.id);
    fireEvent.click(await screen.findByRole("button", { name: "Load older runs with rows" }));
    expect(await screen.findByRole("button", { name: /Run rows didn't load/u })).toBeTruthy();
    expect(screen.getByText("0cdc6e11")).toBeTruthy();
  },
);

test(
  "the URL holds the history tab and span, and a reload restores them",
  RENDER_TIMEOUT,
  async () => {
    serve([threshold]);
    const router = renderAt();

    fireEvent.click(await screen.findByRole("tab", { name: "Runs" }));
    fireEvent.click(screen.getByRole("button", { name: "24 h" }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: "runs", span: "24h" });
    });
    // The picks replace the entry, so Back leaves the page rather than undoing a pick.
    expect(router.history.length).toBe(1);
    cleanup();

    renderAt(threshold.id, "?tab=runs&span=24h");
    expect((await screen.findByRole("tab", { name: "Runs" })).getAttribute("aria-selected")).toBe(
      "true",
    );
    expect(screen.getByRole("button", { name: "24 h" }).getAttribute("aria-pressed")).toBe("true");
  },
);

test(
  "Runs interleaves changes and preserves a query failure's own message",
  RENDER_TIMEOUT,
  async () => {
    const failed: MonitorRunOutput = {
      ...run("shell", 1),
      status: { kind: "query_failed", error: "Unknown column repeats" },
      read: null,
      crossing: [],
    };
    serve([threshold], [failed]);
    server.use(
      getListChangesMockHandler({
        changes: [
          {
            change_id: "00000000-0000-4000-8000-000000000055",
            changed_at: new Date(NOW).toISOString(),
            actor: "local",
            action: { kind: "turned_off" },
          },
        ],
        next_page_token: null,
      }),
    );
    renderAt();
    fireEvent.click(await screen.findByRole("tab", { name: "Runs" }));
    expect(await screen.findByText("Unknown column repeats")).toBeTruthy();
    await screen.findByText("local: Turned off");
    const table = screen.getByRole("table");
    const rows = within(table).getAllByRole("row");
    expect(rows[1]?.textContent).toContain("Turned off");
    expect(rows[2]?.textContent).toContain("Query failed");
  },
);

test(
  "turning a monitor off saves its switch and keeps retained history visible",
  RENDER_TIMEOUT,
  async () => {
    const monitors = [{ ...matching }];
    serve(monitors, [run("shell", 1)]);
    server.use(
      getPatchMonitorMockHandler(async ({ request }) => {
        const patch = MonitorPatch.parse(await request.json());
        const current = monitors[0];
        if (current === undefined) throw new Error("missing monitor fixture");
        monitors[0] = { ...current, is_enabled: patch.is_enabled ?? current.is_enabled };
        return monitors[0];
      }),
    );
    renderAt();
    fireEvent.click(await screen.findByRole("switch", { name: "Looping tools runs" }));
    await expectNextRunOff();
    expect(screen.getByText("shell")).toBeTruthy();
  },
);

test(
  "a quota monitor resolves account emails in Firings and its sheet, while non-account monitors skip route hints",
  RENDER_TIMEOUT,
  async () => {
    const accountUuid = "d882a1b2-3c4d-5e6f-7a8b-9c0d1e2f3a4b";
    let routeHintCalls = 0;
    const serveRouteHint = () =>
      getRouteHintMockHandler(() => {
        routeHintCalls += 1;
        return {
          readings_days: 7,
          options: [
            {
              harness: "claude-code",
              account: accountUuid,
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
      });

    // Non-account monitor: zero quota route-hint reads.
    serve([threshold], [run("shell", 1)]);
    server.use(serveRouteHint());
    renderAt();
    await screen.findByRole("heading", { name: "Value per group" });
    expect(routeHintCalls).toBe(0);
    cleanup();

    // Account-grouped quota monitor: resolves friendly harness and email in Firings and sheet.
    const quotaMonitor: MonitorOutput = {
      ...threshold,
      id: "00000000-0000-4000-8000-000000000099",
      name: "Quota window nearly used",
      group_by: ["harness", "account", "window"],
    };
    const quotaAlert: AlertOutput = {
      ...firingFixture(quotaMonitor, "critical", 1),
      state: {
        kind: "firing",
        alert_id: "00000000-0000-4000-8000-000000000098",
        target: {
          kind: "group",
          group: [
            { dimension: "harness", value: "claude-code" },
            { dimension: "account", value: accountUuid },
            { dimension: "window", value: "five_hour" },
          ],
        },
        severity: "critical",
        unit: "percent",
        fired_at: new Date(NOW - 3_600_000).toISOString(),
        value: 94,
      },
    };
    const quotaInboxItem: InboxItemOutput = {
      id: "00000000-0000-4000-8000-000000000098",
      fingerprint: quotaAlert.fingerprint ?? `monitors:${quotaMonitor.id}:1`,
      subjects: [{ kind: "monitor", id: quotaMonitor.id }],
      session: null,
      title: quotaMonitor.name,
      is_urgent: true,
      opened_at: new Date(NOW - 3_600_000).toISOString(),
      resolved_at: null,
      acknowledged_at: null,
      mute: null,
      detail: { kind: "alert", alert: quotaAlert },
    };
    serve([quotaMonitor]);
    server.use(
      serveRouteHint(),
      getListAlertsMockHandler({ alerts: [quotaAlert] }),
      getInboxMockHandler({ items: [quotaInboxItem] }),
    );
    renderAt(quotaMonitor.id);

    expect(
      await screen.findByText("Claude Code, odile@larkspur.example, 5-hour window"),
    ).toBeTruthy();
    expect(routeHintCalls).toBe(1);

    fireEvent.click(await screen.findByRole("button", { name: "Open" }));
    const sheet = await screen.findByRole("dialog");
    expect(
      within(sheet).getAllByText("Claude Code, odile@larkspur.example, 5-hour window").length,
    ).toBeGreaterThan(0);
    expect(
      within(sheet).getByText(`harness claude-code, account ${accountUuid}, window five_hour`),
    ).toBeDefined();
    expect(routeHintCalls).toBe(1);
  },
);
