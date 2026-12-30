import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import { getListMonitorsUrl } from "@scry/api/endpoints/monitors/monitors";
import {
  getListAlertsMockHandler,
  getListMonitorsMockHandler,
} from "@scry/api/endpoints/monitors/monitors.msw";
import {
  getLagMockHandler,
  getReplaysMockHandler,
} from "@scry/api/endpoints/pipeline/pipeline.msw";
import type { MetricResponse, Monitor } from "@scry/api/model";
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
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import type { ChartOption } from "#/components/charts/options";
import { getRouter } from "#/router";

// happy-dom has no canvas, so the chart engine mounts charts that draw nothing, and keeps each
// option a chart is handed.
const drawnOptions: ChartOption[] = [];
vi.mock(import("#/components/charts/echarts-engine"));
vi.mocked(mountChart).mockReturnValue({
  setOption: (option) => {
    drawnOptions.push(option);
  },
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
afterEach(() => {
  cleanup();
  server.resetHandlers();
  drawnOptions.length = 0;
});
afterAll(() => {
  server.close();
});

const MIB = 1024 ** 2;
const GIB = 1024 ** 3;
const BUCKET_MS = 4 * 3_600_000;

/**
 * One series of a metric's answer: its dimension values by name, and its values by name at each
 * point, the chart buckets of a bucketed read or the one point of a total.
 */
interface SyntheticSeries {
  readonly dimensions: Readonly<Record<string, string>>;
  readonly points: ReadonlyArray<Readonly<Record<string, number | null>>>;
}

/** Each metric's answer, by metric; a metric left out answers no series. */
type SyntheticMetrics = Readonly<Record<string, readonly SyntheticSeries[]>>;

/** The values each metric the page reads computes, by metric. */
const VALUE_NAMES: Readonly<Record<string, readonly string[]>> = {
  "pipeline.record_outcomes": ["records"],
  "pipeline.orphan_forks": ["sessions"],
  "pipeline.calls_without_otel_facet": ["calls"],
  "pipeline.unlinked_rows": ["rows"],
  "pipeline.part_cpu": ["cores"],
  "pipeline.part_memory": ["bytes", "limit_bytes"],
  "pipeline.part_unread": ["reports"],
  "pipeline.store_disk": ["bytes"],
  "pipeline.clickhouse_parts": ["parts", "merges"],
  "pipeline.postgres_pool": ["connections", "max"],
  "pipeline.collector_export_failures": ["records"],
  "pipeline.collector_queue_size": ["batches"],
  "pipeline.loop_failures": ["passes"],
  "pipeline.agent_refusals": ["records"],
  "pipeline.clickhouse_memory_share": ["share"],
  "pipeline.clickhouse_patch_share": ["share"],
  "pipeline.data_disk_free_bytes": ["free_bytes"],
  "pipeline.ingest_lag": ["p50_ms", "p95_ms", "records"],
};

/** A part's readings over two buckets, the second the latest. */
function part(name: string, ...points: ReadonlyArray<Record<string, number | null>>) {
  return { dimensions: { part: name }, points };
}

/** One reading of a metric grouped by nothing, its latest. */
function reading(values: Record<string, number>): readonly SyntheticSeries[] {
  return [{ dimensions: {}, points: [values] }];
}

/** A range where every part reads and nothing needs a look. */
const HEALTHY: SyntheticMetrics = {
  "pipeline.record_outcomes": [
    {
      dimensions: {
        harness: "claude-code",
        stream: "claude-code.transcript",
        harness_version: "2.1.318",
        record_kind: "assistant",
        outcome: "mapped",
      },
      points: [{ records: 100 }],
    },
  ],
  "pipeline.part_cpu": [
    part("scry", { cores: 0.05 }, { cores: 0.064 }),
    part("collector", { cores: 0.02 }, { cores: 0.031 }),
    part("clickhouse", { cores: 0.3 }, { cores: 0.203 }),
    part("postgres", { cores: 0.01 }, { cores: 0.008 }),
  ],
  "pipeline.part_memory": [
    part("scry", { bytes: 180 * MIB, limit_bytes: null }, { bytes: 186 * MIB, limit_bytes: null }),
    part(
      "collector",
      { bytes: 400 * MIB, limit_bytes: 512 * MIB },
      { bytes: 412 * MIB, limit_bytes: 512 * MIB },
    ),
    part(
      "clickhouse",
      { bytes: 1.4 * GIB, limit_bytes: 4 * GIB },
      { bytes: 1.5 * GIB, limit_bytes: 4 * GIB },
    ),
    part(
      "postgres",
      { bytes: 140 * MIB, limit_bytes: GIB },
      { bytes: 142 * MIB, limit_bytes: GIB },
    ),
  ],
  "pipeline.store_disk": [
    {
      dimensions: { store: "clickhouse", layer: "raw" },
      points: [{ bytes: 10 * GIB }, { bytes: 11 * GIB }],
    },
    {
      dimensions: { store: "clickhouse", layer: "core" },
      points: [{ bytes: 4 * GIB }, { bytes: 4 * GIB }],
    },
    {
      dimensions: { store: "clickhouse", layer: "content" },
      points: [{ bytes: 2 * GIB }, { bytes: 2.5 * GIB }],
    },
    { dimensions: { store: "postgres" }, points: [{ bytes: 0.5 * GIB }, { bytes: 0.5 * GIB }] },
  ],
  "pipeline.clickhouse_parts": reading({ parts: 412, merges: 2 }),
  "pipeline.postgres_pool": reading({ connections: 14, max: 32 }),
  "pipeline.collector_export_failures": reading({ records: 10 }),
  "pipeline.collector_queue_size": reading({ batches: 12 }),
  "pipeline.ingest_lag": [
    {
      dimensions: {},
      points: [
        { p50_ms: 1300, p95_ms: 33_000, records: 900 },
        { p50_ms: 1200, p95_ms: 4800, records: 1000 },
      ],
    },
  ],
  "pipeline.loop_failures": [
    { dimensions: { loop: "claude-code.otel v3 raw_otel_logs live" }, points: [{ passes: 0 }] },
    { dimensions: { loop: "codex.rollout v2 raw_rollouts live" }, points: [{ passes: 3 }] },
    { dimensions: { loop: "links v1 settle" }, points: [{ passes: 2 }, { passes: null }] },
  ],
  "pipeline.clickhouse_memory_share": reading({ share: 0.41 }),
  "pipeline.clickhouse_patch_share": reading({ share: 0.02 }),
  "pipeline.data_disk_free_bytes": reading({ free_bytes: 38 * GIB }),
};

/**
 * A built-in monitor over `metricId`, critical once a reading reaches `critical` from `comparison`'s
 * side, and warning first at `warning` when given.
 */
function builtinMonitor({
  id,
  name,
  metricId,
  comparison,
  critical,
  warning,
}: {
  id: string;
  name: string;
  metricId: string;
  comparison: "at_least" | "at_most";
  critical: number;
  warning?: number;
}): Monitor {
  return {
    id,
    name,
    category: "resource",
    description: "",
    condition: {
      kind: "threshold",
      comparison,
      min_count: 0,
      thresholds: {
        critical: { value: critical, resolve_at: null },
        warning: warning === undefined ? null : { value: warning, resolve_at: null },
      },
    },
    delay_seconds: 60,
    disabled_until: null,
    every_seconds: 60,
    group_by: [],
    is_enabled: true,
    is_per_group: true,
    on_no_data: "keep",
    origin: { kind: "builtin", scope: "install", is_edited: false },
    query: { source: "metric", metric_id: metricId, filters: [], value_name: null },
    range_seconds: 300,
    setting_key: null,
    trigger_after_runs: 1,
    trigger_from_runs: 1,
  };
}

/** The monitors over scry's own readings, at the thresholds scry seeds them with. */
const SEEDED_MONITORS: readonly Monitor[] = [
  builtinMonitor({
    id: "00000000-0000-4000-8000-000000000001",
    name: "Collector queue filling",
    metricId: "pipeline.collector_queue_size",
    comparison: "at_least",
    critical: 800,
  }),
  builtinMonitor({
    id: "00000000-0000-4000-8000-00000000000f",
    name: "ClickHouse memory near its cap",
    metricId: "pipeline.clickhouse_memory_share",
    comparison: "at_least",
    critical: 0.9,
  }),
  builtinMonitor({
    id: "00000000-0000-4000-8000-00000000001c",
    name: "ClickHouse patch parts near their cap",
    metricId: "pipeline.clickhouse_patch_share",
    comparison: "at_least",
    critical: 0.9,
    warning: 0.5,
  }),
  builtinMonitor({
    id: "00000000-0000-4000-8000-000000000010",
    name: "Data disk low",
    metricId: "pipeline.data_disk_free_bytes",
    comparison: "at_most",
    critical: 2 * GIB,
  }),
];

/** The seeded monitors, with the one over `metricId` critical at `critical` instead. */
function withCritical(metricId: string, critical: number): Monitor[] {
  return SEEDED_MONITORS.map((monitor) =>
    monitor.query.source === "metric" &&
    monitor.query.metric_id === metricId &&
    monitor.condition.kind === "threshold"
      ? {
          ...monitor,
          condition: {
            ...monitor.condition,
            thresholds: { critical: { value: critical, resolve_at: null }, warning: null },
          },
          origin: { kind: "builtin", scope: "install", is_edited: true },
        }
      : monitor,
  );
}

/**
 * Answers each metric the page reads from `metrics`, the lag, counting since 2020, and the
 * seeded monitors.
 */
function servePipeline(metrics: SyntheticMetrics) {
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getListAlertsMockHandler({ alerts: [] }),
    getListMonitorsMockHandler({ monitors: [...SEEDED_MONITORS] }),
    getReplaysMockHandler({ items: [], next_page_token: null }),
    getLagMockHandler({
      lag_rows: 0,
      normalizer_inputs: [],
      settle_loops: [],
      cursors: [],
      freshness: [],
      freshness_errors: [],
      replays: [],
      counting_start: "2020-01-01T00:00:00Z",
    }),
    getMetricMockHandler(({ params, request }) =>
      metricAnswer(
        params.metricId,
        new URL(request.url).searchParams,
        metrics[params.metricId] ?? [],
      ),
    ),
  );
}

/**
 * The answer to a read of `metricId` with `search` from `series`: each series keeps the dimensions
 * the read groups by, or every dimension when it names no `group_by`.
 */
function metricAnswer(
  metricId: string,
  search: URLSearchParams,
  series: readonly SyntheticSeries[],
): MetricResponse {
  const from = search.get("from") ?? "";
  const isBucketed = search.has("bucket");
  const dimensions = search.has("group_by")
    ? search.getAll("group_by").filter((name) => name !== "")
    : [...new Set(series.flatMap((one) => Object.keys(one.dimensions)))];
  const names = VALUE_NAMES[metricId];
  if (names === undefined) throw new Error(`cannot answer metric ${metricId}`);
  return {
    metric: metricId,
    from,
    to: search.get("to") ?? "",
    bucket: isBucketed ? { count: 4, unit: "hour", time_zone: "UTC" } : null,
    dimensions,
    values: names.map((name) => ({
      name,
      description: "",
      unit: "count",
      is_additive: false,
      empty_bucket: "gap",
    })),
    series: series.map((one) => ({
      dimensions: dimensions.map((name) => one.dimensions[name] ?? null),
      // A total is one point over the range; buckets start 4 hours apart, on the 4-hour
      // boundaries the API cuts at, so reads sent a moment apart share their buckets.
      points: (isBucketed ? one.points : one.points.slice(-1)).map((point, index) => ({
        start: new Date(
          (Math.floor(Date.parse(from) / BUCKET_MS) + index) * BUCKET_MS,
        ).toISOString(),
        samples: 1,
        values: names.map((name) => point[name] ?? null),
      })),
    })),
    next_page_token: null,
  };
}

/** Renders the app at `path`, returning its router. */
function renderAt(path: string): ReturnType<typeof getRouter> {
  const router = getRouter();
  router.update({ ...router.options, history: createMemoryHistory({ initialEntries: [path] }) });
  // The root route renders the whole document, so it mounts on `document` as in the browser.
  render(<RouterProvider router={router} />, { container: document });
  return router;
}

/** The tab bar's link to the tab named `name`, once its state has loaded. */
async function findTab(name: RegExp): Promise<HTMLElement> {
  const bar = await screen.findByRole("navigation", { name: "Pipeline health tabs" });
  return within(bar).findByRole("link", { name });
}

/** The text of the cell under `header` in the table row whose first cell matches `name`. */
function cellText(name: RegExp, header: string): string | null | undefined {
  return cellOf(name, header)?.textContent;
}

/** The cell under `header` in the table row whose first cell matches `name`. */
function cellOf(name: RegExp, header: string): HTMLElement | undefined {
  const at = screen
    .getAllByRole("columnheader")
    .findIndex((column) => column.textContent === header);
  const cells = screen
    .getAllByRole("row")
    .map((tableRow) => within(tableRow).queryAllByRole("cell"))
    .find((rowCells) => name.test(rowCells[0]?.textContent ?? ""));
  return cells?.[at];
}

/** Whether a chart was handed a threshold line labelled `label`. */
function hasDrawnThreshold(label: string): boolean {
  return drawnOptions.some((option) => JSON.stringify(option).includes(`"formatter":"${label}"`));
}

/** The figure tab labelled `label`. */
async function findFigure(label: string): Promise<HTMLElement> {
  const figures = await screen.findByRole("tablist", { name: "scry itself" });
  return within(figures).getByRole("tab", { name: new RegExp(`^${label}`, "u") });
}

test(
  "opens Sources with no tab in the URL when nothing has a problem, and names each tab's state",
  RENDER_TIMEOUT,
  async () => {
    servePipeline(HEALTHY);
    renderAt("/settings/pipeline");

    expect((await findTab(/^Sources 0 of 1 sources$/u)).getAttribute("aria-current")).toBe("page");
    expect((await findTab(/^Records 0 not mapped$/u)).getAttribute("aria-current")).toBeNull();
    expect((await findTab(/^scry itself 38 GiB free$/u)).getAttribute("aria-current")).toBeNull();
    expect(await screen.findByRole("heading", { name: "Sources" })).toBeTruthy();
  },
);

test(
  "opens scry itself with no tab in the URL when only it has a problem",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({ ...HEALTHY, "pipeline.clickhouse_memory_share": reading({ share: 0.93 }) });
    renderAt("/settings/pipeline");

    const self = await findTab(/^scry itself ClickHouse 93\.0%$/u);
    await waitFor(() => {
      expect(self.getAttribute("aria-current")).toBe("page");
    });
    expect(await screen.findByRole("heading", { name: "scry itself" })).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Accounting" })).toBeNull();
  },
);

test(
  "opens scry itself with no tab in the URL when only its data disk is low",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({ ...HEALTHY, "pipeline.data_disk_free_bytes": reading({ free_bytes: GIB }) });
    renderAt("/settings/pipeline");

    const self = await findTab(/^scry itself 1 GiB free$/u);
    await waitFor(() => {
      expect(self.getAttribute("aria-current")).toBe("page");
    });
    expect(await screen.findByRole("heading", { name: "scry itself" })).toBeTruthy();
  },
);

test(
  "shows ClickHouse's memory at the level its monitor fires at, in the tab bar and the parts table",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({ ...HEALTHY, "pipeline.clickhouse_memory_share": reading({ share: 0.93 }) });
    renderAt("/settings/pipeline?tab=self");

    // The seeded monitor is critical from 90%.
    const self = await findTab(/^scry itself ClickHouse 93\.0%$/u);
    expect(self.querySelector(".text-critical")).not.toBeNull();
    await screen.findByRole("heading", { name: "Parts" });
    await waitFor(() => {
      expect(cellText(/^ClickHouse$/u, "Against its cap")).toBe("93.0% of its cap");
    });
    expect(
      cellOf(/^ClickHouse$/u, "Against its cap")?.querySelector(".text-critical"),
    ).not.toBeNull();
  },
);

test(
  "warns in the tab bar once ClickHouse's patch parts reach half their cap",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({ ...HEALTHY, "pipeline.clickhouse_patch_share": reading({ share: 0.55 }) });
    renderAt("/settings/pipeline?tab=self");

    // The seeded monitor warns from 50%, before the settle passes' deletes fail at the cap.
    const self = await findTab(/^scry itself Patch parts 55\.0%$/u);
    expect(self.querySelector("svg")?.getAttribute("class")).toContain("triangle-alert");
  },
);

test(
  "judges ClickHouse's memory by its monitor's threshold as a person set it",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({ ...HEALTHY, "pipeline.clickhouse_memory_share": reading({ share: 0.92 }) });
    server.use(
      getListMonitorsMockHandler({
        monitors: withCritical("pipeline.clickhouse_memory_share", 0.95),
      }),
    );
    const router = renderAt("/settings/pipeline");

    expect(await findTab(/^scry itself 38 GiB free$/u)).toBeTruthy();
    expect((await findTab(/^Sources/u)).getAttribute("aria-current")).toBe("page");
    expect(router.state.location.search).not.toHaveProperty("tab");
    fireEvent.click(await findTab(/^scry itself/u));
    await screen.findByRole("heading", { name: "Parts" });
    await waitFor(() => {
      expect(cellText(/^ClickHouse$/u, "Against its cap")).toBe("92.0% of its cap");
    });
    // Judged once the monitors load: below their threshold the share reads as a healthy status,
    // with its check icon; unjudged it is plain text.
    await waitFor(() => {
      const cap = cellOf(/^ClickHouse$/u, "Against its cap");
      expect(cap?.querySelector("svg")).not.toBeNull();
    });
  },
);

test(
  "judges the data disk by its monitor's threshold as a person set it",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({
      ...HEALTHY,
      "pipeline.data_disk_free_bytes": reading({ free_bytes: 4 * GIB }),
    });
    server.use(
      getListMonitorsMockHandler({
        monitors: withCritical("pipeline.data_disk_free_bytes", 5 * GIB),
      }),
    );
    renderAt("/settings/pipeline");

    const self = await findTab(/^scry itself 4 GiB free$/u);
    expect(self.querySelector(".text-critical")).not.toBeNull();
    await waitFor(() => {
      expect(self.getAttribute("aria-current")).toBe("page");
    });
  },
);

test("draws the collector queue's alert where its monitor fires", RENDER_TIMEOUT, async () => {
  servePipeline(HEALTHY);
  server.use(
    getListMonitorsMockHandler({ monitors: withCritical("pipeline.collector_queue_size", 600) }),
  );
  renderAt("/settings/pipeline?tab=self");

  fireEvent.click(await findFigure("Collector queue"));
  await waitFor(() => {
    expect(hasDrawnThreshold("Alert at 600")).toBe(true);
  });
});

test("figures and draws ingest lag over every stream at once", RENDER_TIMEOUT, async () => {
  servePipeline(HEALTHY);
  // Grouped by nothing, the API answers one series, the worst report of any stream; any other
  // read answers a series per stream and table, whose p95s would add up to 6.8 s.
  const byStream: readonly SyntheticSeries[] = [
    {
      dimensions: { stream: "claude-code.otel", table: "raw_otel_logs" },
      points: [{ p50_ms: 1200, p95_ms: 4800, records: 600 }],
    },
    {
      dimensions: { stream: "codex.otel", table: "raw_otel_traces" },
      points: [{ p50_ms: 900, p95_ms: 2000, records: 400 }],
    },
  ];
  server.use(
    getMetricMockHandler(({ params, request }) => {
      const search = new URL(request.url).searchParams;
      if (params.metricId !== "pipeline.ingest_lag") {
        return metricAnswer(params.metricId, search, HEALTHY[params.metricId] ?? []);
      }
      const groupBy = search.getAll("group_by");
      const isGroupedByNothing = groupBy.length > 0 && groupBy.every((name) => name === "");
      const series = isGroupedByNothing ? (HEALTHY["pipeline.ingest_lag"] ?? []) : byStream;
      return metricAnswer(params.metricId, search, series);
    }),
  );
  renderAt("/settings/pipeline?tab=self");

  const ingestLag = await findFigure("Ingest lag, p95");
  await waitFor(() => {
    expect(ingestLag.textContent).toContain("4.80 s");
  });
  fireEvent.click(ingestLag);
  const lineNames = (option: ChartOption) =>
    (Array.isArray(option.series) ? option.series : []).map((one) => one.name);
  await waitFor(() => {
    expect(drawnOptions.map(lineNames)).toContainEqual(["p50", "p95"]);
  });
});

test("names the range's gap when no report read ingest lag", RENDER_TIMEOUT, async () => {
  servePipeline({ ...HEALTHY, "pipeline.ingest_lag": [] });
  renderAt("/settings/pipeline?tab=self");

  const ingestLag = await findFigure("Ingest lag, p95");
  await waitFor(() => {
    expect(ingestLag.textContent).toContain("No ingest lag readings in the last 7 days");
  });
});

test("keeps the failed read's detail on the selected figure's chart", RENDER_TIMEOUT, async () => {
  servePipeline(HEALTHY);
  server.use(
    http.get("*/api/v0/metrics/pipeline.part_cpu", () =>
      HttpResponse.json(
        { type: "/problems/internal", title: "Internal Server Error", status: 500 },
        { status: 500, headers: { "content-type": "application/problem+json" } },
      ),
    ),
  );
  renderAt("/settings/pipeline?tab=self");

  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("scry couldn't answer this.");
  expect(within(alert).getByRole("button", { name: "Error details" })).toBeTruthy();
});

test(
  "shows scry itself's state as unknown, and no level or alert line, when the monitors don't load",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({ ...HEALTHY, "pipeline.clickhouse_memory_share": reading({ share: 0.93 }) });
    server.use(
      http.get(`*${getListMonitorsUrl()}`, () =>
        HttpResponse.json(
          { type: "about:blank", title: "Internal Server Error", status: 500 },
          { status: 500, headers: { "content-type": "application/problem+json" } },
        ),
      ),
    );
    const router = renderAt("/settings/pipeline");

    expect(await findTab(/^scry itself –$/u)).toBeTruthy();
    expect((await findTab(/^Sources/u)).getAttribute("aria-current")).toBe("page");
    expect(router.state.location.search).not.toHaveProperty("tab");
    fireEvent.click(await findTab(/^scry itself/u));
    await screen.findByRole("heading", { name: "Parts" });
    await waitFor(() => {
      expect(cellText(/^ClickHouse$/u, "Against its cap")).toBe("93.0% of its cap");
    });
    expect(cellOf(/^ClickHouse$/u, "Against its cap")?.querySelector("svg")).toBeNull();

    // The queue's chart is the one whose axis runs to the queue's 1,000 batches.
    fireEvent.click(await findFigure("Collector queue"));
    await waitFor(() => {
      expect(drawnOptions.some((option) => JSON.stringify(option).includes('"max":1000'))).toBe(
        true,
      );
    });
    expect(drawnOptions.some((option) => JSON.stringify(option).includes("Alert at"))).toBe(false);
  },
);

test(
  "keeps the tab it opened with no tab in the URL when a refetch changes the tabs' states",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({ ...HEALTHY, "pipeline.clickhouse_memory_share": reading({ share: 0.93 }) });
    const router = renderAt("/settings/pipeline");
    const self = await findTab(/^scry itself ClickHouse 93\.0%$/u);
    await waitFor(() => {
      expect(self.getAttribute("aria-current")).toBe("page");
    });

    // ClickHouse's memory falls back under its monitor's line, so nothing has a problem.
    servePipeline(HEALTHY);
    await act(async () => {
      await router.options.context.queryClient.invalidateQueries();
    });
    expect(await findTab(/^scry itself 38 GiB free$/u)).toBeTruthy();
    expect((await findTab(/^scry itself/u)).getAttribute("aria-current")).toBe("page");
    expect(screen.getByRole("heading", { name: "scry itself" })).toBeTruthy();
    expect(router.state.location.search).not.toHaveProperty("tab");
  },
);

test(
  "opens Sources first when Sources, Records and scry itself have a problem",
  RENDER_TIMEOUT,
  async () => {
    const lowDisk = { ...HEALTHY, "pipeline.data_disk_free_bytes": reading({ free_bytes: GIB }) };
    servePipeline({
      ...lowDisk,
      "pipeline.record_outcomes": [
        {
          dimensions: {
            harness: "codex",
            stream: "codex.rollout",
            harness_version: "0.166.0",
            record_kind: "turn_context",
            outcome: "malformed",
          },
          points: [{ records: 2 }],
        },
      ],
    });
    renderAt("/settings/pipeline");

    // The malformed records are a loss for their source as well as for Records.
    expect((await findTab(/^Sources 1 of 1 sources$/u)).getAttribute("aria-current")).toBe("page");
    expect(await findTab(/^Records 2 not mapped$/u)).toBeTruthy();
    expect(await findTab(/^scry itself 1 GiB free$/u)).toBeTruthy();
  },
);

test(
  "keeps the tab the URL names, and a click on another tab puts it in the URL",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({ ...HEALTHY, "pipeline.clickhouse_memory_share": reading({ share: 0.93 }) });
    const router = renderAt("/settings/pipeline?tab=records");

    const records = await findTab(/^Records/u);
    await findTab(/^scry itself ClickHouse 93\.0%$/u);
    expect(records.getAttribute("aria-current")).toBe("page");
    expect(screen.getByRole("heading", { name: "Accounting" })).toBeTruthy();

    fireEvent.click(await findTab(/^scry itself/u));
    expect(await screen.findByRole("heading", { name: "scry itself" })).toBeTruthy();
    expect(router.state.location.search).toMatchObject({ tab: "self" });
  },
);

test(
  "shows each figure from its parts' latest readings and each part's row",
  RENDER_TIMEOUT,
  async () => {
    servePipeline(HEALTHY);
    renderAt("/settings/pipeline?tab=self");

    // CPU is the parts' latest cores as % of one: 6.4 + 3.1 + 20.3 + 0.8.
    const cpu = await findFigure("CPU");
    await waitFor(() => {
      expect(cpu.textContent).toContain("30.6%");
    });
    // 186 MiB + 412 MiB + 1.5 GiB + 142 MiB.
    expect((await findFigure("Memory")).textContent).toContain("2.2 GiB");
    const queue = await findFigure("Collector queue");
    expect(within(queue).getByText("12")).toBeTruthy();
    expect(within(queue).getByText("of 1,000 batches")).toBeTruthy();
    // Ingest lag is its latest p95 alone, not added to its p50.
    expect((await findFigure("Ingest lag, p95")).textContent).toContain("4.80 s");
    expect((await findFigure("Disk")).textContent).toContain("18 GiB");
    const header = screen.getByRole("heading", { name: "scry itself" }).parentElement;
    expect(header?.textContent).toBe("scry itself38 GiB free on the data disk");

    await screen.findByRole("heading", { name: "Parts" });
    await waitFor(() => {
      expect(cellText(/^Collector$/u, "CPU")).toBe("3.1%");
    });
    expect(cellText(/^Collector$/u, "Memory")).toBe("412 MiB");
    expect(cellText(/^Collector$/u, "Against its cap")).toBe("80.5% of 512 MiB");
    expect(cellText(/^Collector$/u, "Notes")).toBe("Queue 12 of 1,000 batches; 10 export failures");
    expect(cellText(/^scry \(agent and server\)$/u, "Against its cap")).toBe("no cap");
    expect(cellText(/^scry \(agent and server\)$/u, "Notes")).toBe(
      "2 pipeline loops reported failing; 0 records refused for disk space",
    );
    expect(cellText(/^ClickHouse$/u, "Against its cap")).toBe("41.0% of its cap");
    expect(cellText(/^ClickHouse$/u, "Disk")).toBe("17.5 GiB");
    expect(cellText(/^ClickHouse$/u, "Notes")).toBe(
      "On disk: raw 11 GiB, core 4 GiB, content 2.5 GiB; 412 data parts, 2 merges running; Patch parts at 2.0% of their cap",
    );
    expect(cellText(/^Postgres$/u, "Disk")).toBe("512 MiB");
    expect(cellText(/^Postgres$/u, "Notes")).toBe("14 of 32 pool connections");
    expect(screen.getByText("latest readings")).toBeTruthy();
  },
);

/** `metrics` with Postgres's CPU and memory read in the first bucket only. */
function withPostgresReadFirst(metrics: SyntheticMetrics): SyntheticMetrics {
  const readFirst = (id: string, noReading: Record<string, null>) =>
    (metrics[id] ?? []).map((series) =>
      series.dimensions["part"] === "postgres"
        ? { ...series, points: [...series.points.slice(0, 1), noReading] }
        : series,
    );
  return {
    ...metrics,
    "pipeline.part_cpu": readFirst("pipeline.part_cpu", { cores: null }),
    "pipeline.part_memory": readFirst("pipeline.part_memory", { bytes: null, limit_bytes: null }),
  };
}

test(
  "shows a part the server couldn't read at its latest reading as unavailable, with why, and the others as read",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({
      ...withPostgresReadFirst(HEALTHY),
      "pipeline.part_unread": [
        {
          dimensions: { part: "postgres", reason: "not_running" },
          points: [{ reports: 0 }, { reports: 6 }],
        },
      ],
    });
    renderAt("/settings/pipeline?tab=self");

    await screen.findByRole("heading", { name: "Parts" });
    await waitFor(() => {
      expect(cellText(/^Postgres$/u, "Notes")).toBe(
        "Not read: scry up found no container of it when it started; 14 of 32 pool connections",
      );
    });
    expect(cellText(/^Postgres$/u, "CPU")).toBe("–");
    expect(cellText(/^Postgres$/u, "Memory")).toBe("–");
    expect(cellText(/^Postgres$/u, "Against its cap")).toBe("–");
    // The store's size comes from its own tables, so it still shows.
    expect(cellText(/^Postgres$/u, "Disk")).toBe("512 MiB");
    expect(cellText(/^Collector$/u, "CPU")).toBe("3.1%");
    // CPU leaves Postgres out, 6.4 + 3.1 + 20.3, and names why under the figures.
    const cpu = await findFigure("CPU");
    await waitFor(() => {
      expect(cpu.textContent).toContain("29.8%");
    });
    // The unread part is a warning icon on the figure's tab, not a line under it.
    expect(
      screen.getAllByRole("button", {
        name: "Postgres not read: scry up found no container of it when it started",
      }).length,
    ).toBeGreaterThan(0);
  },
);

test(
  "shows a part as unavailable when the server couldn't read it in the bucket of its latest reading",
  RENDER_TIMEOUT,
  async () => {
    // Postgres reads in both buckets, and a report in the latest one couldn't read it.
    servePipeline({
      ...HEALTHY,
      "pipeline.part_unread": [
        {
          dimensions: { part: "postgres", reason: "no_cgroup" },
          points: [{ reports: 0 }, { reports: 2 }],
        },
      ],
    });
    renderAt("/settings/pipeline?tab=self");

    await screen.findByRole("heading", { name: "Parts" });
    await waitFor(() => {
      expect(cellText(/^Postgres$/u, "Notes")).toBe(
        "Not read: no cgroup v2 folder for its container (stopped, created again since scry up started, or no cgroup v2 on the host); 14 of 32 pool connections",
      );
    });
    expect(cellText(/^Postgres$/u, "CPU")).toBe("–");
    expect(cellText(/^Postgres$/u, "Memory")).toBe("–");
    expect(cellText(/^Postgres$/u, "Against its cap")).toBe("–");
  },
);

test(
  "shows a part's latest readings when the server couldn't read it only earlier in the range",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({
      ...HEALTHY,
      "pipeline.part_unread": [
        {
          dimensions: { part: "postgres", reason: "no_cgroup" },
          points: [{ reports: 6 }, { reports: 0 }],
        },
      ],
    });
    renderAt("/settings/pipeline?tab=self");

    await screen.findByRole("heading", { name: "Parts" });
    await waitFor(() => {
      expect(cellText(/^Postgres$/u, "CPU")).toBe("0.8%");
    });
    expect(cellText(/^Postgres$/u, "Memory")).toBe("142 MiB");
    expect(cellText(/^Postgres$/u, "Against its cap")).toBe("13.9% of 1 GiB");
    expect(cellText(/^Postgres$/u, "Notes")).toBe(
      "Unread in 6 reports: no cgroup v2 folder for its container (stopped, created again since scry up started, or no cgroup v2 on the host); 14 of 32 pool connections",
    );
    // CPU counts Postgres again: 6.4 + 3.1 + 20.3 + 0.8.
    expect((await findFigure("CPU")).textContent).toContain("30.6%");
    expect(screen.queryByText(/^Postgres not read/u)).toBeNull();
  },
);

/** `metrics` with Postgres's CPU and memory read in a third bucket, the latest. */
function withPostgresReadLater(metrics: SyntheticMetrics): SyntheticMetrics {
  const readLater = (id: string, latest: Record<string, number>) =>
    (metrics[id] ?? []).map((series) =>
      series.dimensions["part"] === "postgres"
        ? { ...series, points: [...series.points, latest] }
        : series,
    );
  return {
    ...metrics,
    "pipeline.part_cpu": readLater("pipeline.part_cpu", { cores: 0.008 }),
    "pipeline.part_memory": readLater("pipeline.part_memory", {
      bytes: 142 * MIB,
      limit_bytes: GIB,
    }),
  };
}

const NOT_RUNNING_WORDS = "scry up found no container of it when it started";
const NO_CGROUP_WORDS =
  "no cgroup v2 folder for its container (stopped, created again since scry up started, or no cgroup v2 on the host)";

/** Postgres's unread reports for `reason`, over the three buckets of `withPostgresReadLater`. */
function postgresUnread(reason: string, ...reports: readonly number[]): SyntheticSeries {
  return {
    dimensions: { part: "postgres", reason },
    points: reports.map((count) => ({ reports: count })),
  };
}

for (const { order, unread } of [
  {
    order: "the earlier reason listed first",
    unread: [postgresUnread("not_running", 3, 0, 0), postgresUnread("no_cgroup", 0, 2, 0)],
  },
  {
    order: "the later reason listed first",
    unread: [postgresUnread("no_cgroup", 0, 2, 0), postgresUnread("not_running", 3, 0, 0)],
  },
]) {
  test(
    `counts a part's unread reports over every reason and names its latest bucket's, with ${order}`,
    RENDER_TIMEOUT,
    async () => {
      servePipeline({ ...withPostgresReadLater(HEALTHY), "pipeline.part_unread": unread });
      renderAt("/settings/pipeline?tab=self");

      await screen.findByRole("heading", { name: "Parts" });
      await waitFor(() => {
        expect(cellText(/^Postgres$/u, "Notes")).toBe(
          `Unread in 5 reports: ${NO_CGROUP_WORDS}; 14 of 32 pool connections`,
        );
      });
      expect(cellText(/^Postgres$/u, "CPU")).toBe("0.8%");
    },
  );
}

test("names every reason of a part's latest unread bucket", RENDER_TIMEOUT, async () => {
  servePipeline({
    ...withPostgresReadLater(HEALTHY),
    "pipeline.part_unread": [
      postgresUnread("not_running", 0, 3, 0),
      postgresUnread("no_cgroup", 1, 2, 0),
    ],
  });
  renderAt("/settings/pipeline?tab=self");

  await screen.findByRole("heading", { name: "Parts" });
  await waitFor(() => {
    expect(cellText(/^Postgres$/u, "Notes")).toBe(
      `Unread in 6 reports: ${NOT_RUNNING_WORDS}; ${NO_CGROUP_WORDS}; 14 of 32 pool connections`,
    );
  });
});

test(
  "shows no cap for a container whose limit went away since an earlier bucket",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({
      ...HEALTHY,
      "pipeline.part_memory": (HEALTHY["pipeline.part_memory"] ?? []).map((series) =>
        series.dimensions["part"] === "postgres"
          ? part(
              "postgres",
              { bytes: 100 * MIB, limit_bytes: GIB },
              { bytes: 120 * MIB, limit_bytes: null },
            )
          : series,
      ),
    });
    renderAt("/settings/pipeline?tab=self");

    await screen.findByRole("heading", { name: "Parts" });
    await waitFor(() => {
      expect(cellText(/^Postgres$/u, "Memory")).toBe("120 MiB");
    });
    expect(cellText(/^Postgres$/u, "Against its cap")).toBe("no cap");
  },
);

test(
  "shows no reading against the cap of a container with no memory reading",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({
      ...HEALTHY,
      "pipeline.part_memory": (HEALTHY["pipeline.part_memory"] ?? []).filter(
        (series) => series.dimensions["part"] !== "collector",
      ),
    });
    renderAt("/settings/pipeline?tab=self");

    await screen.findByRole("heading", { name: "Parts" });
    await waitFor(() => {
      expect(cellText(/^Collector$/u, "CPU")).toBe("3.1%");
    });
    expect(cellText(/^Collector$/u, "Against its cap")).toBe("–");
    expect(cellText(/^scry \(agent and server\)$/u, "Against its cap")).toBe("no cap");
  },
);

test("names what an empty range lacks in every figure and the table", RENDER_TIMEOUT, async () => {
  servePipeline({ "pipeline.record_outcomes": HEALTHY["pipeline.record_outcomes"] ?? [] });
  renderAt("/settings/pipeline?tab=self");

  expect(await findTab(/^scry itself –$/u)).toBeTruthy();
  const parts = (await screen.findByRole("heading", { name: "Parts" })).closest("section");
  if (parts === null) throw new Error("cannot find the Parts panel");
  expect(
    await within(parts).findByText("No readings of scry's parts in the last 7 days"),
  ).toBeTruthy();
  expect((await findFigure("CPU")).textContent).toContain("No CPU readings in the last 7 days");
  expect((await findFigure("Collector queue")).textContent).toContain(
    "No readings of the collector's queue in the last 7 days",
  );
  expect(
    screen.getByText("no reading of the data disk's free space in the last 7 days"),
  ).toBeTruthy();
});
