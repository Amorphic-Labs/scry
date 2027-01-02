import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import { getListMonitorsMockHandler } from "@scry/api/endpoints/monitors/monitors.msw";
import { getLagQueryKey, getLagUrl } from "@scry/api/endpoints/pipeline/pipeline";
import {
  getLagMockHandler,
  getReplaysMockHandler,
} from "@scry/api/endpoints/pipeline/pipeline.msw";
import { getHarnessesUrl } from "@scry/api/endpoints/pipeline-health/pipeline-health";
import type { MetricResponse } from "@scry/api/model";
import type { QueryClient } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import { act, cleanup, configure, fireEvent, render, screen, within } from "@testing-library/react";
import { HttpResponse, delay, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { getRouter } from "#/router";
import { shellHandlers } from "#/test-shell";

// happy-dom has no canvas, so the chart engine mounts charts that draw nothing.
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
  vi.unstubAllEnvs();
});
afterAll(() => {
  server.close();
});

/** A metric's series: its dimension values in the order `METRICS` lists them, and its values. */
interface SyntheticSeries {
  readonly dimensions: ReadonlyArray<string | null>;
  readonly values: ReadonlyArray<number | null>;
}

/** What the API answers: each metric's series over the range, and where counting starts. */
interface SyntheticPipeline {
  readonly outcomes: readonly SyntheticSeries[];
  readonly forks: readonly SyntheticSeries[];
  readonly calls: readonly SyntheticSeries[];
  readonly unlinked: readonly SyntheticSeries[];
  /** The lag's `counting_start`: when the first count was, or null before any. */
  readonly countingStart: string | null;
}

/** Each metric's dimensions, which an answer keeps without `group_by`, and its values. */
const METRICS: Readonly<
  Record<string, { readonly dimensions: readonly string[]; readonly values: readonly string[] }>
> = {
  "pipeline.record_outcomes": {
    dimensions: ["harness", "stream", "harness_version", "record_kind", "outcome", "skip_rule"],
    values: ["records"],
  },
  "pipeline.orphan_forks": { dimensions: ["harness"], values: ["sessions"] },
  "pipeline.calls_without_otel_facet": {
    dimensions: ["harness", "harness_version"],
    values: ["calls"],
  },
  "pipeline.unlinked_rows": { dimensions: ["kind"], values: ["rows"] },
  // The scry-itself tab's reads, which answer no series here.
  "pipeline.part_cpu": { dimensions: ["part", "host"], values: ["cores"] },
  "pipeline.part_memory": { dimensions: ["part", "host"], values: ["bytes", "limit_bytes"] },
  "pipeline.part_unread": { dimensions: ["part", "reason", "host"], values: ["reports"] },
  "pipeline.store_disk": { dimensions: ["store", "layer", "host"], values: ["bytes"] },
  "pipeline.clickhouse_parts": { dimensions: ["host"], values: ["parts", "merges"] },
  "pipeline.postgres_pool": { dimensions: ["host"], values: ["connections", "max"] },
  "pipeline.collector_export_failures": { dimensions: ["signal", "host"], values: ["records"] },
  "pipeline.collector_queue_size": { dimensions: ["data_type", "host"], values: ["batches"] },
  "pipeline.loop_failures": { dimensions: ["loop", "host"], values: ["passes"] },
  "pipeline.agent_refusals": { dimensions: ["signal", "host"], values: ["records"] },
  "pipeline.clickhouse_memory_share": { dimensions: ["host"], values: ["share"] },
  "pipeline.clickhouse_patch_share": { dimensions: ["host"], values: ["share"] },
  "pipeline.data_disk_free_bytes": { dimensions: ["host"], values: ["free_bytes"] },
  "pipeline.ingest_lag": {
    dimensions: ["stream", "table", "host"],
    values: ["p50_ms", "p95_ms", "records"],
  },
};

/** Answers each metric the page reads, and the lag, from `pipeline`, and no monitors. */
function servePipeline(pipeline: SyntheticPipeline) {
  server.use(
    getListMonitorsMockHandler({ monitors: [] }),
    getReplaysMockHandler({ items: [], next_page_token: null }),
    getLagMockHandler({
      lag_rows: 0,
      cursors: [],
      normalizer_inputs: [],
      settle_loops: [],
      freshness: [],
      freshness_errors: [],
      replays: [],
      counting_start: pipeline.countingStart,
    }),
    getMetricMockHandler(({ params, request }): MetricResponse => {
      const search = new URL(request.url).searchParams;
      const from = search.get("from") ?? "";
      const metric = METRICS[params.metricId];
      if (metric === undefined) throw new Error(`no synthetic metric ${params.metricId}`);
      const groupBy = search.getAll("group_by");
      const dimensions = groupBy.length === 0 ? [...metric.dimensions] : groupBy;
      // Each series keeps the dimensions the read groups by, and series that then match add up.
      const kept = new Map<string, { dimensions: Array<string | null>; values: number[] }>();
      for (const one of {
        "pipeline.record_outcomes": pipeline.outcomes,
        "pipeline.orphan_forks": pipeline.forks,
        "pipeline.calls_without_otel_facet": pipeline.calls,
        "pipeline.unlinked_rows": pipeline.unlinked,
      }[params.metricId] ?? []) {
        const values = dimensions.map(
          (name) => one.dimensions[metric.dimensions.indexOf(name)] ?? null,
        );
        const key = JSON.stringify(values);
        const sums = kept.get(key)?.values ?? [];
        kept.set(key, {
          dimensions: values,
          values: one.values.map((value, index) => (sums[index] ?? 0) + (value ?? 0)),
        });
      }
      const series = [...kept.values()];
      return {
        metric: params.metricId,
        from,
        to: search.get("to") ?? "",
        bucket: search.has("bucket") ? { count: 4, unit: "hour", time_zone: "UTC" } : null,
        dimensions,
        values: metric.values.map((name) => ({
          name,
          description: name,
          unit: "count",
          is_additive: true,
          empty_bucket: "zero",
        })),
        series: series.map((one) => ({
          dimensions: [...one.dimensions],
          points: [{ start: from, samples: 1, values: [...one.values] }],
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

/**
 * Renders the app on the Pipeline health page's Records tab, or at `path`, with the install listing
 * `timeZones`, returning the query client its queries run in.
 */
function renderPipelinePage({
  path = "/settings/pipeline?tab=records",
  timeZones = ["UTC"],
}: { path?: string; timeZones?: readonly string[] } = {}): QueryClient {
  server.use(getListMetricsMockHandler({ metrics: [], time_zones: [...timeZones] }));
  const router = getRouter();
  router.update({
    ...router.options,
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  // The root route renders the whole document, so it mounts on `document` as in the browser.
  render(<RouterProvider router={router} />, { container: document });
  return router.options.context.queryClient;
}

/** The live context in the Needs a look header, or null when it shows none. */
function pageBarContext(): string | null {
  const title = screen.getByRole("heading", { name: "Needs a look" });
  const parts = [...(title.closest("header")?.children ?? [])];
  // The context counts the records; the sub counts the items that lose them.
  return parts.find((part) => /^[\d,]+ records\b/u.test(part.textContent))?.textContent ?? null;
}

/** The panel whose heading is `title`. */
async function findPanel(title: string): Promise<HTMLElement> {
  const section = (await screen.findByRole("heading", { name: title })).closest("section");
  if (section === null) throw new Error(`cannot find the ${title} panel`);
  return section;
}

const TRANSCRIPT = ["claude-code", "claude-code.transcript", "2.1.318", "attachment"];

/** An hour ago, inside any range the top bar offers. */
function anHourAgo(): string {
  return new Date(Date.now() - 3_600_000).toISOString();
}

/** The range's records, losses and gaps, with counting begun at `countingStart`. */
function withCountingStart(countingStart: string | null): SyntheticPipeline {
  return {
    outcomes: [
      { dimensions: [...TRANSCRIPT, "mapped"], values: [6163] },
      { dimensions: [...TRANSCRIPT, "unmapped"], values: [41] },
      {
        dimensions: ["codex", "codex.rollout", null, "turn_context", "malformed"],
        values: [2],
      },
    ],
    forks: [{ dimensions: ["claude-code"], values: [3] }],
    calls: [
      { dimensions: ["claude-code", "2.1.318"], values: [51] },
      { dimensions: ["codex", "0.166.0"], values: [2] },
    ],
    unlinked: [{ dimensions: ["attempt_of"], values: [4] }],
    countingStart,
  };
}

test(
  "leads with the range's unmapped records and known gaps, and says counting began inside the range",
  RENDER_TIMEOUT,
  async () => {
    servePipeline(withCountingStart(anHourAgo()));
    renderPipelinePage();

    const looks = await findPanel("Needs a look");
    expect(
      await within(looks).findByText(/^41 attachment records from 2\.1\.318 that no rule maps/u),
    ).toBeTruthy();
    expect(within(looks).getByText(/^2 turn_context records that don't parse/u)).toBeTruthy();
    expect(within(looks).getByText(/^3 forked sessions whose original/u)).toBeTruthy();
    expect(
      within(looks).getByText(/Session pages can omit calls that Usage totals include\./u),
    ).toBeTruthy();
    expect(
      within(looks).getByText(/^51 model calls no OTel record reached.*agent was down$/u),
    ).toBeTruthy();
    // Codex's calls are matched by session and model, which the item says.
    expect(
      within(looks).getByText(
        /^2 model calls no OTel record reached.*partial loss inside a session isn't counted$/u,
      ),
    ).toBeTruthy();
    expect(
      within(looks).getByText(/^4 rows with no current attempt_of link to a parent row/u),
    ).toBeTruthy();

    // Received is every outcome's records, 6,163 + 41 + 2.
    expect(await screen.findByRole("tab", { name: /^Received .*6,206\b/u })).toBeTruthy();
    const records = await findPanel("Accounting");
    // The transcript kind's received, 6,163 + 41.
    expect(await within(records).findByText("6,204")).toBeTruthy();
    expect(
      within(records).getByText(
        /^Counted since .*, when scry began counting records; nothing before then is counted\.$/u,
      ),
    ).toBeTruthy();
    // The page's figures cover only the counted part of the range.
    expect(pageBarContext()).toMatch(/^6,206 records since .*, 43 not mapped$/u);
  },
);

test(
  "says nothing is counted yet instead of showing zeros before counting began",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({ outcomes: [], forks: [], calls: [], unlinked: [], countingStart: null });
    renderPipelinePage();

    const records = await findPanel("Accounting");
    expect(await within(records).findByText("scry hasn't counted any records yet.")).toBeTruthy();
    expect(within(records).queryByRole("columnheader", { name: "Received" })).toBeNull();
    const looks = await findPanel("Needs a look");
    expect(within(looks).getByText(/, and scry hasn't counted any records yet\.$/u)).toBeTruthy();
    expect(pageBarContext()).toBeNull();
  },
);

test(
  "shows the range's counts without a note when counting began before the range",
  RENDER_TIMEOUT,
  async () => {
    servePipeline(withCountingStart("2020-01-01T00:00:00Z"));
    renderPipelinePage();

    const records = await findPanel("Accounting");
    expect(await within(records).findByText("6,204")).toBeTruthy();
    expect(within(records).queryByText(/^Counted since/u)).toBeNull();
    expect(pageBarContext()).toBe("6,206 records, 43 not mapped");
  },
);

test(
  "totals every outcome over the kinds, the ones the chart has no figure for included",
  RENDER_TIMEOUT,
  async () => {
    const pipeline = withCountingStart("2020-01-01T00:00:00Z");
    servePipeline({
      ...pipeline,
      outcomes: [
        ...pipeline.outcomes,
        { dimensions: [...TRANSCRIPT, "duplicate"], values: [3000] },
        { dimensions: ["codex", "codex.rollout", null, null, "oversized"], values: [7] },
      ],
    });
    renderPipelinePage();

    const records = await findPanel("Accounting");
    const total = (await within(records).findByText("All kinds")).closest("tr");
    if (total === null) throw new Error("cannot find the total row");
    // Received, then mapped, duplicate, skipped, unmapped, malformed and oversized, and the
    // trend's empty cell.
    expect(
      within(total)
        .getAllByRole("cell")
        .map((cell) => cell.textContent),
    ).toEqual(["All kinds", "9,213", "6,163", "3,000", "0", "41", "2", "7", ""]);
  },
);

test(
  "counts oversized records as lost from core, in the card, the context and Needs a look",
  RENDER_TIMEOUT,
  async () => {
    const ROLLOUT = ["codex", "codex.rollout", null, null];
    servePipeline({
      ...withCountingStart("2020-01-01T00:00:00Z"),
      outcomes: [
        { dimensions: [...ROLLOUT, "mapped"], values: [5] },
        { dimensions: [...ROLLOUT, "oversized"], values: [3] },
      ],
    });
    renderPipelinePage();

    const looks = await findPanel("Needs a look");
    expect(
      await within(looks).findByText(/^3 unreadable records too large to collect/u),
    ).toBeTruthy();
    expect(pageBarContext()).toBe("8 records, 3 not mapped");

    const records = await findPanel("Accounting");
    const row = (await within(records).findByText("unreadable")).closest("tr");
    // The row's last trigger is its outcome bar; the kind's name is another.
    const bar = [...(row?.querySelectorAll("[data-slot='tooltip-trigger']") ?? [])].at(-1);
    if (bar === undefined) throw new Error("cannot find the kind's outcome bar");
    fireEvent.pointerOver(bar, { pointerType: "mouse" });
    fireEvent.pointerEnter(bar, { pointerType: "mouse" });
    fireEvent.mouseEnter(bar);
    fireEvent.mouseMove(bar);
    const lost = (await screen.findByText("Lost from core", {}, { timeout: 1000 })).closest("div");
    const card = lost?.closest<HTMLElement>("[data-slot='tooltip-content']");
    if (lost === null || card === null || card === undefined) {
      throw new Error("cannot find the outcome bar's card");
    }
    expect(lost.textContent).toBe("Lost from core338%");
    expect(within(card).getByText("3 oversized")).toBeTruthy();
    expect(within(card).getByText("Skipped by rule").closest("div")?.textContent).toBe(
      "Skipped by rule00%",
    );
  },
);

test(
  "names counting's start in the metric time zone on a 24-hour clock",
  RENDER_TIMEOUT,
  async () => {
    // The browser's zone, listed but not the reader's pick.
    vi.stubEnv("TZ", "America/Los_Angeles");
    servePipeline(withCountingStart("2026-11-06T02:08:00Z"));
    renderPipelinePage({
      path: "/settings/pipeline?tab=records&zone=UTC&range=2026-11-06T00:00:00Z/2026-11-06T03:30:00Z",
      timeZones: ["UTC", "America/Los_Angeles"],
    });

    const records = await findPanel("Accounting");
    expect(
      await within(records).findByText(
        "Counted since Nov 6, 02:08, when scry began counting records; nothing before then is counted.",
      ),
    ).toBeTruthy();
  },
);

test(
  "shows the Records panel's error with a retry when counting's start doesn't load",
  RENDER_TIMEOUT,
  async () => {
    servePipeline(withCountingStart(anHourAgo()));
    server.use(http.get(`*${getLagUrl()}`, () => problem()));
    renderPipelinePage();

    const records = await findPanel("Accounting");
    const failure = await within(records).findByRole("alert");
    expect(failure.textContent).toContain("Bad request.");
    expect(within(failure).getByRole("button", { name: "Retry" })).toBeTruthy();
    // Without counting's start, the range's kind counts could reach before it, so none shows.
    expect(within(records).queryByText("6,204")).toBeNull();
    // The chart's figures are plain sums of the range, which show uncaveated.
    expect(await screen.findByRole("tab", { name: /^Received .*6,206\b/u })).toBeTruthy();
    // The losses don't depend on it.
    const looks = await findPanel("Needs a look");
    expect(within(looks).getByText(/^3 forked sessions whose original/u)).toBeTruthy();
  },
);

test(
  "loads the page and judges its sources without reading the harnesses, whose detection runs each harness binary",
  RENDER_TIMEOUT,
  async () => {
    let harnessReads = 0;
    servePipeline(withCountingStart(anHourAgo()));
    server.use(
      http.get(`*${getHarnessesUrl()}`, () => {
        harnessReads += 1;
        return HttpResponse.json({ harnesses: [] });
      }),
    );
    renderPipelinePage({ path: "/settings/pipeline?tab=sources" });

    const sources = await findPanel("Sources");
    expect(await within(sources).findByRole("table")).toBeTruthy();
    expect(harnessReads).toBe(0);
  },
);

test("shows a panel's error when a metric it reads fails", RENDER_TIMEOUT, async () => {
  servePipeline(withCountingStart(anHourAgo()));
  server.use(http.get("*/api/v0/metrics/pipeline.orphan_forks", () => problem()));
  renderPipelinePage();

  const looks = await findPanel("Needs a look");
  expect((await within(looks).findByRole("alert")).textContent).toContain("Bad request.");
  const records = await findPanel("Accounting");
  expect(await within(records).findByText("6,204")).toBeTruthy();
});

test("shows a read's failure at once while it is still retrying", RENDER_TIMEOUT, async () => {
  servePipeline(withCountingStart(anHourAgo()));
  // A 503 is retried after a second, so the read stays pending after its first failure.
  server.use(
    http.get("*/api/v0/metrics/pipeline.orphan_forks", () =>
      HttpResponse.json(
        { type: "/problems/unavailable", title: "Unavailable", status: 503 },
        { status: 503, headers: { "content-type": "application/problem+json" } },
      ),
    ),
  );
  renderPipelinePage();

  const looks = await findPanel("Needs a look");
  // The alert shows before the first retry, which waits a second.
  expect(await within(looks).findByRole("alert", {}, { timeout: 900 })).toBeTruthy();
});

test(
  "keeps the figures on screen when a refresh fails, and says when they're from",
  RENDER_TIMEOUT,
  async () => {
    let isDown = false;
    servePipeline(withCountingStart(anHourAgo()));
    server.use(
      http.get("*/api/v0/metrics/pipeline.record_outcomes", () => (isDown ? problem() : undefined)),
    );
    const queryClient = renderPipelinePage();
    const records = await findPanel("Accounting");
    await within(records).findByText("6,204");

    isDown = true;
    await act(() => queryClient.refetchQueries());
    // The figure tabs and the kind table under them each read the outcomes, and each says so.
    const failures = await within(records).findAllByRole("alert");
    for (const failure of failures) {
      expect(failure.textContent).toMatch(/Showing data from \d{2}:\d{2}\./u);
    }
    expect(within(records).getByText("6,204")).toBeTruthy();
    const looks = await findPanel("Needs a look");
    expect(within(looks).getByText(/^41 attachment records/u)).toBeTruthy();
  },
);

test(
  "says a fixed range before counting began counted nothing, and names no count for it",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({
      outcomes: [],
      forks: [],
      calls: [],
      unlinked: [],
      countingStart: "2026-11-05T02:08:00Z",
    });
    renderPipelinePage({
      path: "/settings/pipeline?tab=records&zone=UTC&range=2026-11-01T00:00:00Z/2026-11-02T00:00:00Z",
    });

    const records = await findPanel("Accounting");
    expect(
      await within(records).findByText(/: records are counted only since Nov 5, 02:08$/u),
    ).toBeTruthy();
    const looks = await findPanel("Needs a look");
    expect(
      within(looks).getByText(
        /^Nothing needs a look .*; records are counted only since Nov 5, 02:08$/u,
      ),
    ).toBeTruthy();
    expect(pageBarContext()).toBeNull();
  },
);

test(
  "says what Needs a look's records cover when counting began inside the range and nothing needs a look",
  RENDER_TIMEOUT,
  async () => {
    servePipeline({
      ...withCountingStart(anHourAgo()),
      outcomes: [{ dimensions: [...TRANSCRIPT, "mapped"], values: [6163] }],
      forks: [],
      calls: [],
      unlinked: [],
    });
    renderPipelinePage();

    const looks = await findPanel("Needs a look");
    expect(
      await within(looks).findByText(
        /^Nothing needs a look in the last 7 days; records are counted since /u,
      ),
    ).toBeTruthy();
  },
);

test("retries only the read that failed", RENDER_TIMEOUT, async () => {
  let outcomeReads = 0;
  let isLagDown = true;
  servePipeline(withCountingStart(anHourAgo()));
  server.use(
    http.get(`*${getLagUrl()}`, () => (isLagDown ? problem() : undefined)),
    http.get("*/api/v0/metrics/pipeline.record_outcomes", () => {
      outcomeReads += 1;
    }),
  );
  renderPipelinePage();

  const records = await findPanel("Accounting");
  const failure = await within(records).findByRole("alert");
  const readsBefore = outcomeReads;
  isLagDown = false;
  fireEvent.click(within(failure).getByRole("button", { name: "Retry" }));
  expect(await within(records).findByText("6,204")).toBeTruthy();
  expect(outcomeReads).toBe(readsBefore);
});

test("shows no last good data while a panel's other read has none", RENDER_TIMEOUT, async () => {
  let isLagDown = false;
  let isOutcomesStalled = false;
  servePipeline(withCountingStart(anHourAgo()));
  server.use(
    http.get(`*${getLagUrl()}`, () => (isLagDown ? problem() : undefined)),
    http.get("*/api/v0/metrics/pipeline.record_outcomes", async () => {
      if (isOutcomesStalled) await delay("infinite");
    }),
  );
  const queryClient = renderPipelinePage();
  const records = await findPanel("Accounting");
  await within(records).findByText("6,204");

  // The lag's refresh fails with its data kept, while the outcomes are read again from nothing.
  isLagDown = true;
  isOutcomesStalled = true;
  await act(() => queryClient.refetchQueries({ queryKey: getLagQueryKey() }));
  act(() => {
    // The stalled read never settles, so the reset's refetch is left running.
    void queryClient.resetQueries({
      predicate: (query) => String(query.queryKey[0]).endsWith("pipeline.record_outcomes"),
    });
  });
  expect(await within(records).findByRole("alert")).toBeTruthy();
  expect(within(records).queryByText(/Showing the last good data/u)).toBeNull();
  expect(within(records).queryByRole("columnheader", { name: "Received" })).toBeNull();
});
