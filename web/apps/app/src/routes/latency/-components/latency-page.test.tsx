import { getChangeMarkersMockHandler } from "@scry/api/endpoints/changes/changes.msw";
import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import { getListSessionsMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import type { CalendarBucket, MetricResponse, MetricValue } from "@scry/api/model";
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
import { HttpResponse, delay, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { NO_VALUE } from "#/components/charts/format";
import type { ChartOption } from "#/components/charts/options";
import { NARROW_HIDDEN, PHONE_HIDDEN } from "#/components/ui/sortable-table";
import { CHART_STYLE_PRESETS, setAppearance } from "#/lib/appearance";
import { stubHasShown } from "#/lib/has-shown-stub";
import { DAY_MS } from "#/lib/time-range";
import { getRouter } from "#/router";
import { listItem } from "#/routes/sessions/-components/session-fixtures";
import { shellHandlers } from "#/test-shell";

// happy-dom has no canvas, so the chart engine mounts charts that draw nothing and keeps each
// chart's latest options by its label.
const drawnOptions = new Map<string, ChartOption>();
vi.mock(import("#/components/charts/echarts-engine"));
vi.mocked(mountChart).mockImplementation((element) => ({
  setOption: (option) => {
    drawnOptions.set(element.getAttribute("aria-label") ?? "", option);
  },
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
}));

const server = setupServer(...shellHandlers);

// Each test renders the whole app and loads the page's chunk, which takes seconds on a busy machine.
const RENDER_TIMEOUT = { timeout: 20_000 };
configure({ asyncUtilTimeout: 15_000 });

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
beforeEach(() => {
  // Every panel reads as it would once scrolled to, unless a test holds them below the fold.
  stubHasShown({ hasShown: true });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  drawnOptions.clear();
  setAppearance({ chartStyle: CHART_STYLE_PRESETS.default });
  vi.unstubAllGlobals();
  vi.useRealTimers();
});
afterAll(() => {
  server.close();
});

const PERCENTILES = { p50: "milliseconds", p95: "milliseconds", p99: "milliseconds" } as const;

/** Each metric's values and their units, in the order the API lists them. */
const VALUES: Readonly<Record<string, Readonly<Record<string, MetricValue["unit"]>>>> = {
  "latency.request_ms": PERCENTILES,
  "latency.ttft_ms": PERCENTILES,
  "latency.turn_ms": PERCENTILES,
  "latency.turn_ttft_ms": PERCENTILES,
  "latency.output_tokens_per_s": { tokens_per_s: "tokens_per_second" },
  "latency.errors": { error_count: "count" },
  "latency.attempts_per_call": { attempts_per_call: "multiple", failed_attempt_count: "count" },
  "latency.slow_calls": { slow_count: "count", slow_share: "ratio" },
  "latency.coverage": {
    call_count: "count",
    timed_count: "count",
    ttft_count: "count",
    untimed_share: "ratio",
  },
};

/** One series of a metric's answer: its dimension values and its values, by name. */
interface SyntheticSeries {
  readonly dimensions: Readonly<Record<string, string>>;
  /** A value it leaves out is null in its answer. */
  readonly values: Readonly<Record<string, number>>;
}

const OPUS = { harness: "claude-code", model: "claude-opus-5-5" };

/** A range of 1,310 Claude Code calls to one model, 1,000 of them timed. */
const PARTLY_TIMED: Readonly<Record<string, readonly SyntheticSeries[]>> = {
  "latency.coverage": [
    {
      dimensions: OPUS,
      values: { call_count: 1310, timed_count: 1000, ttft_count: 1000, untimed_share: 310 / 1310 },
    },
  ],
  "latency.request_ms": [{ dimensions: OPUS, values: { p50: 4000, p95: 24_500, p99: 57_700 } }],
};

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

/** Whether a metric request reads the compared period, which ends a week before the range. */
function isPreviousPeriod(search: URLSearchParams): boolean {
  return Date.parse(search.get("to") ?? "") < Date.now() - DAY_MS;
}

/**
 * Answers each metric with `range`'s series over the requested span, and `previous`'s over the
 * compared period, grouped by the request's `group_by`, each series' values in one point; a metric
 * the period's answers don't name answers no series.
 */
function serveLatency(
  range: Readonly<Record<string, readonly SyntheticSeries[]>>,
  previous: Readonly<Record<string, readonly SyntheticSeries[]>> = range,
) {
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getMetricMockHandler(({ params, request }): MetricResponse => {
      const { metricId } = params;
      const search = new URL(request.url).searchParams;
      const from = search.get("from") ?? "";
      const dimensions = search.getAll("group_by").filter((name) => name !== "");
      const values = VALUES[metricId];
      if (values === undefined) throw new Error(`cannot answer metric ${metricId}`);
      const names = Object.keys(values);
      return {
        metric: metricId,
        from,
        to: search.get("to") ?? "",
        bucket: calendarBucket(search.get("bucket")),
        dimensions,
        values: names.map((name) => ({
          name,
          description: "",
          unit: values[name] ?? "count",
          // Every count these metrics answer is a sum, whose groups add up.
          is_additive: values[name] === "count",
          empty_bucket: "gap",
        })),
        series: ((isPreviousPeriod(search) ? previous : range)[metricId] ?? []).map((series) => ({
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

/** The text of the cell under `header` in `table`'s row whose first cell matches `name`. */
function cellText(table: HTMLElement, name: RegExp, header: string): string | null | undefined {
  const at = within(table)
    .getAllByRole("columnheader")
    .findIndex((column) => column.textContent === header);
  const cells = within(table)
    .getAllByRole("row")
    .map((tableRow) => within(tableRow).queryAllByRole("cell"))
    .find((rowCells) => name.test(rowCells[0]?.textContent ?? ""));
  return cells?.[at]?.textContent;
}

/** The panel whose heading is `title`. */
async function panel(title: string): Promise<HTMLElement> {
  const heading = await screen.findByRole("heading", { name: title });
  const section = heading.closest("section");
  if (section === null) throw new Error(`cannot find the ${title} panel`);
  return section;
}

/** The app's router on the Latency page, at `path` with its search. */
function latencyRouter(path = "/latency"): ReturnType<typeof getRouter> {
  const router = getRouter();
  router.update({
    ...router.options,
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  return router;
}

/** Renders the app on the Latency page, at `path` with its search. */
function renderLatencyPage(path = "/latency") {
  // The root route renders the whole document, so it mounts on `document` as in the browser.
  render(<RouterProvider router={latencyRouter(path)} />, { container: document });
}

test(
  "the hero draws a percentile over every call, listing each harness, and stacks a count's harnesses",
  RENDER_TIMEOUT,
  async () => {
    serveLatency(PARTLY_TIMED);
    renderLatencyPage();

    const seriesNames = (label: string) =>
      [drawnOptions.get(label)?.series ?? []].flat().map((series) => series.name);
    await waitFor(() => {
      expect(seriesNames("Duration p50 by harness")).toEqual(["All calls", "Previous period"]);
    });
    // The key lists the harness the line is over, with its own p50.
    const key = await within(screen.getByRole("tabpanel")).findAllByRole("listitem");
    expect(key.map((entry) => entry.textContent)).toContain("Claude Code4.00 s");

    fireEvent.click(screen.getByRole("tab", { name: /^Calls/u }));
    await waitFor(() => {
      expect(seriesNames("Calls by harness")).toEqual(["Claude Code", "Total", "Previous period"]);
    });
  },
);

test("the last hour counts the Sessions list's running sessions", RENDER_TIMEOUT, async () => {
  serveLatency(PARTLY_TIMED);
  server.use(
    getListSessionsMockHandler({
      items: [
        listItem({ id: "1".repeat(32), is_running: true }),
        listItem({ id: "2".repeat(32), is_running: true }),
        listItem({ id: "3".repeat(32), is_running: false }),
      ],
      next_page_token: null,
      session_count: 3,
      facets: { harness: [], status: [], model: [], cwd: [], project: [] },
      as_of: new Date().toISOString(),
    }),
  );
  renderLatencyPage();

  await waitFor(() => {
    const [lastHour] = screen.getAllByText(/over the last hour/u);
    expect(lastHour?.textContent).toMatch(/, 2 sessions running$/u);
  });
});

test("each table draws its own skeleton while its rows load", RENDER_TIMEOUT, async () => {
  serveLatency(PARTLY_TIMED);
  server.use(
    http.get("*/api/v0/metrics/:metricId", async ({ request }) => {
      // Every per-model read stays in flight.
      const groupBy = new URL(request.url).searchParams.getAll("group_by");
      if (groupBy.includes("model")) await delay("infinite");
      return undefined;
    }),
  );
  renderLatencyPage();

  const models = await screen.findByRole("table", { name: "Models", busy: true });
  expect(within(models).queryAllByRole("row").length).toBeGreaterThan(1);
  // The spread column is there before its scale is, so nothing moves when the rows land.
  expect(within(models).getByRole("columnheader", { name: "Spread, p50 to p95" })).toBeDefined();
});

test(
  "a panel below the fold keeps its skeleton until it shows on screen, then reads its rows",
  RENDER_TIMEOUT,
  async () => {
    const { show } = stubHasShown({ hasShown: false });
    serveLatency(PARTLY_TIMED);
    renderLatencyPage();

    // The first screen loads while the Models panel, below it, waits to be scrolled to.
    const band = await panel("Duration over time");
    await within(band).findByRole("button", {
      name: "310 of 1,310 calls have no duration, as when OTel is off, so the percentiles leave them out.",
    });
    const models = await panel("By model");
    expect(within(models).getByRole("table", { name: "Models", busy: true })).toBeDefined();
    expect(within(models).queryByRole("row", { name: /Opus 5\.5/u })).toBeNull();

    act(show);
    const row = await within(models).findByRole("row", { name: /Opus 5\.5/u });
    expect(row.textContent).toContain("24.5 s");
  },
);

test(
  "the percentiles open on one band over every call and switch to each harness's lines",
  RENDER_TIMEOUT,
  async () => {
    serveLatency(PARTLY_TIMED);
    // Every call's percentiles over the range, apart from the one harness's, so the band's key
    // shows which it reads.
    server.use(
      http.get("*/api/v0/metrics/latency.request_ms", ({ request }) => {
        const search = new URL(request.url).searchParams;
        if (search.has("bucket") || search.getAll("group_by").join() !== "") return undefined;
        return HttpResponse.json({
          metric: "latency.request_ms",
          from: search.get("from") ?? "",
          to: search.get("to") ?? "",
          bucket: null,
          dimensions: [],
          values: Object.keys(PERCENTILES).map((name) => ({
            name,
            description: "",
            unit: "milliseconds",
            is_additive: false,
            empty_bucket: "gap",
          })),
          series: [
            {
              dimensions: [],
              points: [
                { start: search.get("from") ?? "", samples: 1, values: [5500, 31_200, 61_000] },
              ],
            },
          ],
          next_page_token: null,
        } satisfies MetricResponse);
      }),
    );
    renderLatencyPage();

    const band = await panel("Duration over time");
    await waitFor(() => {
      expect(drawnOptions.has("Duration percentiles over all calls")).toBe(true);
    });
    expect(drawnOptions.has("Duration percentiles by harness")).toBe(false);
    const key = await within(band).findAllByText(/^All calls p\d\d$/u);
    // Each key entry: its name, a button, then its value.
    expect(key.map((entry) => entry.closest("li")?.textContent)).toEqual([
      "All calls p505.50 s",
      "All calls p9531.2 s",
      "All calls p991 m 01 s",
    ]);

    fireEvent.click(within(band).getByText("By harness"));
    await waitFor(() => {
      expect(drawnOptions.has("Duration percentiles by harness")).toBe(true);
    });
  },
);

test("Grok Build turns stay visible without a single request record", RENDER_TIMEOUT, async () => {
  pinClock();
  serveLatency({
    "latency.turn_ms": [
      { dimensions: { harness: "grok-build" }, values: { p50: 9000, p95: 30_000, p99: 46_000 } },
    ],
  });
  const log = logReads();
  renderLatencyPage("/latency?harness=grok-build");
  const turns = await screen.findByRole("table", { name: "Turns by harness" });
  await within(turns).findByRole("row", { name: /Grok Build/u });
  expect(cellText(turns, /Grok Build/u, "p95")).toContain("30.0 s");
  expect(
    await screen.findByText(/For SDK runs, time in the queue before the run starts is excluded/u),
  ).toBeDefined();
  expect(
    screen.getByRole("button", { name: /No individual model calls were recorded/u }),
  ).toBeDefined();
  expect(screen.queryByRole("heading", { name: "By model" })).toBeNull();
  expect(screen.queryByRole("button", { name: /^Measure:/u })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "About turn duration" }));
  expect(await screen.findByText(/until it finishes or is cancelled/u)).toBeDefined();
  await settle(log);
  expect(log.filter(({ metric }) => metric === "latency.request_ms")).toEqual([]);
  expect(log.filter(({ metric }) => metric === "latency.turn_ttft_ms")).toEqual([]);
  expect(within(turns).queryByRole("columnheader", { name: /TTFT/u })).toBeNull();
  expect(duplicates(log)).toEqual([]);
  fireEvent.keyDown(document, { key: "Escape" });
  fireEvent.click(screen.getByRole("button", { name: "Remove the Harness filter" }));
  expect(await screen.findByRole("button", { name: "Measure: Duration" })).toBeDefined();
});

test("a Grok Build CLI call keeps the model panels", RENDER_TIMEOUT, async () => {
  const dimensions = { harness: "grok-build", model: "grok-test" };
  serveLatency({
    "latency.coverage": [{ dimensions, values: { call_count: 1, timed_count: 1, ttft_count: 0 } }],
    "latency.request_ms": [{ dimensions, values: { p50: 500, p95: 500, p99: 500 } }],
  });
  renderLatencyPage("/latency?harness=grok-build");
  const table = await screen.findByRole("table", { name: "Models" });
  expect(await within(table).findByRole("row", { name: /grok-test/u })).toBeDefined();
  expect(screen.queryByText(/For SDK runs/u)).toBeNull();
});

test(
  "a compared period with Grok Build CLI calls keeps the Calls figure",
  RENDER_TIMEOUT,
  async () => {
    pinClock();
    serveLatency(
      {},
      {
        "latency.coverage": [
          {
            dimensions: { harness: "grok-build" },
            values: { call_count: 12, timed_count: 12, ttft_count: 0 },
          },
        ],
      },
    );
    renderLatencyPage("/latency?harness=grok-build&figure=calls");
    const tab = await screen.findByRole("tab", { name: /^Calls/u });
    expect(tab.getAttribute("aria-selected")).toBe("true");
    expect(screen.queryByText(/For SDK runs/u)).toBeNull();
  },
);

test(
  "a range with no calls names what it lacks in each panel instead of empty charts",
  RENDER_TIMEOUT,
  async () => {
    serveLatency({});
    renderLatencyPage();

    const models = await panel("By model");
    await within(models).findByText(/^No model calls in the last/u);
    // With no calls, the band has nothing to draw and says so in its place.
    await within(await panel("Duration over time")).findByText(/^No model calls in the last/u);
    await within(await panel("Turns")).findByText(/^No finished turns in the last/u);
    await within(await panel("Failed requests")).findByText(/^No failed requests in the last/u);
    await within(await panel("Retries")).findByText(
      "No call in the last 7 days named its attempt; Codex records none.",
    );
  },
);

test.each([
  { harness: "claude-code", metrics: PARTLY_TIMED },
  { harness: "codex", metrics: {} },
  { harness: "grok-build", metrics: {} },
])(
  "a $harness filter with no finished turns names the empty range",
  RENDER_TIMEOUT,
  async ({ harness, metrics }) => {
    serveLatency(metrics);
    renderLatencyPage(`/latency?harness=${harness}`);
    await within(await panel("Turns")).findByText("No finished turns in the last 7 days");
  },
);

test(
  "Antigravity names missing timing without suggesting OTel or another harness",
  RENDER_TIMEOUT,
  async () => {
    serveLatency({
      "latency.coverage": [
        {
          dimensions: { harness: "antigravity", model: "sample" },
          values: { call_count: 3, timed_count: 0, ttft_count: 0, untimed_share: 1 },
        },
      ],
    });
    renderLatencyPage("/latency?harness=antigravity&measure=ttft");

    const panelBody = await panel("Time to first token over time");
    await within(panelBody).findByText("3 of 3 calls have no time to first token");
    expect(within(panelBody).queryByRole("table")).toBeNull();
    await within(await panel("Turns")).findByText("No turn durations recorded in the last 7 days");
    await within(await panel("Retries")).findByText(
      "No attempt counts recorded in the last 7 days",
    );
  },
);

test(
  "the percentiles name the calls with no duration, and stand aside when none has one",
  RENDER_TIMEOUT,
  async () => {
    serveLatency(PARTLY_TIMED);
    renderLatencyPage();

    const band = await panel("Duration over time");
    await within(band).findByRole("button", {
      name: "310 of 1,310 calls have no duration, as when OTel is off, so the percentiles leave them out.",
    });
    // The Calls figure's info button holds the untimed share.
    fireEvent.click(await screen.findByRole("button", { name: "About Calls" }));
    await screen.findByText(/^23\.7% of calls untimed/u);
    cleanup();

    serveLatency({
      ...PARTLY_TIMED,
      "latency.coverage": [{ dimensions: OPUS, values: { call_count: 1310, timed_count: 0 } }],
      "latency.request_ms": [],
    });
    renderLatencyPage();
    const untimed = await panel("Duration over time");
    await within(untimed).findByText("1,310 of 1,310 calls have no duration, as when OTel is off");
    expect(within(untimed).queryByRole("table")).toBeNull();
  },
);

test(
  "a panel whose read fails names the failure with a retry, and shows its rows once it loads",
  RENDER_TIMEOUT,
  async () => {
    let isDown = true;
    serveLatency({
      ...PARTLY_TIMED,
      "latency.slow_calls": [{ dimensions: OPUS, values: { slow_count: 36, slow_share: 0.036 } }],
    });
    server.use(
      http.get("*/api/v0/metrics/latency.slow_calls", () => (isDown ? problem() : undefined)),
    );
    renderLatencyPage();

    const models = await panel("By model");
    const failure = await within(models).findByRole("alert");
    expect(failure.textContent).toContain("Bad request.");

    isDown = false;
    fireEvent.click(within(failure).getByRole("button", { name: "Retry" }));
    const row = await within(models).findByRole("row", { name: /Opus 5\.5/u });
    expect(row.textContent).toContain("24.5 s");
    expect(row.textContent).toContain("3.6%");
    expect(within(models).queryByRole("alert")).toBeNull();
  },
);

test(
  "a model with no timed call in the compared period shows no change, not a new one",
  RENDER_TIMEOUT,
  async () => {
    serveLatency(PARTLY_TIMED, { ...PARTLY_TIMED, "latency.request_ms": [] });
    renderLatencyPage();

    const models = await panel("By model");
    const table = await within(models).findByRole("table", { name: "Models", busy: false });
    await within(table).findByRole("row", { name: /Opus 5\.5/u });
    await waitFor(() => {
      expect(cellText(table, /Opus 5\.5/u, "Change")).toBe(NO_VALUE);
    });
  },
);

test(
  "a model under a harness scry doesn't know names the harness where its logo would be",
  RENDER_TIMEOUT,
  async () => {
    serveLatency({
      "latency.coverage": [
        {
          dimensions: { harness: "aider", model: "local-model" },
          values: { call_count: 12, timed_count: 0 },
        },
      ],
    });
    renderLatencyPage();

    const models = await panel("By model");
    const row = await within(models).findByRole("row", { name: /local-model/u });
    expect(within(row).getByText("aider").className).toContain("text-muted-foreground");
  },
);

test(
  "the Models and Turns columns hide with the explanations in their headers",
  RENDER_TIMEOUT,
  async () => {
    // happy-dom lays nothing out, so the spread's header reads a 600px column to draw its ticks.
    vi.stubGlobal(
      "ResizeObserver",
      class {
        callback: (entries: unknown[]) => void;
        constructor(callback: (entries: unknown[]) => void) {
          this.callback = callback;
        }
        observe() {
          this.callback([{ contentRect: { width: 600 } }]);
        }
        unobserve() {}
        disconnect() {}
      },
    );
    serveLatency({
      ...PARTLY_TIMED,
      "latency.turn_ms": [{ dimensions: { harness: "codex" }, values: { p50: 9000, p95: 30_000 } }],
    });
    renderLatencyPage();

    const models = await panel("By model");
    const slowCalls = await within(models).findByRole("columnheader", { name: /Slow calls/u });
    expect(slowCalls.className).toContain(NARROW_HIDDEN);
    expect(within(slowCalls).getByRole("button", { name: "About slow calls" })).toBeDefined();
    // The spread's scale runs from the tick under the p50 of 4 s to the one over the p95 of 24.5 s.
    const spread = within(models).getByRole("columnheader", { name: "Spread, p50 to p95" });
    expect(spread.className).toContain(PHONE_HIDDEN);
    await waitFor(() => {
      expect(spread.textContent).toBe("Spread, p50 to p951 s10 s1 m");
    });

    const turns = await panel("Turns");
    const turnTtft = await within(turns).findByRole("columnheader", { name: /TTFT p50 · p95/u });
    expect(turnTtft.className).toContain(PHONE_HIDDEN);
    expect(
      within(turnTtft).getByRole("button", { name: "About time to first token" }),
    ).toBeDefined();
  },
);

test(
  "below lg the measure and the harness filter lead the page; from lg they sit in the header bar",
  RENDER_TIMEOUT,
  async () => {
    serveLatency(PARTLY_TIMED);
    renderLatencyPage();
    const wideMeasure = await screen.findByRole("button", { name: "Measure: Duration" });
    expect(screen.getByRole("main").contains(wideMeasure)).toBe(false);
    cleanup();

    const matchMedia = globalThis.matchMedia.bind(globalThis);
    vi.stubGlobal("matchMedia", (query: string) =>
      matchMedia(query === "(width < 64rem)" ? "all" : query),
    );
    renderLatencyPage();
    const narrowMeasure = await screen.findByRole("button", { name: "Measure: Duration" });
    expect(screen.getByRole("main").contains(narrowMeasure)).toBe(true);
    expect(
      within(screen.getByRole("main")).getByRole("button", { name: "Add filter" }),
    ).toBeDefined();
  },
);

test(
  "model timings stay visible while a comparison loads, fails and retries",
  RENDER_TIMEOUT,
  async () => {
    serveLatency(
      { ...PARTLY_TIMED, "latency.ttft_ms": [{ dimensions: OPUS, values: { p95: 1500 } }] },
      { ...PARTLY_TIMED, "latency.ttft_ms": [{ dimensions: OPUS, values: { p95: 3000 } }] },
    );
    // Hold the comparison until the current p95 renders, then fail it. Retry gets the fixture.
    let release = () => {};
    let isDown = true;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get("*/api/v0/metrics/latency.ttft_ms", async ({ request }) => {
        const search = new URL(request.url).searchParams;
        if (!isDown || !isPreviousPeriod(search) || !search.getAll("group_by").includes("model")) {
          return undefined;
        }
        await held;
        return problem();
      }),
    );
    renderLatencyPage();

    const models = await panel("By model");
    const table = await within(models).findByRole("table", { name: "Models", busy: false });
    await within(table).findByRole("row", { name: /Opus 5\.5/u });
    expect(cellText(table, /Opus 5\.5/u, "p95")).toBe("24.5 s");

    fireEvent.click(screen.getByRole("button", { name: "Measure: Duration" }));
    fireEvent.click(await screen.findByRole("menuitemradio", { name: "Time to first token" }));
    try {
      await waitFor(() => {
        expect(cellText(table, /Opus 5\.5/u, "p95")).toBe("1.50 s");
        expect(cellText(table, /Opus 5\.5/u, "Change")).toBe("");
      });
    } finally {
      release();
    }

    const warning = await within(models).findByRole("button", {
      name: /Couldn’t load the p95 change/u,
    });
    expect(cellText(table, /Opus 5\.5/u, "p95")).toBe("1.50 s");
    isDown = false;
    fireEvent.click(warning);
    fireEvent.click(await screen.findByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(cellText(table, /Opus 5\.5/u, "Change")).toContain("down 50.0%");
    });
  },
);

test("model percentiles and change follow time to first token", RENDER_TIMEOUT, async () => {
  serveLatency(
    {
      ...PARTLY_TIMED,
      "latency.ttft_ms": [{ dimensions: OPUS, values: { p50: 1200, p95: 1500, p99: 1800 } }],
    },
    { ...PARTLY_TIMED, "latency.ttft_ms": [{ dimensions: OPUS, values: { p95: 3000 } }] },
  );
  renderLatencyPage("/latency?measure=ttft");

  const models = await panel("By model");
  const table = await within(models).findByRole("table", { name: "Models", busy: false });
  await within(table).findByRole("row", { name: /Opus 5\.5/u });
  expect(cellText(table, /Opus 5\.5/u, "p50")).toBe("1.20 s");
  expect(cellText(table, /Opus 5\.5/u, "p95")).toBe("1.50 s");
  expect(cellText(table, /Opus 5\.5/u, "p99")).toBe("1.80 s");
  await waitFor(() => {
    expect(cellText(table, /Opus 5\.5/u, "Change")).toContain("down 50.0%");
  });
  expect(cellText(table, /Opus 5\.5/u, "Duration p95")).toBe("24.5 s");
});

test(
  "a failed baseline refresh marks the model change until retry succeeds",
  RENDER_TIMEOUT,
  async () => {
    serveLatency(PARTLY_TIMED, {
      ...PARTLY_TIMED,
      "latency.request_ms": [{ dimensions: OPUS, values: { p95: 49_000 } }],
    });
    const router = latencyRouter();
    render(<RouterProvider router={router} />, { container: document });
    const models = await panel("By model");
    const table = await within(models).findByRole("table", { name: "Models", busy: false });
    await waitFor(() => {
      expect(cellText(table, /Opus 5\.5/u, "Change")).toContain("down 50.0%");
    });

    // The new reading succeeds. Only the model comparison fails to refresh.
    serveLatency({
      ...PARTLY_TIMED,
      "latency.request_ms": [{ dimensions: OPUS, values: { p95: 12_250 } }],
    });
    server.use(
      http.get("*/api/v0/metrics/latency.request_ms", ({ request }) => {
        const search = new URL(request.url).searchParams;
        return isPreviousPeriod(search) && search.getAll("group_by").includes("model")
          ? problem()
          : undefined;
      }),
    );
    await act(() => router.options.context.queryClient.invalidateQueries());
    await waitFor(() => {
      expect(cellText(table, /Opus 5\.5/u, "p95")).toBe("12.3 s");
      expect(cellText(table, /Opus 5\.5/u, "Change")).toContain("down 75.0%");
    });
    const warning = within(table).getByRole("button", { name: /p95 change.*baseline from/u });

    serveLatency(PARTLY_TIMED);
    fireEvent.click(warning);
    const tip = await screen.findByRole("dialog", { name: /p95 change/u });
    fireEvent.click(within(tip).getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(cellText(table, /Opus 5\.5/u, "Change")).toContain("down 50.0%");
      expect(table.contains(warning)).toBe(false);
    });
  },
);

test(
  "a range change keeps the last model comparison only while both readings still match",
  RENDER_TIMEOUT,
  async () => {
    pinClock();
    serveLatency(PARTLY_TIMED, {
      ...PARTLY_TIMED,
      "latency.request_ms": [{ dimensions: OPUS, values: { p95: 49_000 } }],
    });
    renderLatencyPage();
    const models = await panel("By model");
    const table = await within(models).findByRole("table", { name: "Models", busy: false });
    await waitFor(() => {
      expect(cellText(table, /Opus 5\.5/u, "Change")).toContain("down 50.0%");
    });

    // Let the new count arrive first, then the new p95 while its baseline is still pending.
    serveLatency({
      ...PARTLY_TIMED,
      "latency.coverage": [{ dimensions: OPUS, values: { call_count: 12, timed_count: 12 } }],
      "latency.request_ms": [{ dimensions: OPUS, values: { p95: 3000 } }],
    });
    let release = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get("*/api/v0/metrics/latency.request_ms", async ({ request }) => {
        const search = new URL(request.url).searchParams;
        if (search.getAll("group_by").includes("model")) {
          if (Date.parse(search.get("to") ?? "") === CLOCK_MS) await held;
          else await delay("infinite");
        }
        return undefined;
      }),
    );
    await pickRange("6h");
    try {
      await within(table).findByText("12");
      expect(cellText(table, /Opus 5\.5/u, "p95")).toBe("24.5 s");
      expect(cellText(table, /Opus 5\.5/u, "Change")).toContain("down 50.0%");

      // The current reading is unchanged when only the comparison period switches.
      fireEvent.click(await screen.findByRole("button", { name: /^Time range/u }));
      fireEvent.click(await screen.findByRole("button", { name: /vs previous/u }));
      fireEvent.click(await screen.findByRole("menuitemradio", { name: "Same period last week" }));
      await screen.findByRole("button", { name: /vs last week/u });
      expect(cellText(table, /Opus 5\.5/u, "p95")).toBe("24.5 s");
      expect(cellText(table, /Opus 5\.5/u, "Change")).toBe("");

      fireEvent.click(screen.getByRole("menuitemradio", { name: "Previous period" }));
      await screen.findByRole("button", { name: /vs previous/u });
      expect(cellText(table, /Opus 5\.5/u, "Change")).toContain("down 50.0%");
      fireEvent.click(screen.getByRole("button", { name: /vs previous/u }));
      fireEvent.click(screen.getByRole("button", { name: /^Time range/u }));
    } finally {
      release();
    }
    await waitFor(() => {
      expect(cellText(table, /Opus 5\.5/u, "p95")).toBe("3.00 s");
      expect(cellText(table, /Opus 5\.5/u, "Change")).toBe("");
    });

    // Both are placeholders again, but the 6h reading and the original 7d baseline do not pair.
    serveLatency(PARTLY_TIMED);
    server.use(
      http.get("*/api/v0/metrics/latency.request_ms", async ({ request }) => {
        if (new URL(request.url).searchParams.getAll("group_by").includes("model")) {
          await delay("infinite");
        }
        return undefined;
      }),
    );
    await pickRange("24h");
    await within(table).findByText("1,310");
    expect(cellText(table, /Opus 5\.5/u, "p95")).toBe("3.00 s");
    expect(cellText(table, /Opus 5\.5/u, "Change")).toBe("");
  },
);

test(
  "a new baseline never compares against the last range's model timing",
  RENDER_TIMEOUT,
  async () => {
    pinClock();
    serveLatency({
      ...PARTLY_TIMED,
      "latency.ttft_ms": [{ dimensions: OPUS, values: { p95: 6000 } }],
    });
    renderLatencyPage("/latency?measure=ttft");
    const models = await panel("By model");
    const table = await within(models).findByRole("table", { name: "Models", busy: false });
    await within(table).findByRole("row", { name: /Opus 5\.5/u });
    expect(cellText(table, /Opus 5\.5/u, "p95")).toBe("6.00 s");

    serveLatency({
      ...PARTLY_TIMED,
      "latency.coverage": [{ dimensions: OPUS, values: { call_count: 12, timed_count: 12 } }],
      "latency.ttft_ms": [{ dimensions: OPUS, values: { p95: 3000 } }],
    });
    server.use(
      http.get("*/api/v0/metrics/latency.ttft_ms", async ({ request }) => {
        const search = new URL(request.url).searchParams;
        if (
          search.getAll("group_by").includes("model") &&
          Date.parse(search.get("to") ?? "") === CLOCK_MS
        ) {
          await delay("infinite");
        }
        return undefined;
      }),
    );
    await pickRange("6h");
    await within(table).findByText("12");
    await waitFor(() => {
      expect(cellText(table, /Opus 5\.5/u, "Change")).toBe(NO_VALUE);
    });
  },
);

test("the loader and the page read the measure the URL names", RENDER_TIMEOUT, async () => {
  // The range has durations and no time to first token, so the two measures draw apart.
  serveLatency(PARTLY_TIMED);
  const bucketedMetrics: string[] = [];
  server.use(
    http.get("*/api/v0/metrics/:metricId", ({ request }) => {
      const url = new URL(request.url);
      if (url.searchParams.has("bucket")) {
        bucketedMetrics.push(url.pathname.split("/").at(-1) ?? "");
      }
      return undefined;
    }),
  );
  const router = latencyRouter("/latency?measure=ttft");

  // Before the page renders, only the loader has read; of its bucketed reads, the measure's figure
  // and band are the ones that follow the measure.
  await router.load();
  await waitFor(() => {
    expect(bucketedMetrics).toContain("latency.ttft_ms");
  });
  expect(bucketedMetrics).not.toContain("latency.request_ms");

  render(<RouterProvider router={router} />, { container: document });
  await screen.findByRole("button", { name: "Measure: Time to first token" });
  const band = await panel("Time to first token over time");
  await within(band).findByText("No calls with a time to first token in the last 7 days");
  expect(within(band).queryByText("24.5 s")).toBeNull();
  const models = await panel("By model");
  const table = await within(models).findByRole("table", { name: "Models", busy: false });
  await within(table).findByRole("row", { name: /Opus 5\.5/u });
  expect(cellText(table, /Opus 5\.5/u, "p95")).toBe(NO_VALUE);
  expect(cellText(table, /Opus 5\.5/u, "Duration p95")).toBe("24.5 s");
});

test(
  "the URL holds the picked figure and percentile view, and a reload restores them",
  RENDER_TIMEOUT,
  async () => {
    serveLatency(PARTLY_TIMED);
    const router = latencyRouter();
    render(<RouterProvider router={router} />, { container: document });

    fireEvent.click(await screen.findByRole("tab", { name: /^Calls/u }));
    fireEvent.click(await screen.findByRole("button", { name: "By harness" }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ figure: "calls", view: "harness" });
    });
    // The picks replace the entry, so Back leaves the page rather than undoing a pick.
    expect(router.history.length).toBe(1);
    cleanup();

    const reloaded = latencyRouter("/latency?figure=calls&view=harness");
    render(<RouterProvider router={reloaded} />, { container: document });
    expect(
      (await screen.findByRole("tab", { name: /^Calls/u })).getAttribute("aria-selected"),
    ).toBe("true");
    await screen.findByRole("heading", { name: "Calls over time" });
  },
);

test(
  "the hero names a failed first load of its chart as what it couldn't load",
  RENDER_TIMEOUT,
  async () => {
    serveLatency(PARTLY_TIMED);
    server.use(
      http.get("*/api/v0/metrics/latency.request_ms", ({ request }) =>
        new URL(request.url).searchParams.has("bucket") ? problem() : undefined,
      ),
    );
    renderLatencyPage();

    const hero = await screen.findByRole("tabpanel");
    expect((await within(hero).findByRole("alert")).textContent).toContain("Bad request.");
  },
);

test(
  "a compared chart that fails to load is named as the figure's gap, with a retry",
  RENDER_TIMEOUT,
  async () => {
    let isDown = true;
    serveLatency(PARTLY_TIMED);
    server.use(
      http.get("*/api/v0/metrics/latency.request_ms", ({ request }) => {
        const search = new URL(request.url).searchParams;
        return isDown && search.has("bucket") && isPreviousPeriod(search) ? problem() : undefined;
      }),
    );
    renderLatencyPage();

    const gap = /^The compared period's chart couldn't load \(Bad request\.\)/u;
    // One warning only: `findByRole` throws on a second.
    const warning = await screen.findByRole("button", { name: gap });

    isDown = false;
    fireEvent.click(warning);
    fireEvent.click(await screen.findByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: gap })).toBeNull();
    });
  },
);

test(
  "the retries table lists only the harnesses whose calls name their attempts",
  RENDER_TIMEOUT,
  async () => {
    serveLatency({
      ...PARTLY_TIMED,
      "latency.attempts_per_call": [
        {
          dimensions: { harness: "claude-code" },
          values: { attempts_per_call: 1.08, failed_attempt_count: 412 },
        },
        { dimensions: { harness: "codex" }, values: { failed_attempt_count: 0 } },
      ],
    });
    renderLatencyPage();

    const retries = await panel("Retries");
    const claude = await within(retries).findByRole("row", { name: /Claude Code/u });
    expect(claude.textContent).toContain("1.08");
    expect(claude.textContent).toContain("412");
    expect(within(retries).queryByRole("row", { name: /Codex/u })).toBeNull();
  },
);

test(
  "failed requests draw as bars with a key line, whatever the reader's legend style",
  RENDER_TIMEOUT,
  async () => {
    setAppearance({ chartStyle: { ...CHART_STYLE_PRESETS.default, legend: "table" } });
    serveLatency({
      ...PARTLY_TIMED,
      "latency.errors": [
        { dimensions: { harness: "claude-code", class: "overloaded" }, values: { error_count: 4 } },
        { dimensions: { harness: "codex", class: "overloaded" }, values: { error_count: 2 } },
      ],
    });
    renderLatencyPage();

    const label = "Failed requests by harness";
    const figure = await screen.findByRole("figure", { name: label });
    await waitFor(() => {
      expect(drawnOptions.has(label)).toBe(true);
    });
    const series = [drawnOptions.get(label)?.series ?? []].flat();
    expect(series.map((bars) => bars.type)).toEqual(["bar", "bar"]);
    // The chart's frame holds its plot, then its legend.
    const chart = figure.parentElement?.parentElement;
    if (chart === null || chart === undefined) throw new Error("cannot find the chart's frame");
    expect(within(chart).queryByRole("table")).toBeNull();
    expect(within(chart).getAllByRole("listitem")).toHaveLength(2);
  },
);

const CLOCK_MS = Date.UTC(2026, 10, 16, 12, 0);

/** Pins the clock at `CLOCK_MS`, so each read's `from` and `to` is exact. */
function pinClock() {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(CLOCK_MS);
}

/** A read of the page, as `metric from to bucket zone group_by`, with times as seconds from the pinned clock. */
interface Read {
  readonly line: string;
  readonly metric: string;
  readonly window: string;
  readonly search: URLSearchParams;
}

/** Every metric read the app makes after this call, in order. */
function logReads(): Read[] {
  const log: Read[] = [];
  const secondsFromClock = (instant: string | null) =>
    String((Date.parse(instant ?? "") - CLOCK_MS) / 1000);
  server.use(
    http.get("*/api/v0/metrics/:metricId", ({ request, params }) => {
      const search = new URL(request.url).searchParams;
      const metric = String(params["metricId"]);
      const window = `${secondsFromClock(search.get("from"))}s..${secondsFromClock(search.get("to"))}s`;
      const rest = [
        search.get("bucket"),
        search.get("time_zone"),
        search.getAll("group_by").join("+"),
        search.getAll("filter").join("+"),
      ];
      log.push({ metric, window, search, line: [metric, window, ...rest].join(" ") });
      return undefined;
    }),
  );
  return log;
}

/** The windows `log` read, without repeats. */
function windowsRead(log: readonly Read[]): string[] {
  return [...new Set(log.map((read) => read.window))].toSorted();
}

function duplicates(log: readonly Read[]): string[] {
  return log.map((read) => read.line).filter((line, at, lines) => lines.indexOf(line) !== at);
}

/** Resolves once the page has read nothing new for a moment, which no event marks. */
async function settle(log: readonly Read[]) {
  let seen = -1;
  while (seen !== log.length) {
    seen = log.length;
    // test-wait: measure a quiet interval without another read.
    // oxlint-disable-next-line no-await-in-loop -- each wait ends before the next read count is checked
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
}

async function pickRange(preset: string) {
  fireEvent.click(await screen.findByRole("button", { name: /^Time range/u }));
  fireEvent.click(await screen.findByRole("button", { name: preset }));
}

test(
  "the duration comparison draws one line and reads only a whole-period change per harness",
  RENDER_TIMEOUT,
  async () => {
    pinClock();
    serveLatency(PARTLY_TIMED);
    const log = logReads();
    renderLatencyPage();
    const table = await screen.findByRole("table", { name: "Duration by harness" });
    await within(table).findByRole("columnheader", { name: /p95 change/u });
    await settle(log);

    const previous = log.filter(
      (read) => read.metric === "latency.request_ms" && isPreviousPeriod(read.search),
    );
    const lines = previous.filter(({ search }) => search.has("bucket"));
    expect(lines.map(({ search }) => search.get("group_by"))).toEqual([""]);
    const harnesses = previous.filter(({ search }) => search.get("group_by") === "harness");
    expect(harnesses).toHaveLength(1);
    expect(harnesses[0]?.search.has("bucket")).toBe(false);
  },
);

test(
  "a range change reads each figure once over the new range, and the compare over its own window",
  RENDER_TIMEOUT,
  async () => {
    pinClock();
    serveLatency(PARTLY_TIMED);
    const log = logReads();
    renderLatencyPage("/latency?range=24h");
    await settle(log);
    log.length = 0;

    await pickRange("6h");
    await screen.findByRole("button", { name: /Last 6 hours/u });
    await settle(log);

    expect(duplicates(log)).toEqual([]);
    // The range is the last 6 hours; the previous period is the 6 hours before it.
    expect(windowsRead(log)).toEqual(["-21600s..0s", "-43200s..-21600s"]);
  },
);

test(
  "going back to a range read before shows it from the cache until it goes stale",
  RENDER_TIMEOUT,
  async () => {
    pinClock();
    serveLatency(PARTLY_TIMED);
    const log = logReads();
    const router = latencyRouter("/latency?range=24h");
    render(<RouterProvider router={router} />, { container: document });
    await settle(log);
    await pickRange("6h");
    await screen.findByRole("button", { name: /Last 6 hours/u });
    await settle(log);
    log.length = 0;

    // Both ranges are fresh: going back and forward again reads nothing.
    act(() => {
      router.history.back();
    });
    await screen.findByRole("button", { name: /Last 24 hours/u });
    await within(await panel("By model")).findByRole("row", { name: /Opus 5\.5/u });
    act(() => {
      router.history.forward();
    });
    await screen.findByRole("button", { name: /Last 6 hours/u });
    await settle(log);
    expect(router.state.location.search).toMatchObject({ range: "6h" });
    expect(log.map((read) => read.line)).toEqual([]);

    // Past the 30 seconds a read counts as fresh, going back reads each figure once, up to the new now.
    vi.setSystemTime(CLOCK_MS + 31_000);
    act(() => {
      router.history.back();
    });
    await screen.findByRole("button", { name: /Last 24 hours/u });
    await settle(log);
    expect(duplicates(log)).toEqual([]);
    expect(windowsRead(log)).toEqual(["-172769s..-86369s", "-86369s..31s"]);
  },
);

test(
  "a window's query keys hold no instant, so a revisit finds the keys it read",
  RENDER_TIMEOUT,
  async () => {
    pinClock();
    serveLatency(PARTLY_TIMED);
    const log = logReads();
    const router = latencyRouter("/latency?range=24h");
    render(<RouterProvider router={router} />, { container: document });
    await settle(log);

    const { queryClient } = router.options.context;
    const keys = queryClient
      .getQueryCache()
      .getAll()
      .map((query) => JSON.stringify(query.queryKey));
    expect(keys.length).toBeGreaterThan(20);
    expect(keys.filter((key) => /\d{4}-\d{2}-\d{2}T/u.test(key))).toEqual([]);
  },
);

test(
  "a comparison change reads the compared figures over their own window, and none for no comparison",
  RENDER_TIMEOUT,
  async () => {
    pinClock();
    serveLatency(PARTLY_TIMED);
    const log = logReads();
    const router = latencyRouter("/latency?range=6h");
    render(<RouterProvider router={router} />, { container: document });
    await settle(log);
    log.length = 0;

    fireEvent.click(await screen.findByRole("button", { name: /^Time range/u }));
    fireEvent.click(await screen.findByRole("button", { name: /vs previous/u }));
    fireEvent.click(await screen.findByRole("menuitemradio", { name: "Same period last week" }));
    await screen.findByRole("button", { name: /vs last week/u });
    await settle(log);

    expect(duplicates(log)).toEqual([]);
    // Only the same 6 hours a week back: the range's figures stay cached under their own keys.
    expect(windowsRead(log)).toEqual(["-626400s..-604800s"]);
  },
);

test("choosing no comparison reads nothing over a compared window", RENDER_TIMEOUT, async () => {
  pinClock();
  serveLatency(PARTLY_TIMED);
  const log = logReads();
  const router = latencyRouter("/latency?range=6h&compare=week");
  render(<RouterProvider router={router} />, { container: document });
  await settle(log);
  log.length = 0;

  fireEvent.click(await screen.findByRole("button", { name: /^Time range/u }));
  fireEvent.click(await screen.findByRole("button", { name: /vs last week/u }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "No comparison" }));
  await waitFor(() => {
    expect(router.state.location.search).toMatchObject({ compare: "off" });
  });
  await settle(log);

  // The range's figures are cached under keys that name no comparison.
  expect(log).toEqual([]);
});

test(
  "picking a time zone reads the bucketed figures once in that zone and writes it to the URL",
  RENDER_TIMEOUT,
  async () => {
    pinClock();
    serveLatency(PARTLY_TIMED);
    server.use(getListMetricsMockHandler({ metrics: [], time_zones: ["UTC", "Europe/Berlin"] }));
    const log = logReads();
    const router = latencyRouter("/latency?range=6h");
    render(<RouterProvider router={router} />, { container: document });
    await settle(log);
    log.length = 0;

    fireEvent.click(await screen.findByRole("button", { name: /^Time range/u }));
    fireEvent.click(await screen.findByRole("button", { name: "Europe/Berlin" }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ zone: "Europe/Berlin" });
    });
    await settle(log);

    expect(duplicates(log)).toEqual([]);
    expect(log.length).toBeGreaterThan(0);
    expect(log.map((read) => read.line).filter((line) => line.includes(" UTC "))).toEqual([]);
    expect(log.filter((read) => read.line.includes(" Europe/Berlin ")).length).toBeGreaterThan(0);
  },
);

test(
  "a typed custom range reads each figure once over its two ends, and the compare the 6 hours before",
  RENDER_TIMEOUT,
  async () => {
    pinClock();
    serveLatency(PARTLY_TIMED);
    const log = logReads();
    const router = latencyRouter("/latency?range=24h");
    render(<RouterProvider router={router} />, { container: document });
    await settle(log);
    log.length = 0;

    fireEvent.click(await screen.findByRole("button", { name: /^Time range/u }));
    fireEvent.change(await screen.findByLabelText("Custom range"), {
      target: { value: "2026-11-10T00:00Z/2026-11-10T06:00Z" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({
        range: "2026-11-10T00:00:00Z/2026-11-10T06:00:00Z",
      });
    });
    await settle(log);

    expect(duplicates(log)).toEqual([]);
    expect(windowsRead(log)).toEqual(["-561600s..-540000s", "-583200s..-561600s"]);
  },
);

test(
  "the hero marks the picked harness's changes, and says when they couldn't load",
  RENDER_TIMEOUT,
  async () => {
    serveLatency(PARTLY_TIMED);
    server.use(
      getChangeMarkersMockHandler(({ request }) => {
        // Only a read filtered to the picked harness answers its marker.
        const isPicked = new URL(request.url).searchParams.get("harness") === "codex";
        return {
          markers: !isPicked
            ? []
            : [
                {
                  at: new Date().toISOString(),
                  harness: "codex",
                  change: { kind: "harness_version", version: "0.172.0", previous: "0.171.0" },
                  hosts: [],
                },
              ],
          is_truncated: false,
        };
      }),
    );
    renderLatencyPage("/latency?harness=codex");

    const label = "Duration p50 by harness";
    await waitFor(() => {
      expect(JSON.stringify(drawnOptions.get(label)?.series)).toContain("Codex 0.172.0");
    });

    cleanup();
    server.use(http.get("*/api/v0/changes", () => problem()));
    renderLatencyPage("/latency?range=24h");
    expect(
      await screen.findByRole("button", { name: /change markers couldn't load/u }),
    ).toBeDefined();
  },
);

test("the hero says when the range held more changes than it marks", RENDER_TIMEOUT, async () => {
  serveLatency(PARTLY_TIMED);
  server.use(
    getChangeMarkersMockHandler({
      markers: [
        {
          at: new Date().toISOString(),
          harness: "codex",
          change: { kind: "model", model: "gpt-6.1-sol" },
          hosts: [],
        },
      ],
      is_truncated: true,
    }),
  );
  renderLatencyPage();

  expect(await screen.findByRole("button", { name: /so it marks the latest 1\./u })).toBeDefined();
});
