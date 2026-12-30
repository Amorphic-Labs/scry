import { getChangeMarkersMockHandler } from "@scry/api/endpoints/changes/changes.msw";
import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import { getErrorGroupsMockHandler } from "@scry/api/endpoints/tools/tools.msw";
import type { CalendarBucket, ErrorGroup, ErrorGroupList, MetricResponse } from "@scry/api/model";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import {
  act,
  cleanup,
  configure,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import type { ChartOption } from "#/components/charts/options";
import { NO_VALUE } from "#/components/charts/format";
import { stubHasShown } from "#/lib/has-shown-stub";
import { getRouter } from "#/router";

// happy-dom has no canvas, so the chart engine mounts charts that draw nothing.
vi.mock(import("#/components/charts/echarts-engine"));
// The charts' options as drawn, latest last.
const drawnOptions: ChartOption[] = [];
vi.mocked(mountChart).mockReturnValue({
  setOption: (option) => {
    drawnOptions.push(option);
  },
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
});

// The hero's change markers read as none unless a test serves some.
const server = setupServer(getChangeMarkersMockHandler({ markers: [], is_truncated: false }));

// Each test renders the whole app and loads the page's chunk, which takes seconds on a busy machine.
const RENDER_TIMEOUT = { timeout: 20_000 };
configure({ asyncUtilTimeout: 15_000 });

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
beforeEach(() => {
  stubHasShown({ hasShown: true });
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  server.resetHandlers();
  drawnOptions.length = 0;
});
afterAll(() => {
  server.close();
});

/** One series of a metric's answer: its dimension values by name, and its values by name. */
interface SyntheticSeries {
  readonly dimensions: Readonly<Record<string, string>>;
  readonly values: Readonly<Record<string, number>>;
}

/** The values the page reads of each tools metric, by metric. */
const VALUE_NAMES: Readonly<Record<string, readonly string[]>> = {
  "tools.calls": [
    "call_count",
    "failure_count",
    "failure_rate",
    "denied_count",
    "duration_ms_p50",
    "duration_ms_p95",
    "result_bytes_p95",
  ],
  "tools.shell_runs": ["run_count", "failure_count", "failure_rate"],
  "tools.hook_runs": ["run_count", "failure_count", "failure_rate"],
  "tools.waits": ["wait_count", "wait_ms"],
  "tools.attributed_cost": [
    "cost_estimated",
    "llm_call_count",
    "priced_line_count",
    "unpriced_line_count",
  ],
  "tools.context": ["context_tokens", "measured_call_count"],
  "tools.context_cost": ["cost_estimated", "unpriced_call_count", "measured_call_count"],
  "tools.shell_context": ["context_tokens", "measured_call_count"],
  "tools.shell_context_cost": ["cost_estimated", "unpriced_call_count", "measured_call_count"],
};

/** The values their metrics don't sum, whose groups don't add up; every other value is a sum. */
const UNSUMMED_VALUES = new Set([
  "failure_rate",
  "duration_ms_p50",
  "duration_ms_p95",
  "result_bytes_p95",
]);

/**
 * A range with Claude Code's Read tool called, its results adding context tokens, and no
 * permission waits.
 */
const TOOLS: Readonly<Record<string, readonly SyntheticSeries[]>> = {
  "tools.calls": [
    {
      dimensions: { harness: "claude-code", tool: "Read" },
      values: {
        call_count: 12,
        failure_count: 0,
        failure_rate: 0,
        denied_count: 2,
        duration_ms_p95: 40,
      },
    },
  ],
  "tools.context": [
    {
      dimensions: { harness: "claude-code", tool: "Read", kind: "builtin" },
      values: { context_tokens: 480, measured_call_count: 3 },
    },
  ],
  "tools.context_cost": [
    {
      dimensions: {
        billing_kind: "metered",
        harness: "claude-code",
        tool: "Read",
        kind: "builtin",
      },
      values: { cost_estimated: 2e9, unpriced_call_count: 0, measured_call_count: 1 },
    },
  ],
};

/** One request group, one shell group and one refusal group, which only All lists. */
const ERROR_GROUPS: ErrorGroupList = {
  error_groups: [
    errorGroup("request", {
      title: "rate_limit 429",
      failure: { kind: "request", class: "rate_limit", http_status: 429, api_error_code: null },
      representative: {
        event_id: "event-1",
        session_id: "session-1",
      },
    }),
    errorGroup("cargo", {
      title: "cargo test exited 101",
      session_count: 6,
      max_in_session: 4,
      failure: {
        kind: "tool_call",
        tool: "Bash",
        program: "cargo",
        subcommand: "test",
        exit_code: 101,
        refusal_rule: null,
      },
    }),
    errorGroup("refusal", {
      title: "Claude Code blocked sleep polling",
      failure: {
        kind: "tool_call",
        tool: "Bash",
        program: null,
        subcommand: null,
        exit_code: null,
        refusal_rule: "claude_code.sleep_blocker",
      },
    }),
  ],
  is_truncated: false,
  probe_totals: [
    { program: "rg", subcommand: null, exit_code: 1, failure_count: 150 },
    { program: "grep", subcommand: null, exit_code: 1, failure_count: 40 },
    { program: "git", subcommand: "grep", exit_code: 1, failure_count: 10 },
    { program: "diff", subcommand: null, exit_code: 1, failure_count: 7 },
  ],
};

/** A group of `ERROR_GROUPS` with `overrides` over a hook's one failure. */
function errorGroup(id: string, overrides: Partial<ErrorGroup>): ErrorGroup {
  return {
    id,
    title: id,
    harness: "claude-code",
    fingerprint: 1,
    failure: { kind: "hook_run", hook_event: "Stop", exit_code: 1 },
    failure_count: 3,
    session_count: 1,
    max_in_session: 3,
    message_template: null,
    first_seen_at: "2026-11-11T09:00:00Z",
    last_seen_at: "2026-11-11T10:00:00Z",
    representative: {
      event_id: `${id}-event`,
      session_id: `${id}-session`,
    },
    representative_tool: null,
    ...overrides,
  };
}

const BUCKET_UNITS: ReadonlyMap<string, CalendarBucket["unit"]> = new Map([
  ["m", "minute"],
  ["h", "hour"],
  ["d", "day"],
  ["w", "week"],
]);

/** The bucket a request's `bucket` parameter names, such as `4h`, cut in UTC; null for none. */
function calendarBucket(param: string | null): CalendarBucket | null {
  if (param === null) return null;
  const [, count = "", letter = ""] = /^(\d+)([mhdw])$/u.exec(param) ?? [];
  const unit = BUCKET_UNITS.get(letter);
  if (unit === undefined) throw new Error(`cannot read bucket ${param}`);
  return { count: Number(count), unit, time_zone: "UTC" };
}

/**
 * Answers each tools metric with `TOOLS`' series over the requested span, grouped by the
 * request's `group_by`, each series' values in one point and a dimension it doesn't name unknown.
 */
function serveTools() {
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getErrorGroupsMockHandler(({ request }) => {
      const isActionable = new URL(request.url).searchParams.get("actionable") === "true";
      return {
        ...ERROR_GROUPS,
        error_groups: ERROR_GROUPS.error_groups.filter(
          (group) => !isActionable || group.id !== "refusal",
        ),
      };
    }),
    getMetricMockHandler(({ params, request }): MetricResponse => {
      const { metricId } = params;
      const search = new URL(request.url).searchParams;
      const from = search.get("from") ?? "";
      const dimensions = search.getAll("group_by").filter((name) => name !== "");
      const pickedHarness = search.getAll("filter").find((filter) => filter.startsWith("harness:"));
      const names = VALUE_NAMES[metricId];
      if (names === undefined) throw new Error(`cannot answer metric ${metricId}`);
      return {
        metric: metricId,
        from,
        to: search.get("to") ?? "",
        bucket: calendarBucket(search.get("bucket")),
        dimensions,
        values: names.map((name) => ({
          name,
          description: "",
          unit: name === "failure_rate" ? "ratio" : "count",
          is_additive: !UNSUMMED_VALUES.has(name),
          empty_bucket: "zero",
        })),
        // A filter to one harness keeps that harness's series.
        series: (TOOLS[metricId] ?? [])
          .filter((series) => {
            const harness = series.dimensions["harness"];
            return (
              harness === undefined ||
              pickedHarness === undefined ||
              `harness:${harness}` === pickedHarness
            );
          })
          .map((series) => ({
            dimensions: dimensions.map((name) => series.dimensions[name] ?? null),
            points: [
              { start: from, samples: 1, values: names.map((name) => series.values[name] ?? null) },
            ],
          })),
        next_page_token: null,
      };
    }),
  );
}

/** A 400 problem, as the API answers a query it refuses. */
function problem() {
  return HttpResponse.json(
    { type: "/problems/bad-request", title: "Bad request", status: 400, detail: "range too long" },
    { status: 400, headers: { "content-type": "application/problem+json" } },
  );
}

/** Whether a metric request reads the compared period, which ends a week before the range does. */
function isPreviousPeriod(request: Request): boolean {
  const to = new URL(request.url).searchParams.get("to") ?? "";
  return Date.parse(to) < Date.now() - 86_400_000;
}

/** Whether a metric request is a figure's chart: per harness, in buckets. */
function isFigureChart(request: Request): boolean {
  const search = new URL(request.url).searchParams;
  return search.has("bucket") && search.getAll("group_by").join() === "harness";
}

/** Whether a metric request is a figure's total: neither in buckets nor ranked as a table. */
function isFigureTotal(request: Request): boolean {
  const search = new URL(request.url).searchParams;
  return !search.has("bucket") && !search.has("order");
}

/**
 * The text of the cell under `header` in the row whose name matches `name`, of the table that has
 * the header.
 */
function cellText(name: RegExp, header: string): string | null | undefined {
  const column = screen
    .getAllByRole("columnheader")
    .find((candidate) => candidate.textContent === header);
  const table = column?.closest("table");
  if (column === undefined || table === null || table === undefined) return undefined;
  const at = within(table).getAllByRole("columnheader").indexOf(column);
  const cells = within(table)
    .getAllByRole("row")
    .map((tableRow) => within(tableRow).queryAllByRole("cell"))
    .find((rowCells) => name.test(rowCells[0]?.textContent ?? ""));
  return cells?.[at]?.textContent;
}

/** Renders the app on the Tools page at `path`, with the query client its queries run in. */
function renderToolsPage(path = "/tools"): ReturnType<typeof getRouter> {
  const router = getRouter();
  router.update({
    ...router.options,
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  // The root route renders the whole document, so it mounts on `document` as in the browser.
  render(<RouterProvider router={router} />, { container: document });
  return router;
}

test(
  "the selected figure's chart names what its range lacks, not tool calls the range has",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    renderToolsPage();

    const waits = await screen.findByRole("tab", { name: /^Permission waits/u });
    await waitFor(() => {
      expect(waits.textContent).toMatch(/^Permission waits0/u);
    });
    fireEvent.click(waits);
    await screen.findByText("No permission waits in this range");
    expect(screen.queryByText(/^No (tool )?calls in/u)).toBeNull();
  },
);

test(
  "Tools leaves the call map and error groups for when they scroll into view",
  RENDER_TIMEOUT,
  async () => {
    const { show } = stubHasShown({ hasShown: false });
    serveTools();
    renderToolsPage();
    const waits = await screen.findByRole("tab", { name: /^Permission waits/u });
    await waitFor(() => expect(waits.textContent).toMatch(/^Permission waits0/u));
    expect(screen.getByText("Loading Call map")).toBeDefined();
    expect(screen.getByText("Loading Error groups")).toBeDefined();

    act(show);
    await screen.findByRole("button", { name: "cargo test exited 101: show an example failure" });
    await waitFor(() => expect(screen.queryByText("Loading Call map")).toBeNull());
  },
);

test(
  "the hero names a failed first load of its chart as what it couldn't load",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    server.use(
      http.get("*/api/v0/metrics/tools.calls", ({ request }) =>
        isFigureChart(request) ? problem() : undefined,
      ),
    );
    renderToolsPage();

    const hero = await screen.findByRole("tabpanel");
    // The error row names the short message; the raw problem waits behind its details button.
    const error = await within(hero).findByRole("alert");
    expect(error.textContent).toContain("Bad request.");
    fireEvent.click(within(error).getByRole("button", { name: "Error details" }));
    await screen.findByText("Bad request: range too long");
  },
);

test(
  "a failed refresh of the chart keeps the figures and names the failure with a retry",
  RENDER_TIMEOUT,
  async () => {
    let isDown = false;
    serveTools();
    server.use(
      // A compared total that never loads leaves the failed refresh its line.
      http.get("*/api/v0/metrics/tools.calls", ({ request }) =>
        isPreviousPeriod(request) && isFigureTotal(request) ? problem() : undefined,
      ),
      http.get("*/api/v0/metrics/:metricId", ({ request }) =>
        isDown && isFigureChart(request) ? problem() : undefined,
      ),
    );
    const { queryClient } = renderToolsPage().options.context;
    const calls = await screen.findByRole("tab", { name: /^Tool calls/u });
    await waitFor(() => {
      expect(calls.textContent).toMatch(/^Tool calls12/u);
    });

    isDown = true;
    await act(() => queryClient.refetchQueries());
    const refreshError = await screen.findByRole("alert");
    expect(refreshError.textContent).toMatch(/Refresh failed: Bad request\.(?!\.)/u);
    expect(calls.textContent).toMatch(/^Tool calls12/u);

    isDown = false;
    fireEvent.click(within(refreshError).getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.queryAllByRole("alert")).toEqual([]);
    });
  },
);

test.each([
  {
    metricId: "tools.context_cost",
    groupedBy: null,
    what: "estimated context cost",
    header: "Est. cost",
    unloaded: NO_VALUE,
    loaded: /^≈Total at API prices, \$2\.00, /u,
  },
  // Without the decisions, a row's Decisions cell has the denied count its calls give.
  {
    metricId: "tools.waits",
    groupedBy: "permission_decision",
    what: "decisions",
    header: "Decisions",
    unloaded: "2",
    loaded: /^2 denied$/u,
  },
] as const)(
  "the table keeps its rows when the $what fails to load, and names the failure with a retry",
  RENDER_TIMEOUT,
  async ({ metricId, groupedBy, what, header, unloaded, loaded }) => {
    let isDown = true;
    serveTools();
    server.use(
      http.get(`*/api/v0/metrics/${metricId}`, ({ request }) => {
        const search = new URL(request.url).searchParams;
        const isFailing =
          search.has("order") &&
          (groupedBy === null || search.getAll("group_by").includes(groupedBy));
        return isDown && isFailing ? problem() : undefined;
      }),
    );
    renderToolsPage();
    // A column that fails to load is one warning icon beside the title of what shows its rows.
    const warning = await screen.findByRole("button", {
      name: `The ${what} couldn't load (Bad request.), so those columns read ${NO_VALUE}.`,
    });
    expect(screen.queryAllByRole("alert")).toEqual([]);
    await screen.findAllByRole("cell", { name: /Read/u });
    expect(cellText(/^Read/u, header)).toBe(unloaded);

    isDown = false;
    fireEvent.click(warning);
    fireEvent.click(await screen.findByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(cellText(/^Read/u, header)).toMatch(loaded);
    });
    expect(screen.queryAllByRole("button", { name: /couldn't load/u })).toEqual([]);
  },
);

test(
  "the context tokens figure and the context fillers read what the tools' results added",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    renderToolsPage();

    const context = await screen.findByRole("tab", { name: /^Context tokens/u });
    await waitFor(() => {
      expect(context.textContent).toMatch(/^Context tokens480/u);
    });
    await screen.findAllByRole("cell", { name: /Read/u });
    await waitFor(() => {
      expect(cellText(/^Read/u, "Context tokens")).toBe("480");
    });
    await waitFor(() => {
      expect(cellText(/^Read/u, "Est. cost")).toMatch(/^≈Total at API prices, \$2\.00, /u);
    });
  },
);

test(
  "the error groups list the actionable ones first, mark a refusal rule's group, and count the probes left out",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    renderToolsPage();

    const heading = await screen.findByRole("heading", { name: "Error groups" });
    const panel = heading.closest("section");
    if (panel === null) throw new Error("no Error groups panel");
    const cargo = await within(panel).findByRole("button", {
      name: "cargo test exited 101: show an example failure",
    });
    const cargoRow = cargo.closest("tr");
    if (cargoRow === null) throw new Error("no cargo row");
    expect(
      within(cargoRow)
        .getAllByRole("cell")
        .map((cell) => cell.textContent),
    ).toEqual([
      "Claude Code: cargo test exited 101Bash · cargo test",
      "3",
      "6",
      "4",
      expect.any(String),
    ]);
    expect(within(panel).queryByText("Claude Code blocked sleep polling")).toBeNull();
    // The probes left out are counted behind the title's info button.
    fireEvent.click(within(panel).getByRole("button", { name: "About the probes left out" }));
    expect(
      await screen.findByText(/207 expected exits from rg, grep, git grep and 1 more not counted/u),
    ).toBeDefined();

    fireEvent.click(within(panel).getByRole("button", { name: "All" }));
    const refusal = await within(panel).findByRole("button", {
      name: "Claude Code blocked sleep polling: show an example failure",
    });
    expect(refusal.closest("td")?.textContent).toContain("refusal rule");
    expect(refusal.closest("td")?.textContent).toContain("claude_code.sleep_blocker");

    // A row opens its representative failure, which names its event and links to its session.
    fireEvent.click(
      within(panel).getByRole("button", { name: "rate_limit 429: show an example failure" }),
    );
    const failure = await within(panel).findByRole("region", { name: "Representative failure" });
    expect(within(failure).getByText("event-1")).toBeDefined();
    expect(within(failure).getByRole("link", { name: "Open session" }).getAttribute("href")).toBe(
      "/sessions/session-1",
    );
    // The example is the group's latest failure, so it is dated by the group's last time seen.
    expect(failure.querySelector("time")?.getAttribute("dateTime")).toBe("2026-11-11T10:00:00Z");
  },
);

test(
  "only a group whose representative call was recorded reads its recorded content",
  RENDER_TIMEOUT,
  async () => {
    const readCalls: string[] = [];
    serveTools();
    server.use(
      getErrorGroupsMockHandler({
        ...ERROR_GROUPS,
        error_groups: [
          errorGroup("recorded", {
            title: "recorded call failed",
            failure: {
              kind: "tool_call",
              tool: "Bash",
              program: null,
              subcommand: null,
              exit_code: 1,
              refusal_rule: null,
            },
            representative_tool: { name: "Bash", tool_kind: "builtin", category: "shell" },
          }),
          // The failure names its tool, but no recorded call gives it a kind, so no tool represents it.
          errorGroup("unrecorded", {
            title: "no call recorded",
            failure: {
              kind: "tool_call",
              tool: "Bash",
              program: null,
              subcommand: null,
              exit_code: 1,
              refusal_rule: null,
            },
          }),
        ],
      }),
      http.get("*/api/v0/sessions/:sessionId/tools/:callId/content", ({ params }) => {
        readCalls.push(String(params["callId"]));
        return problem();
      }),
    );
    renderToolsPage();

    const heading = await screen.findByRole("heading", { name: "Error groups" });
    const panel = heading.closest("section");
    if (panel === null) throw new Error("no Error groups panel");
    // One example is open at a time, so the unrecorded group's opens and closes first.
    fireEvent.click(
      await within(panel).findByRole("button", {
        name: "no call recorded: show an example failure",
      }),
    );
    expect(
      await within(panel).findByRole("region", { name: "Representative failure" }),
    ).toBeDefined();
    fireEvent.click(
      within(panel).getByRole("button", { name: "recorded call failed: show an example failure" }),
    );
    await waitFor(() => {
      expect(readCalls).toEqual(["recorded-event"]);
    });
  },
);

test(
  "under a harness scope the probe note is left out, and a cut list that holds none of its groups says so",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    server.use(getErrorGroupsMockHandler({ ...ERROR_GROUPS, is_truncated: true }));
    renderToolsPage("/tools?harness=codex");

    const heading = await screen.findByRole("heading", { name: "Error groups" });
    const panel = heading.closest("section");
    if (panel === null) throw new Error("no Error groups panel");
    expect(
      await within(panel).findByText(/^None of the most recently seen groups is Codex's/u),
    ).toBeDefined();
    expect(within(panel).queryByText(/^No error group to act on/u)).toBeNull();
    expect(within(panel).queryByRole("button", { name: "About the probes left out" })).toBeNull();
  },
);

test(
  "a failed first read of the context tokens is the error of both context panels, with a retry",
  RENDER_TIMEOUT,
  async () => {
    let isDown = true;
    serveTools();
    server.use(
      http.get("*/api/v0/metrics/tools.context", ({ request }) =>
        isDown && new URL(request.url).searchParams.getAll("group_by").includes("tool")
          ? problem()
          : undefined,
      ),
    );
    renderToolsPage();

    const panelOf = async (title: string) => {
      const heading = await screen.findByRole("heading", { name: title });
      const panel = heading.closest("section");
      if (panel === null) throw new Error(`no ${title} panel`);
      return panel;
    };
    const programs = await panelOf("Programs inside shell calls");
    expect((await within(programs).findByRole("alert")).textContent).toContain("Bad request.");
    const fillers = await panelOf("Context fillers");
    expect((await within(fillers).findByRole("alert")).textContent).toContain("Bad request.");

    isDown = false;
    fireEvent.click(within(fillers).getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.queryAllByRole("alert")).toEqual([]);
    });
  },
);

test(
  "a failed shell breakdown keeps its own retry beside the call map",
  RENDER_TIMEOUT,
  async () => {
    let isDown = true;
    serveTools();
    server.use(
      http.get("*/api/v0/metrics/tools.shell_context", () => (isDown ? problem() : undefined)),
    );
    renderToolsPage();

    const heading = await screen.findByRole("heading", { name: "Programs inside shell calls" });
    const programs = heading.closest("section");
    if (programs === null) throw new Error("no programs panel");
    const alert = await within(programs).findByRole("alert");
    expect(alert.textContent).toContain("Bad request.");
    expect(screen.getAllByRole("alert")).toEqual([alert]);
    // The independent fillers ranking still has its own context measurements.
    await screen.findByRole("columnheader", { name: /Context tokens/u });

    isDown = false;
    fireEvent.click(within(programs).getByRole("button", { name: "Retry" }));
    // This range contains no shell calls. Only a successful read can remove the panel.
    await waitFor(() => {
      expect(screen.queryByRole("heading", { name: "Programs inside shell calls" })).toBeNull();
    });
  },
);

test(
  "the picked figure is in the URL, and opening the URL restores it",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    const router = renderToolsPage();
    fireEvent.click(await screen.findByRole("tab", { name: /^Permission waits/u }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ figure: "waits" });
    });
    cleanup();

    renderToolsPage("/tools?figure=waits");
    const waits = await screen.findByRole("tab", { name: /^Permission waits/u });
    expect(waits.getAttribute("aria-selected")).toBe("true");
  },
);

test(
  "each harness keeps its call count under another harness's filter",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    renderToolsPage("/tools?harness=codex");

    const claude = await screen.findByRole("checkbox", { name: "Claude Code" });
    await waitFor(() => {
      expect(claude.closest("label")?.textContent).toMatch(/^Claude Code12/u);
    });
  },
);

test("the hero marks the picked harness's changes", RENDER_TIMEOUT, async () => {
  serveTools();
  server.use(
    getChangeMarkersMockHandler(({ request }) => {
      // Only a read filtered to the picked harness answers its marker.
      const isPicked = new URL(request.url).searchParams.get("harness") === "claude-code";
      return {
        markers: !isPicked
          ? []
          : [
              {
                at: new Date().toISOString(),
                harness: "claude-code",
                change: { kind: "harness_version", version: "2.1.318", previous: "2.1.317" },
                hosts: [],
              },
            ],
        is_truncated: false,
      };
    }),
  );
  renderToolsPage("/tools?harness=claude-code");

  await waitFor(() => {
    expect(JSON.stringify(drawnOptions.map((option) => option.series))).toContain(
      "Claude Code 2.1.318",
    );
  });
});

test(
  "the p95 figure, whose chart draws no change marks, warns of none",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    server.use(getChangeMarkersMockHandler({ markers: [], is_truncated: true }));
    renderToolsPage("/tools");
    expect(
      await screen.findByRole("button", { name: /so it marks the latest 0\./u }),
    ).toBeDefined();

    cleanup();
    renderToolsPage("/tools?figure=p95");
    await screen.findByRole("tab", { name: /^p95 duration/u, selected: true });
    expect(screen.queryByRole("button", { name: /so it marks the latest/u })).toBeNull();
  },
);
