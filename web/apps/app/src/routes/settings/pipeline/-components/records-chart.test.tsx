import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import { getListMonitorsMockHandler } from "@scry/api/endpoints/monitors/monitors.msw";
import {
  getLagMockHandler,
  getReplaysMockHandler,
} from "@scry/api/endpoints/pipeline/pipeline.msw";
import type { MetricResponse } from "@scry/api/model";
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
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { z } from "zod";
import { mountChart } from "#/components/charts/echarts-engine";
import type { ChartOption } from "#/components/charts/options";
import { getRouter } from "#/router";
import { shellHandlers } from "#/test-shell";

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
  drawnOptions.length = 0;
});
afterAll(() => {
  server.close();
});

const BUCKET_MS = 4 * 3_600_000;

/** One series of `pipeline.record_outcomes`: its dimensions by name, and its records per bucket. */
interface SyntheticOutcome {
  readonly dimensions: Readonly<Record<string, string>>;
  readonly records: readonly number[];
}

/** One harness, stream and version's records of `outcome`, per bucket. */
function outcome(
  [harness, stream, version]: readonly [string, string, string],
  name: string,
  records: readonly number[],
): SyntheticOutcome {
  return {
    dimensions: { harness, stream, harness_version: version, outcome: name },
    records,
  };
}

const CLAUDE_OLD = ["claude-code", "claude-code.transcript", "2.1.317"] as const;
const CLAUDE_NEW = ["claude-code", "claude-code.transcript", "2.1.318"] as const;
const CODEX = ["codex", "codex.rollout", "0.166.0"] as const;

/**
 * Claude Code moves from 2.1.317 to 2.1.318 in the third bucket, while Codex runs 0.166.0 from the
 * first: 55 records, 49 mapped, 5 unmapped and 1 malformed.
 */
const OUTCOMES: readonly SyntheticOutcome[] = [
  outcome(CLAUDE_OLD, "mapped", [10, 10, 0]),
  outcome(CLAUDE_NEW, "mapped", [0, 0, 20]),
  outcome(CLAUDE_NEW, "unmapped", [0, 0, 5]),
  outcome(CODEX, "mapped", [3, 3, 3]),
  outcome(CODEX, "malformed", [0, 1, 0]),
];

/**
 * Answers `pipeline.record_outcomes` from `outcomes`, summed over the dimensions a read leaves
 * out, every other metric with no series, and the lag counting since 2020.
 */
function serveOutcomes(outcomes: readonly SyntheticOutcome[]) {
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getListMonitorsMockHandler({ monitors: [] }),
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
    getMetricMockHandler(({ params, request }): MetricResponse => {
      const search = new URL(request.url).searchParams;
      const from = search.get("from") ?? "";
      const isBucketed = search.has("bucket");
      const dimensions = search.getAll("group_by").filter((name) => name !== "");
      const kept = new Map<string, { dimensions: Array<string | null>; records: number[] }>();
      for (const one of params.metricId === "pipeline.record_outcomes" ? outcomes : []) {
        const values = dimensions.map((name) => one.dimensions[name] ?? null);
        const key = JSON.stringify(values);
        const sums = kept.get(key)?.records ?? [];
        kept.set(key, {
          dimensions: values,
          records: one.records.map((count, index) => (sums[index] ?? 0) + count),
        });
      }
      return {
        metric: params.metricId,
        from,
        to: search.get("to") ?? "",
        bucket: isBucketed ? { count: 4, unit: "hour", time_zone: "UTC" } : null,
        dimensions,
        values: [
          {
            name: "records",
            description: "",
            unit: "count",
            is_additive: true,
            empty_bucket: "zero",
          },
        ],
        series: [...kept.values()].map((series) => ({
          dimensions: series.dimensions,
          // A total is one point over the range; buckets start 4 hours apart, on the 4-hour
          // boundaries the API cuts at, so reads sent a moment apart share their buckets.
          points: isBucketed
            ? series.records.map((count, index) => ({
                start: new Date(
                  (Math.floor(Date.parse(from) / BUCKET_MS) + index) * BUCKET_MS,
                ).toISOString(),
                samples: count,
                values: [count],
              }))
            : [
                {
                  start: from,
                  samples: 1,
                  values: [series.records.reduce((sum, count) => sum + count, 0)],
                },
              ],
        })),
        next_page_token: null,
      };
    }),
  );
}

/** Renders the app on the Records tab. */
function renderRecords() {
  const router = getRouter();
  router.update({
    ...router.options,
    history: createMemoryHistory({ initialEntries: ["/settings/pipeline?tab=records"] }),
  });
  // The root route renders the whole document, so it mounts on `document` as in the browser.
  render(<RouterProvider router={router} />, { container: document });
}

/** A point of a drawn time series: its bucket's start and its value. */
const DRAWN_POINT = z.tuple([z.number(), z.number().nullable()]);

/** Each bar series of the chart drawn last, by name, with its value per bucket. */
function drawnBars(): Record<string, unknown[]> {
  const series = [drawnOptions.at(-1)?.series ?? []].flat();
  return Object.fromEntries(
    series
      .filter((one) => one.type === "bar")
      .map((one) => [
        String(one.name),
        (Array.isArray(one.data) ? one.data : []).map(
          (point: unknown) => DRAWN_POINT.parse(point)[1],
        ),
      ]),
  );
}

test(
  "stacks each figure's records by harness, with its total and share of those received",
  RENDER_TIMEOUT,
  async () => {
    serveOutcomes(OUTCOMES);
    renderRecords();

    expect(await screen.findByRole("tab", { name: /^Received\s*55\s/u })).toBeTruthy();
    expect(screen.getByRole("tab", { name: /^Mapped\s*49\s*89% of received/u })).toBeTruthy();
    expect(
      screen.getByRole("tab", { name: /^Skipped by rule\s*0\s*0% of received/u }),
    ).toBeTruthy();
    expect(screen.getByRole("tab", { name: /^Unmapped\s*5\s*9% of received/u })).toBeTruthy();
    expect(screen.getByRole("tab", { name: /^Malformed\s*1\s*2% of received/u })).toBeTruthy();
    await waitFor(() => {
      expect(drawnBars()).toEqual({ "Claude Code": [10, 10, 25], Codex: [3, 4, 3] });
    });

    fireEvent.click(screen.getByRole("tab", { name: /^Unmapped/u }));
    await waitFor(() => {
      expect(drawnBars()).toEqual({ "Claude Code": [0, 0, 5], Codex: [0, 0, 0] });
    });
  },
);

test(
  "marks where a harness version first appears, but not a version already there at the start",
  RENDER_TIMEOUT,
  async () => {
    serveOutcomes(OUTCOMES);
    renderRecords();

    await waitFor(() => {
      expect(JSON.stringify(drawnOptions.at(-1))).toContain('"formatter":"Claude Code 2.1.318"');
    });
    const drawn = JSON.stringify(drawnOptions.at(-1));
    expect(drawn).not.toContain("Claude Code 2.1.317");
    expect(drawn).not.toContain("Codex 0.166.0");
  },
);

test(
  "marks a version its harness's records were first stamped with, and says where new history lands",
  RENDER_TIMEOUT,
  async () => {
    // Codex's OTel records were unstamped until the third bucket, when scry began stamping them.
    serveOutcomes([
      ...OUTCOMES.filter((one) => one.dimensions["harness"] !== "codex"),
      {
        dimensions: { harness: "codex", stream: "codex.otel", outcome: "skipped" },
        records: [3, 3, 0],
      },
      outcome(["codex", "codex.otel", "0.166.0"], "skipped", [0, 0, 3]),
    ]);
    renderRecords();

    // Both versions land in the last bucket, so its one line names the first and counts the
    // other, and the bucket's hover card names each.
    await waitFor(() => {
      expect(JSON.stringify(drawnOptions.at(-1))).toContain('"formatter":"Claude Code 2.1.318 +1"');
    });
    const tooltip = drawnOptions.at(-1)?.tooltip;
    if (
      tooltip === undefined ||
      Array.isArray(tooltip) ||
      typeof tooltip.formatter !== "function"
    ) {
      throw new Error("the records chart has no tooltip");
    }
    const card: unknown = Reflect.apply(tooltip.formatter, undefined, [[{ dataIndex: 2 }]]);
    expect(card).toContain("Codex 0.166.0 first stamped");
    // A version that follows another is still a new version.
    expect(card).toContain("Claude Code 2.1.318");
    fireEvent.click(screen.getByRole("button", { name: "About accounting" }));
    expect(
      await screen.findByText(/history read for the first time lands in one bucket/u),
    ).toBeTruthy();
  },
);

test(
  "weighs only stamped streams when it marks a version, not hooks that are never stamped",
  RENDER_TIMEOUT,
  async () => {
    // Claude Code's hooks, which are never stamped, ran all along; its transcripts began later.
    serveOutcomes([
      {
        dimensions: { harness: "claude-code", stream: "claude-code.hook", outcome: "mapped" },
        records: [2, 2, 2],
      },
      outcome(CLAUDE_NEW, "mapped", [0, 4, 4]),
      outcome(CODEX, "mapped", [3, 3, 3]),
    ]);
    renderRecords();

    await waitFor(() => {
      expect(drawnBars()).toEqual({ "Claude Code": [2, 6, 6], Codex: [3, 3, 3] });
    });
    // The transcripts' version may have begun before they did, and was never unstamped.
    expect(JSON.stringify(drawnOptions.at(-1))).not.toContain("Claude Code 2.1.318");
  },
);

test(
  "draws a connector's records as Connectors, though the metric names its owner as harness",
  RENDER_TIMEOUT,
  async () => {
    serveOutcomes([
      ...OUTCOMES,
      {
        dimensions: { harness: "scry", stream: "scry.metrics", outcome: "mapped" },
        records: [2, 2, 2],
      },
    ]);
    renderRecords();

    await waitFor(() => {
      expect(drawnBars()).toEqual({
        "Claude Code": [10, 10, 25],
        Codex: [3, 4, 3],
        Connectors: [2, 2, 2],
      });
    });
  },
);

test("says what it couldn't load when the first read fails", RENDER_TIMEOUT, async () => {
  serveOutcomes(OUTCOMES);
  // Only the chart's bucketed read fails; the kind table's totals load.
  server.use(
    http.get("*/api/v0/metrics/pipeline.record_outcomes", ({ request }) =>
      new URL(request.url).searchParams.has("bucket")
        ? HttpResponse.json(
            {
              type: "/problems/bad-request",
              title: "Bad request",
              status: 400,
              detail: "range too long",
            },
            { status: 400, headers: { "content-type": "application/problem+json" } },
          )
        : undefined,
    ),
  );
  renderRecords();

  const failure = await screen.findByRole("alert");
  expect(failure.textContent).toContain("Bad request.");
  fireEvent.click(within(failure).getByRole("button", { name: "Error details" }));
  expect(await screen.findByText("Bad request: range too long")).toBeTruthy();
});

test("says no records were counted when the range has none", RENDER_TIMEOUT, async () => {
  serveOutcomes([]);
  renderRecords();

  expect(
    await screen.findByRole("tab", { name: /^Received.*No records counted in the last 7 days/u }),
  ).toBeTruthy();
});
