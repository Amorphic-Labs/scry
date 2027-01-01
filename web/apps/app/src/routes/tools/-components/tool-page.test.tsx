import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import type { CalendarBucket, MetricResponse, MetricUnit } from "@scry/api/model";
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
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { stubHasShown } from "#/lib/has-shown-stub";
import { getRouter } from "#/router";

// happy-dom has no canvas, so the chart engine mounts charts that draw nothing.
vi.mock(import("#/components/charts/echarts-engine"));
vi.mocked(mountChart).mockReturnValue({
  setOption: () => undefined,
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
});

const server = setupServer();

// Each test renders the whole app and loads the page's chunk, which takes seconds on a busy machine.
const RENDER_TIMEOUT = { timeout: 20_000 };
configure({ asyncUtilTimeout: 15_000 });

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
beforeEach(() => {
  // Every panel reads as it would once scrolled to.
  stubHasShown({ hasShown: true });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.unstubAllGlobals();
});
afterAll(() => {
  server.close();
});

/** Every value the tools metrics answer, its unit and what the synthetic tool's records give it. */
const VALUES: Readonly<Record<string, { unit: MetricUnit; amount: number }>> = {
  call_count: { unit: "count", amount: 12 },
  run_count: { unit: "count", amount: 12 },
  failure_count: { unit: "count", amount: 6 },
  failure_rate: { unit: "ratio", amount: 0.5 },
  denied_count: { unit: "count", amount: 0 },
  duration_ms_p50: { unit: "milliseconds", amount: 10 },
  duration_ms_p95: { unit: "milliseconds", amount: 40 },
  permission_check_ms_p95: { unit: "milliseconds", amount: 25 },
  result_bytes_p95: { unit: "bytes", amount: 100 },
  wait_count: { unit: "count", amount: 3 },
  wait_ms: { unit: "milliseconds", amount: 6000 },
  wait_ms_p95: { unit: "milliseconds", amount: 3000 },
  context_tokens: { unit: "count", amount: 480 },
  measured_call_count: { unit: "count", amount: 3 },
  cost_estimated: { unit: "nano_usd", amount: 2e9 },
  unpriced_call_count: { unit: "count", amount: 0 },
  llm_call_count: { unit: "count", amount: 1 },
  priced_line_count: { unit: "count", amount: 1 },
  unpriced_line_count: { unit: "count", amount: 0 },
};

/** The values of the metrics of a program's or a hook's runs. */
const RUN_VALUES = [
  "run_count",
  "failure_count",
  "failure_rate",
  "duration_ms_p50",
  "duration_ms_p95",
];

/** The values each metric answers. */
const METRIC_VALUES: Readonly<Record<string, readonly string[]>> = {
  "tools.calls": [
    "call_count",
    "failure_count",
    "failure_rate",
    "denied_count",
    "duration_ms_p50",
    "duration_ms_p95",
    "permission_check_ms_p95",
    "result_bytes_p95",
  ],
  "tools.shell_runs": RUN_VALUES,
  "tools.hook_runs": RUN_VALUES,
  "tools.waits": ["wait_count", "wait_ms", "wait_ms_p95"],
  "tools.context": ["context_tokens", "measured_call_count"],
  "tools.context_cost": ["cost_estimated", "unpriced_call_count", "measured_call_count"],
  "tools.shell_context": ["context_tokens", "measured_call_count"],
  "tools.shell_context_cost": ["cost_estimated", "unpriced_call_count", "measured_call_count"],
  "tools.attributed_cost": [
    "cost_estimated",
    "llm_call_count",
    "priced_line_count",
    "unpriced_line_count",
  ],
};

/** One record of the synthetic tools: its dimension values by name, where a missing one is unknown. */
type SyntheticRecord = Readonly<Record<string, string | null>>;

/** The records each metric holds; a request keeps those its filters match, one series per group. */
const RECORDS: Readonly<Record<string, readonly SyntheticRecord[]>> = {
  "tools.calls": [
    { harness: "claude-code", kind: "builtin", tool: "Read", category: "file_read" },
    { harness: "claude-code", kind: "builtin", tool: "Bash", category: "shell" },
    {
      harness: "claude-code",
      kind: "mcp",
      mcp_server: "linear",
      tool: "mcp__linear__list_issues",
      category: "mcp",
    },
    {
      harness: "claude-code",
      kind: "subagent",
      subagent_type: "general-purpose",
      tool: "Agent",
      category: "agent_message",
    },
  ],
  "tools.waits": [
    { harness: "claude-code", kind: "builtin", tool: "Read", wait_kind: "permission" },
    { harness: "claude-code", kind: "builtin", tool: "Bash", wait_kind: "permission" },
    {
      harness: "claude-code",
      kind: "mcp",
      mcp_server: "linear",
      tool: "mcp__linear__list_issues",
      wait_kind: "permission",
    },
  ],
  "tools.context": [
    { harness: "claude-code", kind: "builtin", tool: "Read" },
    { harness: "claude-code", kind: "builtin", tool: "Bash" },
    { harness: "claude-code", kind: "mcp", mcp_server: "linear", tool: "mcp__linear__list_issues" },
  ],
  "tools.context_cost": [
    { harness: "claude-code", kind: "builtin", tool: "Read", billing_kind: "metered" },
    { harness: "claude-code", kind: "builtin", tool: "Bash", billing_kind: "metered" },
    {
      harness: "claude-code",
      kind: "mcp",
      mcp_server: "linear",
      tool: "mcp__linear__list_issues",
      billing_kind: "metered",
    },
  ],
  "tools.attributed_cost": [
    {
      harness: "claude-code",
      mcp_server: "linear",
      mcp_tool: "list_issues",
      billing_kind: "included",
    },
    // A skill no call in the range or the last 7 days named, only the model calls it led.
    { harness: "claude-code", skill: "release-notes", billing_kind: "metered" },
  ],
  // Two exit codes of one program: a run that failed, and a run that reports none.
  "tools.shell_runs": [
    { harness: "claude-code", tool: "Bash", program: "git", subcommand: "status", exit_code: "1" },
    { harness: "claude-code", tool: "Bash", program: "git", subcommand: "status", exit_code: null },
    {
      harness: "claude-code",
      tool: "OtherShell",
      program: "wrong-program",
      subcommand: null,
      exit_code: "0",
    },
  ],
  "tools.shell_context": [
    { harness: "claude-code", tool: "Bash", program: "git", subcommand: "status" },
    { harness: "claude-code", tool: "OtherShell", program: "wrong-program", subcommand: null },
  ],
  "tools.shell_context_cost": [
    {
      harness: "claude-code",
      tool: "Bash",
      program: "git",
      subcommand: "status",
      billing_kind: "metered",
    },
    {
      harness: "claude-code",
      tool: "OtherShell",
      program: "wrong-program",
      subcommand: null,
      billing_kind: "metered",
    },
  ],
  "tools.hook_runs": [{ event: "PreToolUse", command: "scry hook" }],
};

/** Whether `record` has the value each of a request's `filter`s, written `dimension:value`, names. */
function matches(record: SyntheticRecord, filters: readonly string[]): boolean {
  return filters.every((filter) => {
    const at = filter.indexOf(":");
    return record[filter.slice(0, at)] === filter.slice(at + 1);
  });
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
 * Answers each tools metric with the series of `RECORDS` that its request's filters keep, one per
 * group of its `group_by`, each with the values `VALUES` gives, and with none where no record
 * matches.
 */
function serveTools() {
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getMetricMockHandler(({ params, request }): MetricResponse => {
      const { metricId } = params;
      const search = new URL(request.url).searchParams;
      const from = search.get("from") ?? "";
      const dimensions = search.getAll("group_by").filter((name) => name !== "");
      const names = METRIC_VALUES[metricId];
      if (names === undefined) throw new Error(`cannot answer metric ${metricId}`);
      const shared = metricId.startsWith("tools.shell_context");
      const amounts: typeof VALUES = shared
        ? {
            ...VALUES,
            context_tokens: { unit: "count", amount: 720 },
            cost_estimated: { unit: "nano_usd", amount: 3e9 },
          }
        : VALUES;
      const kept = (RECORDS[metricId] ?? []).filter((record) =>
        matches(record, search.getAll("filter")),
      );
      const groups = new Map(
        kept.map((record) => [
          dimensions.map((name) => record[name] ?? null).join("\u0000"),
          dimensions.map((name) => record[name] ?? null),
        ]),
      );
      return {
        metric: metricId,
        from,
        to: search.get("to") ?? "",
        bucket: calendarBucket(search.get("bucket")),
        dimensions,
        values: names.map((name) => ({
          name,
          description: "",
          unit: VALUES[name]?.unit ?? "count",
          is_additive:
            !shared && !["failure_rate", "duration_ms_p50", "duration_ms_p95"].includes(name),
          empty_bucket: "zero",
        })),
        series: [...groups.values()].map((group) => ({
          dimensions: group,
          points: [
            { start: from, samples: 1, values: names.map((name) => amounts[name]?.amount ?? null) },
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

/** Renders the app at `path`. */
function renderAt(path: string) {
  const router = getRouter();
  router.update({ ...router.options, history: createMemoryHistory({ initialEntries: [path] }) });
  // The root route renders the whole document, so it mounts on `document` as in the browser.
  render(<RouterProvider router={router} />, { container: document });
  return router;
}

test(
  "a tool's page names the tool and its kind, and each tile reads the tool's own records",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    renderAt("/tools/builtin%3ARead");

    await screen.findByRole("heading", { name: "Built-in tool Read", level: 1 });
    expect(screen.getByText("Built-in tool")).toBeTruthy();
    // The top bar names the page, then the tool, with its harness and kind beside it.
    await waitFor(() => {
      const header = screen.getAllByRole("banner")[0]?.textContent ?? "";
      expect(header).toContain("Tools");
      expect(header).toContain("Read");
    });
    const calls = await screen.findByRole("tab", { name: /^Calls/u });
    await waitFor(() => {
      expect(calls.textContent).toMatch(/^Calls12/u);
    });
    expect(
      within(await screen.findByRole("tab", { name: /^Permission waits/u })).getByText("3"),
    ).toBeTruthy();
    expect((await screen.findByRole("tab", { name: /^Context tokens/u })).textContent).toMatch(
      /^Context tokens480/u,
    );
    // The failure rate of 0.5 is a problem of the tool, named in its header and on its own line.
    expect(await screen.findAllByText("Failing")).toHaveLength(2);
  },
);

test("picking a tile selects it, and a built-in tool has every tile", RENDER_TIMEOUT, async () => {
  serveTools();
  const router = renderAt("/tools/builtin%3ARead");

  const waits = await screen.findByRole("tab", { name: /^Permission waits/u });
  fireEvent.click(waits);
  await waitFor(() => {
    expect(waits.getAttribute("aria-selected")).toBe("true");
  });
  // The pick is in the URL, so Back from another page and a shared link both keep it.
  expect(router.state.location.search).toMatchObject({ figure: "waits" });
  const tiles = ["Calls", "Failure rate", "p95, incl. waits", "Permission waits", "Context tokens"];
  for (const label of [...tiles, "Est. cost"]) {
    expect(screen.getByRole("tab", { name: new RegExp(`^${label}`, "u") })).toBeTruthy();
  }
});

test("the Est. cost chart's key marks money with the top bar's basis", RENDER_TIMEOUT, async () => {
  serveTools();
  renderAt("/tools/builtin%3ARead");

  fireEvent.click(await screen.findByRole("tab", { name: /^Est\. cost/u }));
  // The total at API prices by default, so each figure carries its `≈`.
  await waitFor(() => {
    const key = within(screen.getByRole("tabpanel")).getAllByRole("listitem");
    expect(key.map((entry) => entry.textContent)).toContainEqual(
      expect.stringMatching(/^Claude Code≈\$2\.00/u),
    );
  });
});

test(
  "a tool that never ran, a skill with no spend either, and a path naming no kind, show the not-found page",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    renderAt("/tools/builtin%3ANoSuchTool");
    await screen.findByRole("heading", { name: "Page not found", level: 1 });
    cleanup();

    renderAt("/tools/bogus%3ARead");
    await screen.findByRole("heading", { name: "Page not found", level: 1 });
    cleanup();

    // A skill with no call and no spend attributed to it in the range.
    renderAt("/tools/skill%3Ano-such-skill");
    await screen.findByRole("heading", { name: "Page not found", level: 1 });
  },
);

test("a missing tool stays pending during the seven-day check", RENDER_TIMEOUT, async () => {
  let release = () => {};
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  let isChecking = false;
  serveTools();
  server.use(
    http.get("*/api/v0/metrics/tools.calls", async ({ request }) => {
      const params = new URL(request.url).searchParams;
      const start = Date.parse(params.get("from") ?? "");
      // The displayed six hours and the compared six hours both fit inside a day.
      if (start < Date.now() - 86_400_000) {
        isChecking = true;
        await gate;
      }
      return undefined;
    }),
  );
  renderAt("/tools/builtin%3ANoSuchTool?range=6h");
  try {
    await waitFor(() => {
      expect(isChecking).toBe(true);
    });
    expect(screen.getByText("Loading…")).toBeTruthy();
    expect(screen.queryByRole("tab", { name: /^Calls/u })).toBeNull();
  } finally {
    release();
  }
  await screen.findByRole("heading", { name: "Page not found", level: 1 });
});

test("a tool's Details read its permission check's p95", RENDER_TIMEOUT, async () => {
  serveTools();
  renderAt("/tools/builtin%3ARead");
  const details = (await screen.findByRole("heading", { name: "Details" })).closest("section");
  if (details === null) throw new Error("the Details heading has no panel");
  await waitFor(() => {
    expect(details.textContent).toContain("Permission check p9525 ms");
  });
});

test("a skill with spend but no call shows its page and the spend", RENDER_TIMEOUT, async () => {
  serveTools();
  renderAt("/tools/skill%3Arelease-notes");
  expect(await screen.findByText("Attributed spend")).toBeTruthy();
});

test(
  "a shell tool's page lists only its parsed programs, with shared context and exit codes",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    renderAt("/tools/builtin%3ABash");

    await screen.findByRole("heading", { name: "Built-in tool Bash", level: 1 });
    const programs = (await screen.findByRole("heading", { name: "Programs" })).closest("section");
    if (programs === null) throw new Error("the Programs heading has no panel");
    fireEvent.click(within(programs).getByRole("button", { name: "About programs" }));
    expect(
      await screen.findByText(
        /Parsed from Bash commands in Claude Code\. A call that runs several/u,
      ),
    ).toBeTruthy();
    expect(
      (await within(programs).findByRole("link", { name: "git status" })).getAttribute("href"),
    ).toBe("/tools/shell%3Agit%20status");
    // The run that failed is the one non-zero exit; the run that reports no code succeeded.
    await waitFor(() => {
      expect(within(programs).getByRole("row", { name: /git status/u }).textContent).toContain(
        "12 non-zero",
      );
    });
    expect(within(programs).queryByRole("link", { name: "wrong-program" })).toBeNull();
    expect(within(programs).getByRole("columnheader", { name: /Shared context/u })).toBeTruthy();
    expect(within(programs).getByRole("columnheader", { name: /Shared est\. cost/u })).toBeTruthy();
    const git = within(programs).getByRole("row", { name: /git status/u });
    await waitFor(() => {
      expect(git.textContent).toContain("720");
      expect(git.textContent).toContain("$3.00");
    });
  },
);

test("an MCP server's page lists the tools that were called on it", RENDER_TIMEOUT, async () => {
  serveTools();
  renderAt("/tools/mcp%3Alinear");

  await screen.findByRole("heading", { name: "MCP server linear", level: 1 });
  const sessionsLink = await screen.findByRole("link", { name: "View sessions" });
  const search = new URL(sessionsLink.getAttribute("href") ?? "", "http://localhost").searchParams;
  expect(search.get("tool")).toBe("mcp:linear");
  expect(search.has("harness")).toBe(false);
  const tools = (await screen.findByRole("heading", { name: "Tools" })).closest("section");
  if (tools === null) throw new Error("the Tools heading has no panel");
  await within(tools).findByText("mcp__linear__list_issues");
  for (const label of ["Est. cost", "Attributed", "Permission waits"]) {
    expect(within(tools).getByRole("columnheader", { name: new RegExp(label, "u") })).toBeTruthy();
  }
  await within(tools).findByText(/1 priced usage lines; 0 unpriced usage lines/u);
});

test(
  "a subagent type's page displays a formatted label while keeping the raw filter identity",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    renderAt("/tools/subagent%3Ageneral-purpose");

    await screen.findByRole("heading", { name: "Subagent type General purpose", level: 1 });
    await waitFor(() => {
      const header = screen.getAllByRole("banner")[0]?.textContent ?? "";
      expect(header).toContain("General purpose");
      expect(header).not.toContain("general-purpose");
    });
    expect(screen.getByRole("button", { name: "About General purpose" })).toBeTruthy();
    const sessionsLink = await screen.findByRole("link", { name: "View sessions" });
    const search = new URL(sessionsLink.getAttribute("href") ?? "", "http://localhost")
      .searchParams;
    expect(search.get("tool")).toBe("subagent:general-purpose");
  },
);

test.each([
  {
    id: "hook%3APreToolUse%3A%20scry%20hook",
    name: "PreToolUse: scry hook",
    chip: "Hook",
    shared: false,
  },
  { id: "shell%3Agit%20status", name: "git status", chip: "Shell program", shared: true },
])(
  "the page of $name exposes only its supported call and shared-context tiles",
  RENDER_TIMEOUT,
  async ({ id, name, chip, shared }) => {
    serveTools();
    renderAt(`/tools/${id}`);

    await screen.findByRole("heading", { name: `${chip} ${name}`, level: 1 });
    const calls = await screen.findByRole("tab", { name: /^Calls/u });
    await waitFor(() => {
      expect(calls.textContent).toMatch(/^Calls12/u);
    });
    for (const label of ["Failure rate", "p95, incl. waits"]) {
      expect(screen.getByRole("tab", { name: new RegExp(`^${label}`, "u") })).toBeTruthy();
    }
    for (const label of ["Permission waits", "Context tokens", "Est. cost"]) {
      expect(screen.queryByRole("tab", { name: new RegExp(`^${label}`, "u") })).toBeNull();
    }
    for (const label of ["Shared call context", "Shared result context cost"]) {
      const tile = screen.queryByRole("tab", { name: new RegExp(`^${label}`, "u") });
      if (shared) expect(tile).toBeTruthy();
      else expect(tile).toBeNull();
    }
    if (shared) {
      await waitFor(() => {
        expect(screen.getByRole("tab", { name: /^Shared call context/u }).textContent).toContain(
          "720",
        );
        expect(
          screen.getByRole("tab", { name: /^Shared result context cost/u }).textContent,
        ).toContain("$3.00");
      });
    }
  },
);

test(
  "a program with no subcommand says its page counts every subcommand, and one with a subcommand does not",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    renderAt("/tools/shell%3Agit");
    await screen.findByRole("heading", { name: "Shell program git", level: 1 });
    fireEvent.click(await screen.findByRole("button", { name: "About git" }));
    await screen.findByText("A program run through a shell tool, every subcommand counted");
    cleanup();

    renderAt("/tools/shell%3Agit%20status");
    await screen.findByRole("heading", { name: "Shell program git status", level: 1 });
    fireEvent.click(await screen.findByRole("button", { name: "About git status" }));
    await screen.findByText("A program run through a shell tool");
    expect(screen.queryByText(/every subcommand/u)).toBeNull();
  },
);

test(
  "a program's page opened from a tool's page starts on its first tile, not the one picked before",
  RENDER_TIMEOUT,
  async () => {
    serveTools();
    renderAt("/tools/builtin%3ABash");

    const waits = await screen.findByRole("tab", { name: /^Permission waits/u });
    fireEvent.click(waits);
    await waitFor(() => {
      expect(waits.getAttribute("aria-selected")).toBe("true");
    });
    fireEvent.click(await screen.findByRole("link", { name: "git status" }));

    await screen.findByRole("heading", { name: "Shell program git status", level: 1 });
    const calls = await screen.findByRole("tab", { name: /^Calls/u });
    expect(calls.getAttribute("aria-selected")).toBe("true");
  },
);

test(
  "the Programs table stays pending, not empty, while the compared period's programs load",
  RENDER_TIMEOUT,
  async () => {
    let release = () => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const answered = new Set<string>();
    serveTools();
    server.use(
      http.get("*/api/v0/metrics/tools.shell_runs", async ({ request }) => {
        const search = new URL(request.url).searchParams;
        if (!search.has("order") && !search.has("bucket")) return undefined;
        if (isPreviousPeriod(request)) {
          await gate;
        } else if (search.has("bucket")) {
          answered.add("trend");
        } else {
          answered.add(search.getAll("group_by").includes("exit_code") ? "exit codes" : "current");
        }
        return undefined;
      }),
    );
    const router = renderAt("/tools/builtin%3ABash");

    // Once everything but the compared period has answered and been drawn, the table is not empty.
    await waitFor(() => {
      expect(answered).toEqual(new Set(["trend", "exit codes", "current"]));
    });
    // Only the response held above should still be pending.
    await waitFor(() => {
      expect(router.options.context.queryClient.isFetching()).toBe(1);
    });
    expect(screen.queryByText("No programs ran in this range")).toBeNull();

    release();
    await screen.findByRole("link", { name: "git status" });
  },
);

test.each([
  {
    path: "/tools/builtin%3ABash",
    metricId: "tools.shell_runs",
    panel: "Programs",
    row: "git status",
    // The compared period's programs are the only read that fails.
    isFailing: (request: Request) => isPreviousPeriod(request),
  },
  {
    path: "/tools/mcp%3Alinear",
    metricId: "tools.calls",
    panel: "Tools",
    row: "mcp__linear__list_issues",
    // The MCP server's tools table: a table read, grouped by tool.
    isFailing: (request: Request) =>
      new URL(request.url).searchParams.getAll("group_by").includes("tool"),
  },
])(
  "the $panel panel names a failed first load of its table, and its retry loads it",
  RENDER_TIMEOUT,
  async ({ path, metricId, panel, row, isFailing }) => {
    let isDown = true;
    serveTools();
    server.use(
      http.get(`*/api/v0/metrics/${metricId}`, ({ request }) => {
        const search = new URL(request.url).searchParams;
        return isDown && search.has("order") && isFailing(request) ? problem() : undefined;
      }),
    );
    renderAt(path);

    const section = (await screen.findByRole("heading", { name: panel })).closest("section");
    if (section === null) throw new Error(`the ${panel} heading has no panel`);
    const error = await within(section).findByRole("alert");
    // The short message names it; the raw problem waits behind the error's details button.
    expect(error.textContent).toContain("Bad request.");
    fireEvent.click(within(error).getByRole("button", { name: "Error details" }));
    await screen.findByText("Bad request: range too long");

    isDown = false;
    fireEvent.click(within(error).getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(within(section).queryByRole("alert")).toBeNull();
    });
    await within(section).findByText(row);
  },
);
