import {
  getInboxMockHandler,
  getListMutesMockHandler,
} from "@scry/api/endpoints/attention/attention.msw";
import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import { EditorView } from "@codemirror/view";
import {
  getBacktestMonitorUrl,
  getCompileMetricUrl,
  getRunQueryUrl,
  getUpdateMonitorUrl,
} from "@scry/api/endpoints/monitors/monitors";
import {
  getCompileMetricMockHandler,
  getCreateMonitorMockHandler,
  getDeleteMonitorMockHandler,
  getDescribeSchemaMockHandler,
  getListActivityMockHandler,
  getListAlertsMockHandler,
  getListMonitorsMockHandler,
  getRunQueryMockHandler,
  getUpdateMonitorMockHandler,
} from "@scry/api/endpoints/monitors/monitors.msw";
import { CompileRequest, NewMonitor, QueryRequest } from "@scry/api/model";
import type {
  CompiledSql,
  MetricInfoOutput,
  MetricResponse,
  MonitorBacktestOutput,
  MonitorOutput,
} from "@scry/api/model";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import {
  cleanup,
  configure,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { shellHandlers } from "#/test-shell";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { monitorFixture } from "#/lib/monitor-fixtures";
import { mountChart } from "#/components/charts/echarts-engine";
import { DAY_MS } from "#/lib/time-range";
import { getRouter } from "#/router";

// happy-dom has no canvas to draw on, so the chart engine is a stub, as in the other page tests.
vi.mock(import("#/components/charts/echarts-engine"));
vi.mocked(mountChart).mockReturnValue({
  setOption: () => undefined,
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
});

const server = setupServer(...shellHandlers);

// Each test renders the whole app and loads the page's chunk, which takes seconds on a busy machine.
const RENDER_TIMEOUT = { timeout: 20_000 };
configure({ asyncUtilTimeout: 15_000 });

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  server.events.removeAllListeners();
});
afterAll(() => {
  server.close();
});

/** A metric with one value, a share that failed, per tool. */
const FAILURE_RATE: MetricInfoOutput = {
  id: "tools.failure_rate",
  description: "Tool calls that failed",
  dimensions: [{ name: "tool", description: "The tool", class: "meta", is_required: false }],
  values: [
    {
      name: "failure_rate",
      description: "Share of calls that failed",
      unit: "ratio",
      is_additive: false,
      empty_bucket: "gap",
    },
  ],
};

/** A metric with two values, so a monitor on it names one. */
const CALLS: MetricInfoOutput = {
  ...FAILURE_RATE,
  id: "tools.calls",
  description: "Tool calls",
  values: [
    ...FAILURE_RATE.values,
    {
      name: "calls",
      description: "Calls",
      unit: "count",
      is_additive: true,
      empty_bucket: "zero",
    },
  ],
};

const failing = monitorFixture("00000000-0000-4000-8000-000000000001", "Tool failing", {
  isCustom: true,
});
const builtIn = monitorFixture("00000000-0000-4000-8000-000000000002", "Agent looping");

/** A problem the API answers a refused body with. */
function refusal(errors: Array<{ field: string; message: string }>) {
  return {
    type: "/problems/validation",
    title: "Validation failed",
    status: 422,
    detail: null,
    errors,
  };
}

/** What ClickHouse read for each answer to a query. */
const READ = { rows_read: 1_400_000, bytes_read: 62_100_000, elapsed_ms: 84 };

/** What the monitor reads: the range each run reads, and how long before now it ends. */
interface MonitorRead {
  readonly rangeSeconds: number;
  readonly delaySeconds: number;
}

/**
 * Serves what the editor and the Monitors page it returns to read: `monitors`, a registry of two
 * metrics, the chart's last 24 hours of the metric asked for, and the groups the first monitor
 * reads. Only the query a run of `read` makes, grouped by tool over the range that ends
 * `read.delaySeconds` ago, gets its three groups (a ratio of 0.564, 0.3 and 0), and only the first
 * time: a later read answers a github group of 0.9, so a read the preview makes again shows in its
 * rows.
 */
function serveEditor(
  monitors: MonitorOutput[],
  { rangeSeconds, delaySeconds }: MonitorRead = { rangeSeconds: 3600, delaySeconds: 60 },
) {
  let reads = 0;
  const [first] = monitors;
  const monitorsQuery = first?.query.source === "metric" ? first.query : null;
  server.use(
    getListMetricsMockHandler({ metrics: [FAILURE_RATE, CALLS], time_zones: ["UTC"] }),
    getListMonitorsMockHandler(() => ({ monitors })),
    getListAlertsMockHandler({ alerts: [] }),
    getListActivityMockHandler({ monitors: [] }),
    getListMutesMockHandler({ mutes: [] }),
    getInboxMockHandler({ items: [] }),
    getDescribeSchemaMockHandler({ tables: [] }),
    getMetricMockHandler(({ params, request }): MetricResponse => {
      const { metricId } = params;
      const search = new URL(request.url).searchParams;
      const from = search.get("from") ?? "";
      const to = search.get("to") ?? "";
      const metric = [FAILURE_RATE, CALLS].find(({ id }) => id === metricId);
      if (metric === undefined) throw new Error(`cannot answer metric ${metricId}`);
      // Only the preview's read, the last 24 hours in 15-minute buckets by tool, has data.
      const endsNow = Date.now() - Date.parse(to);
      const isPreviewsRange =
        Date.parse(to) - Date.parse(from) === DAY_MS &&
        endsNow >= 0 &&
        endsNow < 60_000 &&
        search.get("bucket") === "15m" &&
        search.getAll("group_by").join() === "tool" &&
        search.getAll("filter").length === 0;
      return {
        metric: metricId,
        from,
        to,
        bucket: { count: 15, unit: "minute", time_zone: "UTC" },
        dimensions: ["tool"],
        values: metric.values,
        series: isPreviewsRange
          ? [
              {
                dimensions: ["playwright"],
                points: [{ start: from, samples: 30, values: metric.values.map(() => 0.5) }],
              },
            ]
          : [],
        next_page_token: null,
      };
    }),
    getRunQueryMockHandler(async ({ request }) => {
      const body = QueryRequest.parse(await request.json());
      const rangeEndMs = Date.parse(body.range_end);
      // The range ends the delay before the moment the route loaded, within a minute of it.
      const endsAfterDelay = Date.now() - rangeEndMs - delaySeconds * 1000;
      const isRunsRange =
        body.query.source === "metric" &&
        body.query.metric_id === monitorsQuery?.metric_id &&
        body.query.value_name === monitorsQuery.value_name &&
        JSON.stringify(body.query.filters) === JSON.stringify(monitorsQuery.filters) &&
        body.group_by?.join() === "tool" &&
        rangeEndMs - Date.parse(body.range_start) === rangeSeconds * 1000 &&
        endsAfterDelay >= 0 &&
        endsAfterDelay < 60_000;
      reads += 1;
      return {
        column_types: ["String", "UInt64", "Nullable(Float64)"],
        columns: ["tool", "samples", "value"],
        rows: isRunsRange
          ? [
              ["playwright", 30, 0.564],
              ["github", 38, reads === 1 ? 0.3 : 0.9],
              ["WebFetch", 64, 0],
            ]
          : [],
        is_truncated: false,
        read: READ,
      };
    }),
  );
}

function renderAt(path: string) {
  const router = getRouter();
  router.update({ ...router.options, history: createMemoryHistory({ initialEntries: [path] }) });
  // The root route renders the whole document, so it mounts on `document` as in the browser.
  render(<RouterProvider router={router} />, { container: document });
}

/** The text input named `name`, once the form has rendered. */
async function inputNamed(name: string): Promise<HTMLInputElement> {
  const input = await screen.findByRole("textbox", { name });
  if (!(input instanceof HTMLInputElement)) throw new Error(`${name} is no input`);
  return input;
}

function typeInto(input: HTMLInputElement, text: string) {
  fireEvent.change(input, { target: { value: text } });
}

/** The preview section's footer, which counts its groups and says what the read cost. */
function previewFooter(): HTMLElement | null {
  return (
    screen.getByRole("heading", { name: "Preview" }).closest("section")?.querySelector("footer") ??
    null
  );
}

/** Opens the info tip named `name`, whose card holds a setting's or section's explanation. */
async function openTip(name: string) {
  fireEvent.click(await screen.findByRole("button", { name }));
}

/** Whether `control` refuses input, as a native or an ARIA control says it. */
function isDisabled(control: HTMLElement): boolean {
  return control.hasAttribute("disabled") || control.getAttribute("aria-disabled") === "true";
}

/** The table row that names `group`. */
async function rowOf(group: string): Promise<HTMLElement> {
  // The chart's legend names each group too; the table's row is the one inside a `tr`.
  return waitFor(() => {
    const [row] = screen.getAllByText(group).flatMap((element) => element.closest("tr") ?? []);
    if (row === undefined) throw new Error(`no row names ${group}`);
    return row;
  });
}

test("a new monitor saves the request the form shows", RENDER_TIMEOUT, async () => {
  serveEditor([failing]);
  const created: unknown[] = [];
  server.use(
    getCreateMonitorMockHandler(async ({ request }) => {
      const body = NewMonitor.parse(await request.json());
      created.push(body);
      return {
        ...failing,
        ...body,
        id: "00000000-0000-4000-8000-000000000009",
        origin: { kind: "custom" },
      };
    }),
  );
  renderAt("/monitors/new?kind=threshold");

  typeInto(await inputNamed("Name"), "Tools failing a lot");
  fireEvent.click(await screen.findByRole("combobox", { name: "Metric" }));
  fireEvent.click(await screen.findByRole("option", { name: "tools.failure_rate" }));
  fireEvent.click(await screen.findByRole("button", { name: "tool" }));
  typeInto(await inputNamed("Critical value"), "50");
  typeInto(await inputNamed("Critical resolves at"), "40");
  fireEvent.click(screen.getByRole("button", { name: "Add warning" }));
  typeInto(await inputNamed("Warning value"), "25");
  fireEvent.click(screen.getByRole("button", { name: "5 min" }));
  expect(
    screen.getByText(
      "when a group's value is at least 50.0%, resolving once it is back below 40.0%",
      { exact: false },
    ),
  ).toBeTruthy();

  fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));
  // Saved, it returns to Monitors.
  expect(await screen.findByRole("heading", { name: "Monitors by state" })).toBeTruthy();
  expect(created).toEqual([
    {
      name: "Tools failing a lot",
      category: "behaviour",
      condition: {
        kind: "threshold",
        comparison: "at_least",
        min_count: 0,
        thresholds: {
          critical: { value: 0.5, resolve_at: 0.4 },
          warning: { value: 0.25, resolve_at: null },
        },
      },
      query: { source: "metric", metric_id: "tools.failure_rate", value_name: null, filters: [] },
      group_by: ["tool"],
      range_seconds: 3600,
      every_seconds: 300,
      delay_seconds: 60,
      trigger_after_runs: 1,
      trigger_from_runs: 1,
      on_no_data: "resolve",
      is_per_group: true,
      disabled_until: null,
      setting_key: null,
      description: "",
      is_enabled: true,
    },
  ]);
});

test(
  "an edit is sent only when Save is pressed, as the monitor with the edit laid over it",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    const replaced: unknown[] = [];
    server.use(
      getUpdateMonitorMockHandler(async ({ request }) => {
        replaced.push(NewMonitor.parse(await request.json()));
        return failing;
      }),
    );
    renderAt(`/monitors/${failing.id}/edit`);

    const name = await inputNamed("Name");
    expect(name.value).toBe("Tool failing");
    typeInto(name, "Tool failing hard");
    // The preview has read by now, and nothing was saved.
    expect(await rowOf("playwright")).toBeTruthy();
    expect(replaced).toEqual([]);

    fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));
    expect(await screen.findByRole("heading", { name: "Monitors by state" })).toBeTruthy();
    const { id: _id, origin: _origin, ...saved } = failing;
    expect(replaced).toEqual([{ ...saved, name: "Tool failing hard" }]);
  },
);

test(
  "a built-in monitor's definition is locked, and Duplicate to edit copies it as it is typed, off",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([builtIn]);
    const created: unknown[] = [];
    const copy: MonitorOutput = {
      ...builtIn,
      id: "00000000-0000-4000-8000-000000000009",
      name: "Agent looping copy",
      origin: { kind: "custom" },
    };
    server.use(
      getCreateMonitorMockHandler(async ({ request }) => {
        created.push(NewMonitor.parse(await request.json()));
        // The list now holds the copy, which the editor of its id reads.
        serveEditor([builtIn, copy]);
        return copy;
      }),
    );
    renderAt(`/monitors/${builtIn.id}/edit`);

    const name = await inputNamed("Name");
    expect(isDisabled(name)).toBe(true);
    expect(screen.queryByRole("combobox", { name: "Metric" })).toBeNull();
    expect(screen.getByText("tools.calls")).toBeTruthy();
    // What the monitor is stays locked: its category, value, groups, comparison, minimum and
    // grouping of alerts.
    const locked = [
      screen.getByRole("button", { name: "Behaviour" }),
      screen.getByRole("button", { name: "failure_rate" }),
      screen.getByRole("button", { name: "tool" }),
      screen.getByRole("button", { name: "At least" }),
      screen.getByRole("textbox", { name: "Minimum samples" }),
      screen.getByRole("switch", { name: "One alert per group" }),
    ];
    expect(locked.map(isDisabled)).toEqual([true, true, true, true, true, true]);
    // A built-in monitor keeps no Delete, and its levels and schedule still change.
    expect(screen.queryByRole("button", { name: "Delete monitor" })).toBeNull();
    const critical = await inputNamed("Critical value");
    const open = [
      critical,
      await inputNamed("Delay"),
      screen.getByRole("button", { name: "5 min" }),
    ];
    expect(open.map(isDisabled)).toEqual([false, false, false]);

    // The copy has what is typed in the form, not what is stored.
    typeInto(critical, "30");
    fireEvent.click(screen.getByRole("button", { name: "Duplicate to edit" }));
    expect(await screen.findByRole("link", { name: "Agent looping copy" })).toBeTruthy();
    expect(created).toHaveLength(1);
    expect(created[0]).toMatchObject({
      name: "Agent looping copy",
      group_by: ["tool"],
      condition: { thresholds: { critical: { value: 0.3 } } },
      // Beside its original it would run too, so it starts off.
      is_enabled: false,
    });
    expect(isDisabled(await inputNamed("Name"))).toBe(false);
    expect(await screen.findByRole("combobox", { name: "Metric" })).toBeTruthy();
  },
);

test(
  "the preview judges each group against the condition as it is typed",
  RENDER_TIMEOUT,
  async () => {
    const twoLevels: MonitorOutput = {
      ...failing,
      condition: {
        kind: "threshold",
        comparison: "at_least",
        min_count: 0,
        thresholds: {
          critical: { value: 0.5, resolve_at: 0.4 },
          warning: { value: 0.25, resolve_at: null },
        },
      },
    };
    serveEditor([twoLevels]);
    renderAt(`/monitors/${twoLevels.id}/edit`);

    expect(await screen.findByText("last 24 hours")).toBeTruthy();
    expect(within(await rowOf("playwright")).getByText("Critical")).toBeTruthy();
    expect(within(await rowOf("github")).getByText("Warning")).toBeTruthy();
    expect(within(await rowOf("WebFetch")).getByText("OK")).toBeTruthy();
    expect(within(await rowOf("playwright")).getByText("56.4%")).toBeTruthy();
    const footer = previewFooter();
    expect(footer?.textContent).toBe("3 groups, 2 crossingread 1.4M rows, 59.2 MiB 84 ms");

    // The levels move with the typing, without a new read (which would show github at 90%): 0.3
    // now reaches the critical line.
    typeInto(await inputNamed("Critical value"), "30");
    expect(await within(await rowOf("github")).findByText("Critical")).toBeTruthy();
    expect(within(await rowOf("github")).getByText("30.0%")).toBeTruthy();
    expect(within(await rowOf("WebFetch")).getByText("OK")).toBeTruthy();
  },
);

test(
  "a refused save shows each problem beside its field, or above the form when it names a field the form lacks",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    server.use(
      http.put(`*${getUpdateMonitorUrl(failing.id)}`, () =>
        HttpResponse.json(
          refusal([
            { field: "/delay_seconds", message: "a delay is at most 5 seconds" },
            { field: "/query/filters", message: "the metric has no such dimension" },
          ]),
          { status: 422 },
        ),
      ),
    );
    renderAt(`/monitors/${failing.id}/edit`);

    fireEvent.click(await screen.findByRole("button", { name: /^(Save|Create monitor)$/u }));
    expect(
      await screen.findByRole("textbox", {
        name: "Delay",
        description: "a delay is at most 5 seconds",
      }),
    ).toBeTruthy();
    // The one that names no field of the form comes first, above the form.
    const [first] = screen.getAllByRole("alert");
    expect(first?.textContent).toBe("the metric has no such dimension");
    // Still on the editor, with its form.
    expect((await inputNamed("Name")).value).toBe("Tool failing");
  },
);

/** The editor's Backtest panel, once the page has rendered. */
async function backtestPanel(): Promise<HTMLElement> {
  const backtest = (await screen.findByRole("heading", { name: "Backtest" })).closest("section");
  if (backtest === null) throw new Error("the backtest heading sits in no section");
  return backtest;
}

/** The 503 the server answers while another backtest runs. */
const BUSY = {
  type: "/problems/busy",
  title: "Busy",
  status: 503,
  detail: "another backtest is running",
  errors: [],
  retry_after: 60,
};

/** What ClickHouse read for each run of a backtest: 7 d's 10,080 runs read under 8 GiB. */
const RUN_READ = { rows_read: 16_384, bytes_read: 411_860, elapsed_ms: 19 };

/**
 * A backtest of `count` runs every `everySeconds`, the last one due at the start of this minute,
 * that took `elapsedMs`: each run returned a group that crossed, and `alerts` are its episodes.
 */
function backtestOf(
  count: number,
  everySeconds: number,
  { elapsedMs, alerts = [] }: { elapsedMs: number; alerts?: MonitorBacktestOutput["alerts"] },
): MonitorBacktestOutput {
  const lastMs = Math.floor(Date.now() / 60_000) * 60_000;
  return {
    runs: Array.from({ length: count }, (_, index) => {
      const dueAt = new Date(lastMs - (count - 1 - index) * everySeconds * 1000).toISOString();
      return {
        scheduled_at: dueAt,
        ran_at: dueAt,
        range_start: dueAt,
        range_end: dueAt,
        status: { kind: "ok" },
        groups_returned: 1,
        crossing: [
          { group: [{ dimension: "tool", value: "playwright" }], severity: "critical", value: 6 },
        ],
        alert_ids: [],
        read: RUN_READ,
      };
    }),
    alerts,
    span_seconds: count * everySeconds,
    bytes_read: count * RUN_READ.bytes_read,
    elapsed_ms: elapsedMs,
    probe_elapsed_ms: elapsedMs / count,
    probe_bytes_read: RUN_READ.bytes_read,
    time_budget_ms: 60_000,
    read_budget_bytes: 8 * 2 ** 30,
  };
}

test(
  "a backtest refused for its span shows the server's reason with no Retry, while a busy one says so and offers Retry",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    const backtestUrl = `*${getBacktestMonitorUrl()}`;
    const sentSpans: Array<string | null> = [];
    server.use(
      http.post(backtestUrl, ({ request }) => {
        sentSpans.push(new URL(request.url).searchParams.get("span_seconds"));
        return HttpResponse.json(
          refusal([
            {
              field: "/span_seconds",
              message:
                "needs 120 runs, about 246 s at this monitor's measured rate, past the 60 s budget",
            },
          ]),
          { status: 422 },
        );
      }),
    );
    renderAt(`/monitors/${failing.id}/edit`);
    const backtest = await backtestPanel();

    fireEvent.click(await within(backtest).findByRole("button", { name: "Run backtest" }));
    const refused = await within(backtest).findByRole("alert");
    // The span asked for is the one the panel names: 2 h.
    expect(sentSpans).toEqual(["7200"]);
    expect(refused.querySelector("p")?.textContent).toBe(
      "2 h needs 120 runs, about 246 s at this monitor's measured rate, past the 60 s budget.",
    );
    // The row cuts a long refusal to one line, so its tooltip holds the whole of it.
    expect(within(refused).getByRole("button", { name: "Error details" })).toBeTruthy();
    expect(within(refused).queryByRole("button", { name: "Retry" })).toBeNull();

    // A refusal measures no rate, so a longer span still runs, and it sends its own seconds.
    fireEvent.click(within(backtest).getByRole("button", { name: "24 h" }));
    fireEvent.click(within(backtest).getByRole("button", { name: "Run backtest" }));
    await waitFor(() => {
      expect(within(backtest).getByRole("alert").querySelector("p")?.textContent).toBe(
        "24 h needs 120 runs, about 246 s at this monitor's measured rate, past the 60 s budget.",
      );
    });
    expect(sentSpans).toEqual(["7200", "86400"]);

    server.use(
      http.post(backtestUrl, () =>
        HttpResponse.json(BUSY, {
          status: 503,
          headers: { "content-type": "application/problem+json" },
        }),
      ),
    );
    fireEvent.click(within(backtest).getByRole("button", { name: "Run backtest" }));
    const busy = await within(backtest).findByRole("alert");
    expect(await within(busy).findByRole("button", { name: "Retry" })).toBeTruthy();
    expect(busy.querySelector("p")?.textContent).toBe("scry is busy. Try again in a moment.");
  },
);

test(
  "a backtest the server refuses for a field of the draft names the field's reason in its details",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    server.use(
      http.post(`*${getBacktestMonitorUrl()}`, () =>
        HttpResponse.json(refusal([{ field: "/query", message: "no metric tools.gone" }]), {
          status: 422,
        }),
      ),
    );
    renderAt(`/monitors/${failing.id}/edit`);
    const backtest = await backtestPanel();

    fireEvent.click(await within(backtest).findByRole("button", { name: "Run backtest" }));
    const failed = await within(backtest).findByRole("alert");
    expect(failed.querySelector("p")?.textContent).toBe("scry couldn't read this request.");
    fireEvent.click(within(failed).getByRole("button", { name: "Error details" }));
    expect(await screen.findByText("no metric tools.gone")).toBeTruthy();
  },
);

test(
  "a backtest's measured rate disables each span past its budget, with the reason, until the draft changes, and an edit sends no backtest",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    const backtestUrl = `*${getBacktestMonitorUrl()}`;
    let sent = 0;
    server.use(
      http.post(backtestUrl, () => {
        sent += 1;
        // 19.2 ms a run: 24 h's 1,440 runs fit the minute, 7 d's 10,080 don't.
        return HttpResponse.json(backtestOf(120, 60, { elapsedMs: 2300 }));
      }),
    );
    renderAt(`/monitors/${failing.id}/edit`);
    const backtest = await backtestPanel();

    fireEvent.click(await within(backtest).findByRole("button", { name: "Run backtest" }));
    const wouldAlert = await within(backtest).findByText("Would alert");
    expect(wouldAlert.nextElementSibling?.textContent).toBe("0");
    const week = within(backtest).getByRole("button", { name: "7 d" });
    expect(week.hasAttribute("data-disabled")).toBe(true);
    expect(week.getAttribute("title")).toBe(
      "7 d needs 10,080 runs, about 194 s at this monitor's measured rate, past the 60 s budget.",
    );
    expect(
      within(backtest).getByRole("button", { name: "24 h" }).hasAttribute("data-disabled"),
    ).toBe(false);

    // A busy answer measures nothing, so the draft's last measurement still holds.
    server.use(
      http.post(backtestUrl, () => {
        sent += 1;
        return HttpResponse.json(BUSY, {
          status: 503,
          headers: { "content-type": "application/problem+json" },
        });
      }),
    );
    fireEvent.click(within(backtest).getByRole("button", { name: "Run backtest" }));
    expect(await within(backtest).findByRole("alert")).toBeTruthy();
    expect(
      within(backtest).getByRole("button", { name: "7 d" }).hasAttribute("data-disabled"),
    ).toBe(true);

    // An edit makes the measurement another draft's, and runs no backtest of its own: the busy
    // row stays, where a request would have put the panel in its pending state.
    typeInto(await inputNamed("Name"), "Tool failing often");
    await waitFor(() => {
      expect(
        within(backtest).getByRole("button", { name: "7 d" }).hasAttribute("data-disabled"),
      ).toBe(false);
    });
    expect(within(backtest).getByRole("alert")).toBeTruthy();
    expect(
      within(backtest).getByRole("button", { name: "Run backtest" }).hasAttribute("aria-busy"),
    ).toBe(false);
    expect(sent).toBe(2);
  },
);

// A 2 h backtest every 60 s whose answer measured its newest run and named its budgets: the
// editor estimates 24 h's 1,440 runs at the newest run's figures, not the backtest's average.
test.each([
  {
    case: "a newest run of 50 ms beside others of 20 ms, past the time budget",
    measured: { elapsed_ms: 50 + 119 * 20, probe_elapsed_ms: 50 },
    dayRefusal:
      "24 h needs 1,440 runs, about 72 s at this monitor's measured rate, past the 60 s budget.",
  },
  {
    case: "a time budget of 30 s",
    measured: { probe_elapsed_ms: 25, time_budget_ms: 30_000 },
    dayRefusal:
      "24 h needs 1,440 runs, about 36 s at this monitor's measured rate, past the 30 s budget.",
  },
  {
    case: "a newest run reading 4 MiB against a read budget of 4 GiB",
    measured: { probe_bytes_read: 4 * 2 ** 20, read_budget_bytes: 4 * 2 ** 30 },
    dayRefusal:
      "24 h needs 1,440 runs, about 5.6 GiB read at this monitor's measured rate, past the 4 GiB budget.",
  },
])(
  "a backtest disables a span past the answer's budgets at its newest run's figures: $case",
  RENDER_TIMEOUT,
  async ({ measured, dayRefusal }) => {
    serveEditor([failing]);
    server.use(
      http.post(`*${getBacktestMonitorUrl()}`, () =>
        HttpResponse.json({
          ...backtestOf(120, 60, { elapsedMs: 2300 }),
          ...measured,
        } satisfies MonitorBacktestOutput),
      ),
    );
    renderAt(`/monitors/${failing.id}/edit`);
    const backtest = await backtestPanel();

    fireEvent.click(await within(backtest).findByRole("button", { name: "Run backtest" }));
    expect(await within(backtest).findByText("Would alert")).toBeTruthy();
    const day = within(backtest).getByRole("button", { name: "24 h" });
    expect(day.hasAttribute("data-disabled")).toBe(true);
    expect(day.getAttribute("title")).toBe(dayRefusal);
  },
);

test(
  "a backtest whose every span passes the budget, or whose monitor runs less often than its longest span, can't run and says why",
  RENDER_TIMEOUT,
  async () => {
    const eightDaily = { ...builtIn, every_seconds: 8 * 86_400 };
    serveEditor([failing, eightDaily]);
    server.use(
      http.post(`*${getBacktestMonitorUrl()}`, () =>
        HttpResponse.json(backtestOf(120, 60, { elapsedMs: 65_000 })),
      ),
    );
    renderAt(`/monitors/${failing.id}/edit`);
    const backtest = await backtestPanel();

    fireEvent.click(await within(backtest).findByRole("button", { name: "Run backtest" }));
    expect(
      await within(backtest).findByText(
        "2 h needs 120 runs, about 65 s at this monitor's measured rate, past the 60 s budget.",
      ),
    ).toBeTruthy();
    expect(
      within(backtest).getByRole("button", { name: "Run backtest" }).hasAttribute("disabled"),
    ).toBe(true);

    cleanup();
    renderAt(`/monitors/${eightDaily.id}/edit`);
    const eightDailyBacktest = await backtestPanel();
    expect(
      await within(eightDailyBacktest).findByText(
        "A backtest replays at most 7 d, less than this monitor's period of 8 d.",
      ),
    ).toBeTruthy();
    expect(
      within(eightDailyBacktest)
        .getByRole("button", { name: "Run backtest" })
        .hasAttribute("disabled"),
    ).toBe(true);
  },
);

test(
  "a failed backtest offers no Retry once the draft's measured rate puts every span past a budget",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    const backtestUrl = `*${getBacktestMonitorUrl()}`;
    let sent = 0;
    server.use(
      http.post(backtestUrl, () => {
        sent += 1;
        return HttpResponse.json(backtestOf(120, 60, { elapsedMs: 65_000 }));
      }),
    );
    renderAt(`/monitors/${failing.id}/edit`);
    const backtest = await backtestPanel();
    fireEvent.click(await within(backtest).findByRole("button", { name: "Run backtest" }));
    const spanRefusal =
      "2 h needs 120 runs, about 65 s at this monitor's measured rate, past the 60 s budget.";
    expect(await within(backtest).findByText(spanRefusal)).toBeTruthy();

    // An edit makes the measurement another draft's, so 2 h runs again, and the server is busy.
    server.use(
      http.post(backtestUrl, () => {
        sent += 1;
        return HttpResponse.json(BUSY, {
          status: 503,
          headers: { "content-type": "application/problem+json" },
        });
      }),
    );
    const name = await inputNamed("Name");
    typeInto(name, "Tool failing often");
    await waitFor(() => {
      expect(
        within(backtest).getByRole("button", { name: "Run backtest" }).hasAttribute("disabled"),
      ).toBe(false);
    });
    fireEvent.click(within(backtest).getByRole("button", { name: "Run backtest" }));
    expect(
      await within(await within(backtest).findByRole("alert")).findByRole("button", {
        name: "Retry",
      }),
    ).toBeTruthy();

    // Undoing the edit brings the measurement back: the busy row gives way to why no span runs.
    typeInto(name, failing.name);
    expect(await within(backtest).findByText(spanRefusal)).toBeTruthy();
    expect(within(backtest).queryByRole("button", { name: "Retry" })).toBeNull();
    expect(sent).toBe(2);
  },
);

test(
  "a one-run backtest draws its run at the end of the period it replayed, and counts firing and resolved episodes as alerts but not a pending one",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    const backtested = backtestOf(1, 60, { elapsedMs: 40 });
    const [run] = backtested.runs;
    if (run === undefined) throw new Error("a backtest of one run has a run");
    server.use(
      http.post(`*${getBacktestMonitorUrl()}`, () =>
        HttpResponse.json({
          ...backtested,
          alerts: [
            {
              monitor_id: "00000000-0000-0000-0000-000000000000",
              name: failing.name,
              category: "behaviour",
              subject: "monitor:00000000-0000-0000-0000-000000000000",
              fingerprint: null,
              state: {
                kind: "pending",
                alert_id: "00000000-0000-8000-8000-000000000001",
                target: { kind: "group", group: [{ dimension: "tool", value: "playwright" }] },
                severity: "critical",
                unit: "ratio",
                pending_since: run.ran_at,
                value: 6,
              },
            },
            {
              monitor_id: "00000000-0000-0000-0000-000000000000",
              name: failing.name,
              category: "behaviour",
              subject: "monitor:00000000-0000-0000-0000-000000000000",
              fingerprint: null,
              state: {
                kind: "firing",
                alert_id: "00000000-0000-8000-8000-000000000002",
                target: { kind: "group", group: [{ dimension: "tool", value: "bash" }] },
                severity: "critical",
                unit: "ratio",
                fired_at: run.ran_at,
                value: 7,
              },
            },
            {
              monitor_id: "00000000-0000-0000-0000-000000000000",
              name: failing.name,
              category: "behaviour",
              subject: "monitor:00000000-0000-0000-0000-000000000000",
              fingerprint: null,
              state: {
                kind: "resolved",
                alert_id: "00000000-0000-8000-8000-000000000003",
                target: { kind: "group", group: [{ dimension: "tool", value: "grep" }] },
                severity: "critical",
                unit: "ratio",
                fired_at: run.ran_at,
                resolved_at: run.ran_at,
                value: 5,
              },
            },
          ],
        } satisfies MonitorBacktestOutput),
      ),
    );
    renderAt(`/monitors/${failing.id}/edit`);
    const backtest = await backtestPanel();

    fireEvent.click(await within(backtest).findByRole("button", { name: "Run backtest" }));
    const wouldAlert = await within(backtest).findByText("Would alert");
    expect(wouldAlert.nextElementSibling?.textContent).toBe("2");
    // The lane marks failed runs as well as runs with rows, so it names them notable.
    expect(within(backtest).getByText("Notable runs")).toBeTruthy();
    // The run's mark, a point, unlike the episode's, which has a width.
    const mark = backtest.querySelector<HTMLElement>("[style*='--x']:not([style*='--w'])");
    expect(mark?.style.getPropertyValue("--x")).toBe("100%");
  },
);

test(
  "an empty new monitor's Create puts the focus on the first field it refuses, the metric marked too",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    renderAt("/monitors/new?kind=threshold");

    const name = await inputNamed("Name");
    fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));
    await waitFor(() => {
      expect(document.activeElement).toBe(name);
    });
    expect(name.getAttribute("aria-invalid")).toBe("true");
    expect(screen.getByRole("combobox", { name: "Metric" }).getAttribute("aria-invalid")).toBe(
      "true",
    );
    // The warning level's info tip is named for it, not for "this setting".
    expect(screen.getByRole("button", { name: "About warning" })).toBeTruthy();
  },
);

test("text that isn't a number is refused before it is sent", RENDER_TIMEOUT, async () => {
  serveEditor([failing]);
  renderAt(`/monitors/${failing.id}/edit`);

  typeInto(await inputNamed("Critical value"), "five");
  fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));
  expect(await screen.findByText("Enter a number, such as 50")).toBeTruthy();
  // The input's description is the error, as the Delay's is.
  expect(
    screen.getByRole("textbox", {
      name: "Critical value",
      description: "Enter a number, such as 50",
    }),
  ).toBeTruthy();
});

test(
  "a person's monitor is deleted only once the dialog asks and is answered",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    let deleted = 0;
    server.use(
      getDeleteMonitorMockHandler(() => {
        deleted += 1;
      }),
    );
    renderAt(`/monitors/${failing.id}/edit`);

    fireEvent.click(await screen.findByRole("button", { name: "Delete monitor" }));
    expect(await screen.findByText("Delete Tool failing?")).toBeTruthy();
    expect(deleted).toBe(0);
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(await screen.findByRole("heading", { name: "Monitors by state" })).toBeTruthy();
    await waitFor(() => {
      expect(deleted).toBe(1);
    });
  },
);

/** The Kind card named `kind`, which says what it does after its name. */
async function kindCard(kind: "Threshold" | "Match"): Promise<HTMLElement> {
  return screen.findByRole("button", { name: new RegExp(`^${kind}`, "u") });
}

/** A built-in match monitor as scry seeds "Agent looping": parameters, a key of several columns. */
const looping: MonitorOutput = {
  ...builtIn,
  id: "00000000-0000-4000-8000-000000000005",
  condition: { kind: "match", severity: "warning" },
  query: {
    source: "sql",
    sql: "SELECT session_id, turn_id, tool, count() AS calls FROM tool_calls HAVING calls >= {failed_calls_min:UInt32}",
    parameters: [{ name: "failed_calls_min", type: "UInt32", value: "3", default: "3" }],
  },
  group_by: ["session_id", "turn_id", "tool"],
};

/** Answers every read of the preview with `rows` under `columns`, and records the requests. */
function serveRows(columns: string[], rows: unknown[][], read: QueryRequest[] = []) {
  server.use(
    getRunQueryMockHandler(async ({ request }) => {
      read.push(QueryRequest.parse(await request.json()));
      return {
        columns,
        column_types: columns.map((column) => (column === "calls" ? "UInt64" : "String")),
        rows,
        is_truncated: false,
        read: READ,
      };
    }),
  );
}

test(
  "a built-in match monitor loads with its kind, severity, key and SQL locked, and its parameters editable",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([looping]);
    serveRows(
      ["session_id", "turn_id", "tool", "calls"],
      [
        ["s1", "t1", "Bash", 4],
        ["s1", "t1", "Edit", 5],
        ["s2", "t2", "Bash", 3],
      ],
    );
    renderAt(`/monitors/${looping.id}/edit`);

    expect((await kindCard("Match")).getAttribute("aria-pressed")).toBe("true");
    const locked = [
      await kindCard("Threshold"),
      await kindCard("Match"),
      screen.getByRole("button", { name: "Warning" }),
      screen.getByRole("button", { name: "session_id", pressed: true }),
      screen.getByRole("button", { name: "turn_id", pressed: true }),
      screen.getByRole("button", { name: "tool", pressed: true }),
      screen.getByRole("button", { name: "calls", pressed: false }),
    ];
    expect(locked.map(isDisabled)).toEqual([true, true, true, true, true, true, true]);
    expect(
      screen.getByText("Every row opens a Warning alert, one per session_id, turn_id, and tool."),
    ).toBeTruthy();
    expect(
      (await screen.findByRole("textbox", { name: "SQL" })).getAttribute("aria-readonly"),
    ).toBe("true");
    // The key is picked in the condition, a match monitor reads SQL only, and it has no groups.
    expect(screen.queryByRole("textbox", { name: "Group by" })).toBeNull();
    expect(screen.queryByRole("group", { name: "Query" })).toBeNull();
    expect(screen.queryByRole("switch", { name: "One alert per group" })).toBeNull();
    // Its grouping of alerts is part of its definition too.
    const perKey = screen.getByRole("switch", { name: "One alert per key" });
    expect(perKey.getAttribute("aria-checked")).toBe("true");
    expect(isDisabled(perKey)).toBe(true);
    // What a person may change on a built-in monitor stays open.
    expect(isDisabled(await inputNamed("failed_calls_min value"))).toBe(false);
    expect(isDisabled(await inputNamed("Delay"))).toBe(false);

    // Each row says it opens an alert, and the footer counts the rows and the alerts.
    expect(await screen.findAllByText("Opens an alert")).toHaveLength(3);
    expect(screen.getAllByText("key")).toHaveLength(3);
    expect(screen.getAllByText("shown")).toHaveLength(1);
    expect(screen.getByText(/runs with/u).closest("footer")?.textContent).toContain(
      "3 rows, 3 would open alerts",
    );
  },
);

test(
  "a new match monitor keys by the session, turn and call ids of its first answer, once, and counts distinct keys",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    const read: QueryRequest[] = [];
    serveRows(
      ["session_id", "call_id", "tool"],
      [
        ["s1", "c1", "Bash"],
        ["s1", "c1", "Edit"],
        ["s1", "c2", "Bash"],
        ["s2", "c1", "Bash"],
      ],
      read,
    );
    renderAt("/monitors/new?kind=match");

    // It starts as a Critical match over SQL with none written, so it reads nothing yet.
    expect((await kindCard("Match")).getAttribute("aria-pressed")).toBe("true");
    expect(screen.queryByRole("group", { name: "Query" })).toBeNull();
    expect(screen.getByText("Run the query to list its columns.")).toBeTruthy();
    expect(screen.getByText("Every row opens a Critical alert, one for all rows.")).toBeTruthy();
    await writeSql("SELECT session_id, call_id, tool FROM tool_calls");
    // The preview says it is behind once the form holds the SQL, which Run then reads.
    await screen.findByText("the SQL changed: run it to read again");
    fireEvent.click(screen.getByRole("button", { name: "Run" }));

    expect(
      await screen.findByText("Every row opens a Critical alert, one per session_id and call_id."),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "tool", pressed: false })).toBeTruthy();
    expect(screen.getByText(/runs with/u).closest("footer")?.textContent).toContain(
      "4 rows, 3 would open alerts",
    );

    // A person's own key stays, down to none, whatever a later answer has.
    fireEvent.click(screen.getByRole("button", { name: "session_id" }));
    fireEvent.click(screen.getByRole("button", { name: "call_id" }));
    expect(screen.getByText("Every row opens a Critical alert, one for all rows.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    await waitFor(() => {
      expect(read).toHaveLength(2);
    });
    await settledDelay();
    expect(screen.getByText("Every row opens a Critical alert, one for all rows.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "session_id", pressed: false })).toBeTruthy();
    expect(screen.getByText(/runs with/u).closest("footer")?.textContent).toContain(
      "4 rows, 1 would open alerts",
    );
  },
);

test(
  "a new match monitor saves its severity and key, and no threshold fields",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    serveRows(["session_id", "call_id"], [["s1", "c1"]]);
    const created: NewMonitor[] = [];
    // The body as it was sent, since parsing it drops what the schema doesn't name.
    const sent: unknown[] = [];
    server.use(
      getCreateMonitorMockHandler(async ({ request }) => {
        const body: unknown = await request.json();
        sent.push(body);
        created.push(NewMonitor.parse(body));
        return { ...failing, id: "00000000-0000-4000-8000-000000000009" };
      }),
    );
    renderAt("/monitors/new?kind=match");

    typeInto(await inputNamed("Name"), "Calls that never ended");
    await writeSql("SELECT session_id, call_id FROM tool_calls");
    await screen.findByText("the SQL changed: run it to read again");
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    await screen.findByRole("button", { name: "call_id", pressed: true });
    fireEvent.click(screen.getByRole("button", { name: "Warning" }));
    fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));

    expect(await screen.findByRole("heading", { name: "Monitors by state" })).toBeTruthy();
    expect(created).toHaveLength(1);
    expect(created[0]).toMatchObject({
      name: "Calls that never ended",
      condition: { kind: "match", severity: "warning" },
      query: { source: "sql", sql: "SELECT session_id, call_id FROM tool_calls" },
      group_by: ["session_id", "call_id"],
      is_per_group: true,
    });
    expect(sent[0]).toHaveProperty("condition", { kind: "match", severity: "warning" });
  },
);

test(
  "a threshold draft that opens one alert in all keeps that as a match monitor, says so, and the switch turns it on",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    serveRows(
      ["session_id", "call_id"],
      [
        ["s1", "c1"],
        ["s1", "c2"],
        ["s2", "c1"],
      ],
    );
    const created: NewMonitor[] = [];
    server.use(
      getCreateMonitorMockHandler(async ({ request }) => {
        created.push(NewMonitor.parse(await request.json()));
        return { ...failing, id: "00000000-0000-4000-8000-000000000009" };
      }),
    );
    renderAt("/monitors/new?kind=threshold");

    typeInto(await inputNamed("Name"), "Calls that never ended");
    fireEvent.click(await screen.findByRole("switch", { name: "One alert per group" }));
    fireEvent.click(await kindCard("Match"));
    await writeSql("SELECT session_id, call_id FROM tool_calls");
    await screen.findByText("the SQL changed: run it to read again");
    fireEvent.click(screen.getByRole("button", { name: "Run" }));

    // The switch is the match monitor's own, in its words, and the condition says what it does.
    const perKey = await screen.findByRole("switch", { name: "One alert per key" });
    expect(perKey.getAttribute("aria-checked")).toBe("false");
    await openTip("About one alert per key");
    expect(
      await screen.findByText("One alert covers every row, open while any row returns."),
    ).toBeTruthy();
    expect(screen.getByText("Any row opens one Critical alert for all of them.")).toBeTruthy();
    await waitFor(() => {
      expect(screen.getByText(/runs with/u).closest("footer")?.textContent).toContain(
        "3 rows, 1 would open alerts",
      );
    });
    // The rows only match, and no column names an alert.
    expect(screen.getAllByText("Matches")).toHaveLength(3);
    expect(screen.queryByText("Opens an alert")).toBeNull();
    expect(screen.queryByText("key")).toBeNull();
    expect(screen.getAllByText("shown")).toHaveLength(2);

    // Turned on, each distinct key opens its own.
    fireEvent.click(perKey);
    expect(screen.getAllByText("Opens an alert")).toHaveLength(3);
    expect(screen.queryByText("Matches")).toBeNull();
    expect(screen.getAllByText("key")).toHaveLength(2);
    expect(
      screen.getByText("Every row opens a Critical alert, one per session_id and call_id."),
    ).toBeTruthy();
    expect(screen.getByText(/runs with/u).closest("footer")?.textContent).toContain(
      "3 rows, 3 would open alerts",
    );

    fireEvent.click(perKey);
    fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));
    expect(await screen.findByRole("heading", { name: "Monitors by state" })).toBeTruthy();
    expect(created).toMatchObject([{ condition: { kind: "match" }, is_per_group: false }]);
  },
);

test(
  "a match monitor over a metric has no preview of rows, and says to switch its query to SQL",
  RENDER_TIMEOUT,
  async () => {
    const overMetric: MonitorOutput = {
      ...failing,
      condition: { kind: "match", severity: "critical" },
      group_by: [],
    };
    serveEditor([overMetric]);
    renderAt(`/monitors/${overMetric.id}/edit`);

    // The preview and the key columns say the same, and the preview lists no rows.
    const message =
      "A match monitor over a metric opens an alert for every group with data. Switch its query to SQL to preview the rows it matches.";
    expect(await screen.findAllByText(message)).toHaveLength(2);
    expect(screen.queryByText("Run the query to list its columns.")).toBeNull();
    expect(screen.queryByText(/would open alerts/u)).toBeNull();
  },
);

test(
  "toggling a key column keeps the keys already chosen in their order, and puts a new one last",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    serveRows(["call_id", "session_id", "tool"], [["c1", "s1", "Bash"]]);
    renderAt("/monitors/new?kind=match");

    await writeSql("SELECT call_id, session_id, tool FROM tool_calls");
    await screen.findByText("the SQL changed: run it to read again");
    fireEvent.click(screen.getByRole("button", { name: "Run" }));

    // The default key is in the order of the ids, not of the answer's columns, and stays so.
    expect(
      await screen.findByText("Every row opens a Critical alert, one per session_id and call_id."),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "tool" }));
    expect(
      screen.getByText("Every row opens a Critical alert, one per session_id, call_id, and tool."),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "session_id" }));
    expect(
      screen.getByText("Every row opens a Critical alert, one per call_id and tool."),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "session_id" }));
    expect(
      screen.getByText("Every row opens a Critical alert, one per call_id, tool, and session_id."),
    ).toBeTruthy();
  },
);

test(
  "a new monitor's key stays as the person set it when its first answer comes after",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    serveRows(["session_id", "call_id", "tool"], [["s1", "c1", "Bash"]]);
    renderAt("/monitors/new?kind=match");

    // The key is typed as a threshold's group by, then emptied as a match monitor's, before any
    // answer has columns to default it from.
    fireEvent.click(await kindCard("Threshold"));
    typeInto(await inputNamed("Group by"), "tool");
    fireEvent.click(await kindCard("Match"));
    fireEvent.click(await screen.findByRole("button", { name: "tool", pressed: true }));
    await writeSql("SELECT session_id, call_id, tool FROM tool_calls");
    await screen.findByText("the SQL changed: run it to read again");
    fireEvent.click(screen.getByRole("button", { name: "Run" }));

    expect(await screen.findByRole("button", { name: "session_id", pressed: false })).toBeTruthy();
    expect(screen.getByText("Every row opens a Critical alert, one for all rows.")).toBeTruthy();
  },
);

test(
  "a stored match monitor with no key keeps none once the preview answers, and saves none",
  RENDER_TIMEOUT,
  async () => {
    const keyless: MonitorOutput = {
      ...failing,
      condition: { kind: "match", severity: "critical" },
      query: { source: "sql", sql: "SELECT session_id, tool FROM tool_calls", parameters: [] },
      group_by: [],
    };
    serveEditor([keyless]);
    serveRows(
      ["session_id", "tool"],
      [
        ["s1", "Bash"],
        ["s2", "Bash"],
      ],
    );
    const replaced: NewMonitor[] = [];
    server.use(
      getUpdateMonitorMockHandler(async ({ request }) => {
        replaced.push(NewMonitor.parse(await request.json()));
        return keyless;
      }),
    );
    renderAt(`/monitors/${keyless.id}/edit`);

    expect(await screen.findByRole("button", { name: "session_id", pressed: false })).toBeTruthy();
    expect(screen.getByText("Every row opens a Critical alert, one for all rows.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));
    expect(await screen.findByRole("heading", { name: "Monitors by state" })).toBeTruthy();
    expect(replaced).toMatchObject([{ group_by: [] }]);
  },
);

test(
  "a match monitor's SQL that stops returning a key column says so, and the key stays there to unpress",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    let reads = 0;
    server.use(
      getRunQueryMockHandler(() => {
        reads += 1;
        const columns = reads === 1 ? ["session_id", "call_id"] : ["session_id"];
        return {
          columns,
          column_types: columns.map(() => "String"),
          rows: [["s1", "c1"].slice(0, columns.length)],
          is_truncated: false,
          read: READ,
        };
      }),
    );
    renderAt("/monitors/new?kind=match");

    await writeSql("SELECT session_id, call_id FROM tool_calls");
    await screen.findByText("the SQL changed: run it to read again");
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    await screen.findByRole("button", { name: "call_id", pressed: true });

    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    expect(
      await screen.findByText("The query returns no `call_id` column, which the key names."),
    ).toBeTruthy();
    expect(screen.queryByText(/would open alerts/u)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "call_id", pressed: true }));
    await waitFor(() => {
      expect(screen.getByText(/runs with/u).closest("footer")?.textContent).toContain(
        "1 row, 1 would open alerts",
      );
    });
  },
);

test(
  "a match preview that can't be read says it couldn't read the rows",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    server.use(http.post(`*${getRunQueryUrl()}`, () => HttpResponse.text("down", { status: 422 })));
    renderAt("/monitors/new?kind=match");

    await writeSql("SELECT session_id FROM tool_calls");
    await screen.findByText("the SQL changed: run it to read again");
    fireEvent.click(screen.getByRole("button", { name: "Run" }));

    expect(await screen.findByText("Couldn't read the rows from the scry API.")).toBeTruthy();
  },
);

test("a match preview shows a number as a SQL threshold preview does", RENDER_TIMEOUT, async () => {
  serveEditor([failing]);
  serveRows(["session_id", "average", "share"], [["s1", 1234.5678, 0.12345]]);
  renderAt("/monitors/new?kind=match");

  await writeSql("SELECT session_id, average, share FROM tool_calls");
  await screen.findByText("the SQL changed: run it to read again");
  fireEvent.click(screen.getByRole("button", { name: "Run" }));

  expect(await screen.findByText("1,234.568")).toBeTruthy();
  expect(screen.getByText("0.123")).toBeTruthy();
});

test(
  "the no-data setting says what a match monitor's alert is, and the severity waits while it is a threshold monitor",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    renderAt("/monitors/new?kind=match");

    const noData = await screen.findByRole("group", { name: "When a run has no rows" });
    fireEvent.click(within(noData).getByRole("button", { name: "Alert" }));
    await openTip("About when a run has no rows");
    expect(await screen.findByText("The monitor itself fires, at its severity.")).toBeTruthy();
    fireEvent.click(await kindCard("Threshold"));
    expect(screen.getByText("A group with no row fires at the highest level.")).toBeTruthy();

    fireEvent.click(await kindCard("Match"));
    fireEvent.click(await screen.findByRole("button", { name: "Warning" }));
    fireEvent.click(await kindCard("Threshold"));
    fireEvent.click(await kindCard("Match"));
    expect(await screen.findByRole("button", { name: "Warning", pressed: true })).toBeTruthy();
  },
);

/** A threshold monitor on SQL that returns each tool's failures, critical at 5. */
const sqlMonitor: MonitorOutput = {
  ...failing,
  id: "00000000-0000-4000-8000-000000000004",
  name: "Tool failures in SQL",
  query: {
    source: "sql",
    sql: "SELECT tool, count() AS value, count() AS samples FROM records_tool_calls WHERE failed GROUP BY tool HAVING value >= {least:UInt32}",
    parameters: [{ name: "least", type: "UInt32", value: "1", default: "1" }],
  },
};

/** Replaces what the SQL editor holds with `sql`, as typing it would. */
async function writeSql(sql: string) {
  const view = EditorView.findFromDOM(await screen.findByRole("textbox", { name: "SQL" }));
  if (view === null) throw new Error("the SQL editor has no view");
  view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: sql } });
}

test(
  "a new SQL monitor saves its SQL with a parameter for each placeholder",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    const created: unknown[] = [];
    server.use(
      getCreateMonitorMockHandler(async ({ request }) => {
        created.push(NewMonitor.parse(await request.json()));
        return { ...failing, id: "00000000-0000-4000-8000-000000000009" };
      }),
    );
    renderAt("/monitors/new?kind=threshold");

    typeInto(await inputNamed("Name"), "Tool failures");
    fireEvent.click(await screen.findByRole("button", { name: "SQL" }));
    await writeSql(
      "SELECT tool, count() AS value FROM records_tool_calls HAVING value >= {least:UInt32}",
    );
    // The placeholder is a parameter, whose value is typed beside the SQL.
    typeInto(await inputNamed("least value"), "5");
    typeInto(await inputNamed("Group by"), "tool");
    typeInto(await inputNamed("Critical value"), "3");
    fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));

    expect(await screen.findByRole("heading", { name: "Monitors by state" })).toBeTruthy();
    expect(created).toMatchObject([
      {
        name: "Tool failures",
        query: {
          source: "sql",
          sql: "SELECT tool, count() AS value FROM records_tool_calls HAVING value >= {least:UInt32}",
          parameters: [{ name: "least", type: "UInt32", value: "5", default: "5" }],
        },
        group_by: ["tool"],
        condition: { thresholds: { critical: { value: 3 } } },
      },
    ]);
  },
);

/** What the compile route answers for the tests' metric query: one filter value as a parameter. */
const COMPILED_SQL =
  "SELECT tool, samples, value FROM metric_rows WHERE class IN ({filter_0:String})";
const COMPILED: CompiledSql = {
  sql: COMPILED_SQL,
  parameters: [{ name: "filter_0", type: "String", value: "crash", default: "crash" }],
};

test("Metric to SQL fills the editor with the metric's compiled SQL", RENDER_TIMEOUT, async () => {
  serveEditor([failing]);
  const compiled: CompileRequest[] = [];
  server.use(
    getCompileMetricMockHandler(async ({ request }) => {
      compiled.push(CompileRequest.parse(await request.json()));
      return COMPILED;
    }),
  );
  renderAt(`/monitors/${failing.id}/edit`);

  // The levels read in the metric's unit, a ratio's in percent.
  expect((await inputNamed("Critical value")).value).toBe("500");
  fireEvent.click(await screen.findByRole("button", { name: "SQL" }));

  const editor = await screen.findByRole("textbox", { name: "SQL" });
  await waitFor(() => {
    expect(editor.textContent).toBe(COMPILED_SQL);
  });
  // The compiled SQL is read as it lands, not after the settle of a keystroke.
  expect(screen.queryByText(/Write the SQL/u)).toBeNull();
  expect(compiled).toEqual([
    {
      query: {
        source: "metric",
        metric_id: "tools.calls",
        value_name: "failure_rate",
        filters: [],
      },
      group_by: ["tool"],
    },
  ]);
  expect((await inputNamed("filter_0 value")).value).toBe("crash");
  // SQL has no unit, so the level reads as the metric holds it.
  expect((await inputNamed("Critical value")).value).toBe("5");
  expect((await inputNamed("Group by")).value).toBe("tool");
});

test(
  "Threshold to Match compiles a metric query to SQL, and Match to Threshold keeps the SQL",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    const compiled: CompileRequest[] = [];
    server.use(
      getCompileMetricMockHandler(async ({ request }) => {
        compiled.push(CompileRequest.parse(await request.json()));
        return COMPILED;
      }),
    );
    renderAt(`/monitors/${failing.id}/edit`);

    fireEvent.click(await kindCard("Match"));
    const editor = await screen.findByRole("textbox", { name: "SQL" });
    await waitFor(() => {
      expect(editor.textContent).toBe(COMPILED_SQL);
    });
    expect(screen.queryByText(/Write the SQL/u)).toBeNull();
    expect(compiled).toHaveLength(1);
    expect((await kindCard("Match")).getAttribute("aria-pressed")).toBe("true");
    // A match monitor reads SQL only, and its threshold waits where it was.
    expect(screen.queryByRole("group", { name: "Query" })).toBeNull();
    expect(screen.queryByRole("textbox", { name: "Critical value" })).toBeNull();

    fireEvent.click(await kindCard("Threshold"));
    expect((await inputNamed("Critical value")).value).toBe("5");
    expect(screen.getByRole("textbox", { name: "SQL" }).textContent).toBe(COMPILED_SQL);
    expect(screen.getByRole("group", { name: "Query" })).toBeTruthy();
    expect(compiled).toHaveLength(1);
  },
);

test(
  "a refused Match conversion keeps the editable threshold and its metric",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    const message = "This metric has no SQL.";
    server.use(
      http.post(`*${getCompileMetricUrl()}`, () =>
        HttpResponse.json(refusal([{ field: "/query/metric_id", message }]), { status: 422 }),
      ),
    );
    renderAt(`/monitors/${failing.id}/edit`);
    fireEvent.click(await kindCard("Match"));
    await screen.findByText(message);
    expect((await kindCard("Threshold")).getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByRole("button", { name: "Metric" }).getAttribute("aria-pressed")).toBe(
      "true",
    );
  },
);

test(
  "switching to Match selects it immediately and blocks saving or editing until compiled SQL arrives",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const replaced: NewMonitor[] = [];
    server.use(
      getCompileMetricMockHandler(async () => {
        await answered;
        return COMPILED;
      }),
      getUpdateMonitorMockHandler(async ({ request }) => {
        const body = NewMonitor.parse(await request.json());
        replaced.push(body);
        return { ...failing, ...body };
      }),
    );
    renderAt(`/monitors/${failing.id}/edit`);

    try {
      fireEvent.click(await kindCard("Match"));
      await waitFor(() => {
        expect(isDisabled(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }))).toBe(
          true,
        );
      });
      expect((await kindCard("Match")).getAttribute("aria-pressed")).toBe("true");
      fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));
      const group = within(screen.getByRole("group", { name: "Group by" }));
      const tool = group.getByRole("button", { name: "tool" });
      fireEvent.click(tool);
      expect(tool.getAttribute("aria-pressed")).toBe("true");
      expect(replaced).toHaveLength(0);
    } finally {
      answer();
    }

    const editor = await screen.findByRole("textbox", { name: "SQL" });
    await waitFor(() => {
      expect(editor.textContent).toBe(COMPILED_SQL);
      expect(isDisabled(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }))).toBe(
        false,
      );
    });
    fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));
    expect(await screen.findByRole("heading", { name: "Monitors by state" })).toBeTruthy();
    expect(replaced).toMatchObject([
      {
        condition: { kind: "match", severity: "critical" },
        query: { source: "sql", sql: COMPILED_SQL },
        group_by: ["tool"],
      },
    ]);
  },
);

test(
  "what is typed while Metric to SQL compiles stays when the answer lands",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    server.use(
      getCompileMetricMockHandler(async () => {
        await answered;
        return COMPILED;
      }),
    );
    renderAt(`/monitors/${failing.id}/edit`);

    fireEvent.click(await screen.findByRole("button", { name: "SQL" }));
    typeInto(await inputNamed("Name"), "Tool failing hard");
    answer();

    const editor = await screen.findByRole("textbox", { name: "SQL" });
    await waitFor(() => {
      expect(editor.textContent).toBe(COMPILED_SQL);
    });
    expect((await inputNamed("Name")).value).toBe("Tool failing hard");
  },
);

test(
  "the compiled SQL is dropped when the metric query changed while it compiled",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    server.use(
      getCompileMetricMockHandler(async () => {
        await answered;
        return COMPILED;
      }),
    );
    renderAt(`/monitors/${failing.id}/edit`);

    fireEvent.click(await screen.findByRole("button", { name: "SQL" }));
    // The switch is locked while it compiles, which ends once the answer has landed.
    await waitFor(() => {
      expect(isDisabled(screen.getByRole("button", { name: "SQL" }))).toBe(true);
    });
    // Another group is another query than the one being compiled.
    fireEvent.click(await screen.findByRole("button", { name: "tool" }));
    answer();

    await waitFor(() => {
      expect(isDisabled(screen.getByRole("button", { name: "SQL" }))).toBe(false);
    });
    expect(screen.queryByRole("textbox", { name: "SQL" })).toBeNull();
    expect(screen.getByRole("combobox", { name: "Metric" })).toBeTruthy();
  },
);

test(
  "SQL to Metric asks only when the SQL isn't the metric's own compiled SQL",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    server.use(getCompileMetricMockHandler(COMPILED));
    renderAt(`/monitors/${failing.id}/edit`);

    fireEvent.click(await screen.findByRole("button", { name: "SQL" }));
    await waitFor(async () => {
      expect((await screen.findByRole("textbox", { name: "SQL" })).textContent).toBe(COMPILED_SQL);
    });
    // Compiled SQL is rebuilt from the metric, so going back loses nothing.
    fireEvent.click(screen.getByRole("button", { name: "Metric" }));
    expect(await screen.findByRole("combobox", { name: "Metric" })).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();

    // Edited, it can't be rebuilt, so it asks.
    fireEvent.click(screen.getByRole("button", { name: "SQL" }));
    await writeSql("SELECT tool, 1 AS value");
    // The preview says it is behind once the form has taken the edit.
    await screen.findByText("the SQL changed: run it to read again");
    fireEvent.click(screen.getByRole("button", { name: "Metric" }));
    expect(await screen.findByRole("dialog", { name: "Discard the SQL?" })).toBeTruthy();
  },
);

test("SQL to Metric asks when only a parameter's value was changed", RENDER_TIMEOUT, async () => {
  serveEditor([failing]);
  server.use(getCompileMetricMockHandler(COMPILED));
  renderAt(`/monitors/${failing.id}/edit`);

  fireEvent.click(await screen.findByRole("button", { name: "SQL" }));
  // The SQL stays the compiled text; the filter's value is the person's.
  typeInto(await inputNamed("filter_0 value"), "oom");
  fireEvent.click(screen.getByRole("button", { name: "Metric" }));
  expect(await screen.findByRole("dialog", { name: "Discard the SQL?" })).toBeTruthy();
});

test(
  "SQL to Metric asks before it drops the SQL, and offers to copy it",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([sqlMonitor]);
    const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
    renderAt(`/monitors/${sqlMonitor.id}/edit`);

    fireEvent.click(await screen.findByRole("button", { name: "Metric" }));
    const dialog = await screen.findByRole("dialog", { name: "Discard the SQL?" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Copy SQL" }));
    expect(writeText).toHaveBeenCalledExactlyOnceWith(
      sqlMonitor.query.source === "sql" ? sqlMonitor.query.sql : "",
    );
    // Closing it keeps the SQL.
    const [close] = within(dialog).getAllByRole("button", { name: "Close" });
    if (close === undefined) throw new Error("the dialog has no Close button");
    fireEvent.click(close);
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(screen.getByRole("textbox", { name: "SQL" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Metric" }));
    fireEvent.click(
      within(await screen.findByRole("dialog")).getByRole("button", {
        name: "Discard and use the metric",
      }),
    );
    expect(await screen.findByRole("combobox", { name: "Metric" })).toBeTruthy();
    expect(screen.queryByRole("textbox", { name: "SQL" })).toBeNull();
    writeText.mockRestore();
  },
);

test(
  "going back to SQL after discarding it shows an empty preview, not the discarded SQL's groups",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([sqlMonitor]);
    const read: QueryRequest[] = [];
    recordReads(read);
    renderAt(`/monitors/${sqlMonitor.id}/edit`);
    await rowOf("playwright");

    fireEvent.click(screen.getByRole("button", { name: "Metric" }));
    fireEvent.click(
      within(await screen.findByRole("dialog")).getByRole("button", {
        name: "Discard and use the metric",
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "SQL" }));

    expect(
      await screen.findByText("Write the SQL, then run it to preview its groups."),
    ).toBeTruthy();
    expect(screen.queryByText("playwright")).toBeNull();
    await settledDelay();
    expect(read).toHaveLength(1);
  },
);

/** How long the preview waits for the form to stop changing before it reads, and a little more. */
function settledDelay(): Promise<void> {
  return new Promise((resolve) => {
    // test-wait: observe the entire debounce interval for unintended previews.
    setTimeout(resolve, 700);
  });
}

/** Answers every read of the preview with two groups, and records the requests. */
function recordReads(read: QueryRequest[]) {
  server.use(
    getRunQueryMockHandler(async ({ request }) => {
      read.push(QueryRequest.parse(await request.json()));
      return {
        column_types: ["String", "UInt64", "Nullable(Float64)"],
        columns: ["tool", "samples", "value"],
        rows: [
          ["playwright", 30, 7],
          ["github", 38, 2],
        ],
        is_truncated: false,
        read: READ,
      };
    }),
  );
}

test(
  "the preview of a SQL monitor judges the groups its SQL returns, and reads the SQL once it is run",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([sqlMonitor]);
    const read: QueryRequest[] = [];
    recordReads(read);
    renderAt(`/monitors/${sqlMonitor.id}/edit`);

    expect(within(await rowOf("playwright")).getByText("Critical")).toBeTruthy();
    expect(within(await rowOf("github")).getByText("OK")).toBeTruthy();
    await openTip("About the preview");
    expect(await screen.findByText(/has no 24-hour chart/u)).toBeTruthy();
    expect(screen.getByText(/runs with/u).closest("footer")?.textContent).toContain(
      "2 groups, 1 crossing",
    );
    expect(read).toHaveLength(1);
    expect(read[0]?.query).toEqual(sqlMonitor.query);

    // Typing doesn't read, however long it waits, and says the preview is behind; Run reads the
    // SQL as typed.
    await writeSql("SELECT 'x' AS tool, 9 AS value");
    expect(await screen.findByText("the SQL changed: run it to read again")).toBeTruthy();
    await settledDelay();
    expect(read).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    await waitFor(() => {
      expect(read).toHaveLength(2);
    });
    expect(read[1]?.query).toMatchObject({ source: "sql", sql: "SELECT 'x' AS tool, 9 AS value" });
  },
);

test("Run and Mod-Enter read the SQL again, though it hasn't changed", RENDER_TIMEOUT, async () => {
  serveEditor([sqlMonitor]);
  const read: QueryRequest[] = [];
  recordReads(read);
  renderAt(`/monitors/${sqlMonitor.id}/edit`);
  await rowOf("playwright");
  expect(read).toHaveLength(1);

  // Each read is of a range that ends later, since a run reads what is there now.
  await settledDelay();
  fireEvent.click(screen.getByRole("button", { name: "Run" }));
  await waitFor(() => {
    expect(read).toHaveLength(2);
  });
  expect(Date.parse(read[1]?.range_end ?? "")).toBeGreaterThan(
    Date.parse(read[0]?.range_end ?? ""),
  );

  // The editor's own chord runs it too.
  fireEvent.keyDown(await screen.findByRole("textbox", { name: "SQL" }), {
    key: "Enter",
    ctrlKey: true,
  });
  await waitFor(() => {
    expect(read).toHaveLength(3);
  });
});

test(
  "the preview reads again as a parameter's value settles, not on the SQL as typed",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([sqlMonitor]);
    const read: QueryRequest[] = [];
    recordReads(read);
    renderAt(`/monitors/${sqlMonitor.id}/edit`);
    await rowOf("playwright");

    typeInto(await inputNamed("least value"), "4");
    await waitFor(() => {
      expect(read).toHaveLength(2);
    });
    expect(read[1]?.query).toMatchObject({
      sql: sqlMonitor.query.source === "sql" ? sqlMonitor.query.sql : "",
      parameters: [{ name: "least", type: "UInt32", value: "4", default: "1" }],
    });
  },
);

test(
  "a placeholder broken in the editor stops the preview reading the SQL that was run, and mending it gives back the value",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([sqlMonitor]);
    const read: QueryRequest[] = [];
    recordReads(read);
    renderAt(`/monitors/${sqlMonitor.id}/edit`);
    await rowOf("playwright");
    typeInto(await inputNamed("least value"), "4");
    await waitFor(() => {
      expect(read).toHaveLength(2);
    });

    const sql = sqlMonitor.query.source === "sql" ? sqlMonitor.query.sql : "";
    await writeSql(sql.replace("{least:UInt32}", "{least:UInt32"));
    await settledDelay();
    // The run's SQL has no parameter to read with, so nothing is asked of ClickHouse.
    expect(read).toHaveLength(2);
    expect(
      await screen.findByText("The SQL changed: run it to read its groups again."),
    ).toBeTruthy();

    // Whole again, it has the value it had, not an empty one.
    await writeSql(sql);
    await waitFor(() => {
      expect(read).toHaveLength(3);
    });
    expect(read[2]?.query).toMatchObject({
      parameters: [{ name: "least", value: "4" }],
    });
  },
);

test(
  "the preview of a SQL monitor says when the rows it shows are cut at its limit",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([sqlMonitor]);
    server.use(
      getRunQueryMockHandler({
        column_types: ["String", "UInt64", "Nullable(Float64)"],
        columns: ["tool", "samples", "value"],
        rows: [
          ["playwright", 30, 7],
          ["github", 38, 2],
        ],
        is_truncated: true,
        read: READ,
      }),
    );
    renderAt(`/monitors/${sqlMonitor.id}/edit`);

    await rowOf("playwright");
    expect(
      screen.getByRole("button", { name: /shows only the rows that fit its limit/u }),
    ).toBeTruthy();
    expect(screen.getByText(/runs with/u).closest("footer")?.textContent).toContain(
      "first 2 groups, 1 crossing",
    );
  },
);

test(
  "the preview a switch of the query's source mounts reads from the switch, not from the page's load",
  RENDER_TIMEOUT,
  async () => {
    // Only the clock is faked, so it can be moved on between the load and each switch.
    vi.useFakeTimers({ toFake: ["Date"] });
    try {
      serveEditor([failing]);
      server.use(getCompileMetricMockHandler(COMPILED));
      const read: QueryRequest[] = [];
      recordReads(read);
      renderAt(`/monitors/${failing.id}/edit`);
      await rowOf("playwright");
      const loadedRangeEnd = Date.parse(read[0]?.range_end ?? "");

      vi.setSystemTime(Date.now() + 40 * 60_000);
      fireEvent.click(screen.getByRole("button", { name: "SQL" }));
      await waitFor(() => {
        expect(read.some(({ query }) => query.source === "sql")).toBe(true);
      });
      const sqlRead = read.find(({ query }) => query.source === "sql");
      expect(Date.parse(sqlRead?.range_end ?? "") - loadedRangeEnd).toBeGreaterThanOrEqual(
        40 * 60_000,
      );

      vi.setSystemTime(Date.now() + 20 * 60_000);
      fireEvent.click(await screen.findByRole("button", { name: "Metric" }));
      await waitFor(() => {
        expect(read.filter(({ query }) => query.source === "metric")).toHaveLength(2);
      });
      const metricRead = read
        .slice(read.findIndex(({ query }) => query.source === "sql"))
        .find(({ query }) => query.source === "metric");
      expect(Date.parse(metricRead?.range_end ?? "") - loadedRangeEnd).toBeGreaterThanOrEqual(
        60 * 60_000,
      );
    } finally {
      vi.useRealTimers();
    }
  },
);

test("the Run hint names the chord of this platform", RENDER_TIMEOUT, async () => {
  serveEditor([sqlMonitor]);
  recordReads([]);
  renderAt(`/monitors/${sqlMonitor.id}/edit`);

  // happy-dom isn't a Mac, so the chord is Ctrl Enter and shows no ⌘: beside Run and in the
  // preview's footer.
  await waitFor(() => {
    expect(screen.getAllByText("↵")).toHaveLength(2);
  });
  expect(screen.queryByText("⌘")).toBeNull();
});

test.each<[string, string[], Array<Array<string | number>>, string]>([
  [
    "a missing group column",
    ["samples", "value"],
    [[3, 1]],
    "The query returns no `tool` column, which the monitor reads.",
  ],
  [
    "a value that isn't a number",
    ["tool", "samples", "value"],
    [["a", 3, "high"]],
    "A value or samples cell of the query isn't a number.",
  ],
  [
    "two rows in one group",
    ["tool", "samples", "value"],
    [
      ["a", 3, 1],
      ["a", 4, 2],
    ],
    "Two rows are in one group, which a run refuses: group by more columns, or return one row for each group.",
  ],
  [
    "no rows",
    ["tool", "samples", "value"],
    [],
    "The query returns no rows in the monitor's range.",
  ],
])(
  "the preview of a SQL monitor says why it can't judge %s",
  RENDER_TIMEOUT,
  async (_case, columns, rows, message) => {
    serveEditor([sqlMonitor]);
    server.use(
      getRunQueryMockHandler({
        columns,
        column_types: columns.map((column) => (column === "tool" ? "String" : "Float64")),
        rows,
        is_truncated: false,
        read: READ,
      }),
    );
    renderAt(`/monitors/${sqlMonitor.id}/edit`);

    expect(await screen.findByText(message)).toBeTruthy();
  },
);

test(
  "ClickHouse's refusal of a SQL monitor's SQL shows in the preview",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([sqlMonitor]);
    server.use(
      http.post(`*${getRunQueryUrl()}`, () =>
        HttpResponse.json(
          refusal([{ field: "/query/sql", message: "Code: 47. Unknown identifier `failed`" }]),
          { status: 422 },
        ),
      ),
    );
    renderAt(`/monitors/${sqlMonitor.id}/edit`);

    expect(await screen.findByText("Code: 47. Unknown identifier `failed`")).toBeTruthy();
    // The page holds, with the form and its Save.
    expect(screen.getByRole("button", { name: /^(Save|Create monitor)$/u })).toBeTruthy();
    expect(screen.getByRole("textbox", { name: "SQL" })).toBeTruthy();
  },
);

test(
  "the editor of a monitor that is off leads with a line saying a save leaves it off",
  RENDER_TIMEOUT,
  async () => {
    const line = "This monitor is off, and saving leaves it off.";
    serveEditor([failing]);
    renderAt(`/monitors/${failing.id}/edit`);
    await inputNamed("Name");
    expect(screen.queryByText(line)).toBeNull();
    cleanup();

    serveEditor([{ ...failing, is_enabled: false }]);
    renderAt(`/monitors/${failing.id}/edit`);
    expect(await screen.findByText(line)).toBeTruthy();
  },
);

test(
  "a save keeps the snooze made on Monitors since the editor opened",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    const replaced: NewMonitor[] = [];
    server.use(
      getUpdateMonitorMockHandler(async ({ request }) => {
        replaced.push(NewMonitor.parse(await request.json()));
        return failing;
      }),
    );
    renderAt(`/monitors/${failing.id}/edit`);
    const name = await inputNamed("Name");

    // Another tab snoozes the monitor, which this page has no way to hear.
    const snoozed = { ...failing, disabled_until: "2999-01-01T00:00:00Z" };
    server.use(getListMonitorsMockHandler(() => ({ monitors: [snoozed] })));
    typeInto(name, "Tool failing hard");
    fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));

    expect(await screen.findByRole("heading", { name: "Monitors by state" })).toBeTruthy();
    expect(replaced).toMatchObject([
      { name: "Tool failing hard", disabled_until: "2999-01-01T00:00:00Z" },
    ]);
  },
);

test(
  "the preview judges the groups over the range a run reads, which ends the delay before now",
  RENDER_TIMEOUT,
  async () => {
    const delayed: MonitorOutput = { ...failing, range_seconds: 300, delay_seconds: 900 };
    serveEditor([delayed], { rangeSeconds: 300, delaySeconds: 900 });
    renderAt(`/monitors/${delayed.id}/edit`);

    // The groups come only for a read of 300 s ending 900 s ago.
    expect(await rowOf("playwright")).toBeTruthy();
  },
);

test(
  "the preview charts the last 24 hours of the monitor's metric by group",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    renderAt(`/monitors/${failing.id}/edit`);

    // Only a read of 24 hours in 15-minute buckets by tool has data to draw.
    expect(
      await screen.findByRole("figure", {
        name: "The monitor's value per group over the last 24 hours",
      }),
    ).toBeTruthy();
    expect(screen.queryByText("No data in the last 24 hours")).toBeNull();
  },
);

test(
  "picking another metric while the chart shows the first keeps the editor",
  RENDER_TIMEOUT,
  async () => {
    const oneValue: MonitorOutput = {
      ...failing,
      query: { source: "metric", metric_id: "tools.failure_rate", value_name: null, filters: [] },
    };
    serveEditor([oneValue]);
    renderAt(`/monitors/${oneValue.id}/edit`);
    const chart = "The monitor's value per group over the last 24 hours";
    expect(await screen.findByRole("figure", { name: chart })).toBeTruthy();

    // tools.calls has two values, so the old settled read names none of them: the chart's answer
    // of the first metric must not be drawn as the second's.
    fireEvent.click(await screen.findByRole("combobox", { name: "Metric" }));
    const option = await screen.findByRole("option", { name: "tools.calls" });
    fireEvent.keyDown(option, { key: "Enter" });
    fireEvent.mouseUp(option);
    fireEvent.click(option);
    // The form shows the new metric's values, and the page hasn't failed.
    expect(await screen.findByRole("button", { name: "calls" })).toBeTruthy();
    expect(screen.queryByText("Something went wrong")).toBeNull();

    // The new metric's read settles and answers no group, as nothing serves its range.
    expect(await screen.findByText("No group has data in the monitor's range.")).toBeTruthy();
    expect(screen.queryByText("Something went wrong")).toBeNull();
  },
);

test(
  "a changed group-by takes the old groups and their counts off until its own answer lands",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    renderAt(`/monitors/${failing.id}/edit`);
    expect(await rowOf("playwright")).toBeTruthy();

    // The read without groups answers only once the test lets it.
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    server.use(
      getRunQueryMockHandler(async () => {
        await answered;
        return {
          column_types: ["UInt64", "Nullable(Float64)"],
          columns: ["samples", "value"],
          rows: [[132, 0.2]],
          is_truncated: false,
          read: READ,
        };
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "tool" }));

    // The read settles and starts; until it answers, the groups of the old read, by tool and
    // judged as another's, are no longer shown.
    await waitFor(() => {
      expect(screen.queryByText("playwright")).toBeNull();
    });
    expect(screen.queryByText("20.0%")).toBeNull();
    // The footer makes no claim about groups before an answer has.
    const footer = previewFooter();
    expect(footer?.textContent).not.toMatch(/groups?,/u);
    answer();
    expect(await within(await rowOf("All")).findByText("20.0%")).toBeTruthy();
    expect(footer?.textContent).toMatch(/^1 group, \d crossing/u);
  },
);

test(
  "the preview of a monitor whose metric the install lacks says it is waiting for it",
  RENDER_TIMEOUT,
  async () => {
    const waiting: MonitorOutput = {
      ...failing,
      query: { source: "metric", metric_id: "tools.hook_failures", value_name: null, filters: [] },
    };
    serveEditor([waiting]);
    renderAt(`/monitors/${waiting.id}/edit`);

    expect(
      await screen.findByText(
        "Waiting for its metric: tools.hook_failures isn't registered on this install.",
      ),
    ).toBeTruthy();
    expect(screen.queryByText(/Couldn't read/u)).toBeNull();
  },
);

test(
  "the preview says it couldn't read the groups when an answer's row isn't what the API promises",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    server.use(
      getRunQueryMockHandler({
        column_types: ["String", "UInt64", "Nullable(Float64)"],
        columns: ["tool", "samples", "value"],
        rows: [["playwright", "30", 0.5]],
        is_truncated: false,
        read: READ,
      }),
    );
    renderAt(`/monitors/${failing.id}/edit`);

    expect(await screen.findByText("Couldn't read the groups from the scry API.")).toBeTruthy();
    expect(screen.getByRole("button", { name: /^(Save|Create monitor)$/u })).toBeTruthy();
  },
);

test.each<[string, MonitorOutput["query"]]>([
  ["value", { source: "metric", metric_id: "tools.calls", value_name: "gone", filters: [] }],
  [
    "dimension",
    {
      source: "metric",
      metric_id: "tools.failure_rate",
      value_name: null,
      filters: [{ dimension: "model", value: "opus" }],
    },
  ],
])(
  "the preview of a monitor whose registered metric lacks its %s says it is waiting, and reads nothing",
  RENDER_TIMEOUT,
  async (_lacking, query) => {
    const waiting: MonitorOutput = { ...failing, query };
    serveEditor([waiting]);
    renderAt(`/monitors/${waiting.id}/edit`);

    expect(
      await screen.findByText(/Waiting for its metric: tools\.\w+ lacks the value or a dimension/u),
    ).toBeTruthy();
    expect(screen.queryByText(/Couldn't read/u)).toBeNull();
  },
);

test(
  "a new monitor can't be a setup monitor, whose setting the form can't name",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    renderAt("/monitors/new?kind=threshold");

    expect(await screen.findByRole("button", { name: "Behaviour" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Data loss" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Setup" })).toBeNull();
  },
);

test(
  "a setup monitor that leaves Setup keeps Setup on offer, and saves without its setting",
  RENDER_TIMEOUT,
  async () => {
    const setup: MonitorOutput = {
      ...monitorFixture("00000000-0000-4000-8000-000000000003", "Log tool details", {
        category: "setup",
        isCustom: true,
      }),
      setting_key: "OTEL_LOG_TOOL_DETAILS",
    };
    serveEditor([setup]);
    const replaced: NewMonitor[] = [];
    server.use(
      getUpdateMonitorMockHandler(async ({ request }) => {
        replaced.push(NewMonitor.parse(await request.json()));
        return setup;
      }),
    );
    renderAt(`/monitors/${setup.id}/edit`);

    fireEvent.click(await screen.findByRole("button", { name: "Behaviour" }));
    // Setup stays offered, since the monitor opened as one.
    expect(screen.getByRole("button", { name: "Setup" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /^(Save|Create monitor)$/u }));

    expect(await screen.findByRole("heading", { name: "Monitors by state" })).toBeTruthy();
    expect(replaced).toMatchObject([{ category: "behaviour", setting_key: null }]);
  },
);

test(
  "the delay's hint names the seconds only once the text is a whole number",
  RENDER_TIMEOUT,
  async () => {
    serveEditor([failing]);
    renderAt(`/monitors/${failing.id}/edit`);
    const delay = await inputNamed("Delay");
    await openTip("About delay");
    expect(await screen.findByText(/ending 60 s before it/u)).toBeTruthy();

    // A bare `Number` would read both of these as seconds, "" as 0 and "1e3" as 1000.
    typeInto(delay, "");
    expect(screen.getByText(/ending the delay before it/u)).toBeTruthy();
    typeInto(delay, "1e3");
    expect(screen.getByText(/ending the delay before it/u)).toBeTruthy();
  },
);
