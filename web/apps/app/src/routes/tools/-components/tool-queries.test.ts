// @vitest-environment node
import { getMetricMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import { QueryClient, hashKey } from "@tanstack/react-query";
import { setupServer } from "msw/node";
import { afterAll, beforeAll, expect, test } from "vite-plus/test";
import type { ReadAt } from "#/lib/metric-reads";
import { DAY_MS } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import { FIGURE_IDS, ROW_KINDS, prefetchTools, toolsPageOptions, readList } from "./tool-queries";

// Answers the loader's fetches, so none reaches the network.
const server = setupServer(getMetricMockHandler());

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterAll(() => {
  server.close();
});

test("hovering Tools warms the opening calls figure without starting the table", () => {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  prefetchTools(queryClient, DAY, AT, { isPreload: true });
  const { total, previousTotal, buckets, previousBuckets } = toolsPageOptions(DAY, AT).figures
    .calls;
  const reads = queryClient.getQueryCache().getAll();
  // The prefetch handles a cancelled read.
  void queryClient.cancelQueries();
  expect(new Set(reads.map((query) => query.queryHash))).toEqual(
    new Set(
      [total, previousTotal, buckets, previousBuckets].map((options) => hashKey(options.queryKey)),
    ),
  );
});

const DAY: TimeWindow = { range: { kind: "relative", durationMs: DAY_MS }, compare: "previous" };
const AT: ReadAt = { nowMs: Date.parse("2026-11-05T12:00:00Z"), timeZone: "UTC" };

test("on a cold visit the sidebar counts wait behind the selected chart", () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const cold = { ...AT, timeZone: null };
  const { figures, waits, context } = toolsPageOptions(DAY, cold);
  prefetchTools(client, DAY, cold);
  const totals = client
    .getQueryCache()
    .getAll()
    .map((query) => query.queryHash);
  prefetchTools(client, DAY, AT);
  const started = client
    .getQueryCache()
    .getAll()
    .map((query) => query.queryHash);
  // The prefetch handles cancelled reads.
  void client.cancelQueries();

  expect(new Set(totals)).toEqual(
    new Set([figures.calls.total, waits, context].map((read) => hashKey(read.queryKey))),
  );
  const zoned = toolsPageOptions(DAY, AT);
  expect(started[totals.length]).toBe(hashKey(zoned.figures.calls.buckets.queryKey));
  expect(started).toContain(hashKey(zoned.kinds.builtin.current.queryKey));
});

test("opening Tools reads the rankings but leaves the extra columns to their panels", () => {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  prefetchTools(queryClient, DAY, AT);
  const reads = toolsPageOptions(DAY, AT);
  const started = new Set(
    queryClient
      .getQueryCache()
      .getAll()
      .map((query) => query.queryHash),
  );
  // The loader handles cancelled fetches.
  void queryClient.cancelQueries();
  for (const { current, previous, trend, outcomes } of Object.values(reads.kinds)) {
    expect(started.has(hashKey(current.queryKey))).toBe(true);
    expect(started.has(hashKey(previous.queryKey))).toBe(true);
    expect(started.has(hashKey(trend.queryKey))).toBe(false);
    expect(started.has(hashKey(outcomes.queryKey))).toBe(false);
  }
  for (const read of [
    reads.decisions,
    reads.contextCost,
    reads.shellContext,
    reads.shellContextCost,
  ]) {
    expect(started.has(hashKey(read.queryKey))).toBe(false);
  }
});

test("Harness filters every headline, compared chart, kind table, trend and auxiliary read", () => {
  const reads = toolsPageOptions(DAY, AT, { harness: "codex" });
  const allReads = [
    ...readList(reads, "calls"),
    ...FIGURE_IDS.map((id) => reads.figures[id].previousBuckets),
  ];
  for (const read of allReads)
    expect(keyParams(read.queryKey)["filter"]).toContain("harness:codex");
  expect(keyParams(reads.figures.waits.total.queryKey)).toMatchObject({
    filter: ["wait_kind:permission", "harness:codex"],
  });
  expect(keyParams(reads.kinds.builtin.current.queryKey)).toMatchObject({
    filter: ["kind:builtin", "harness:codex"],
  });
});

/** The params a query's key holds, which its request sends. */
function keyParams(queryKey: readonly unknown[]): Record<string, unknown> {
  const params: unknown = queryKey[1];
  if (typeof params !== "object" || params === null) throw new Error("cannot read a key's params");
  return { ...params };
}

test("the waits figure and column count permission prompts, not questions to the user", () => {
  const permissionOnly = { filter: ["wait_kind:permission"] };
  const { figures, waits } = toolsPageOptions(DAY, AT);
  for (const options of [figures.waits.total, figures.waits.previousTotal, figures.waits.buckets]) {
    expect(keyParams(options.queryKey)).toMatchObject(permissionOnly);
  }
  expect(keyParams(waits.queryKey)).toMatchObject(permissionOnly);
});

test("the loader starts compared totals and tables and only the opening figure's compared chart", () => {
  for (const compare of ["previous", "off"] as const) {
    const timeWindow: TimeWindow = { ...DAY, compare };
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    prefetchTools(queryClient, timeWindow, AT);
    const startedPrevious = queryClient
      .getQueryCache()
      .getAll()
      .filter((query) => {
        const params = keyParams(query.queryKey);
        return params["period"] === "previous";
      })
      .map((query) => query.queryHash);
    // The loader's own catch takes the cancelled fetches' rejections.
    void queryClient.cancelQueries();

    const { figures, kinds } = toolsPageOptions(timeWindow, AT);
    const pagePrevious = [
      figures.calls.previousBuckets,
      ...FIGURE_IDS.map((id) => figures[id].previousTotal),
      ...ROW_KINDS.map((kind) => kinds[kind].previous),
    ].map((options) => hashKey(options.queryKey));
    expect(new Set(startedPrevious)).toEqual(new Set(compare === "off" ? [] : pagePrevious));
  }
});

test("deep links start the selected Tools chart first and compare only the line it draws", () => {
  const { figures, durations } = toolsPageOptions(DAY, AT);
  for (const figure of ["waits", "context", "p95"] as const) {
    for (const isPreload of [true, false]) {
      const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
      prefetchTools(client, DAY, AT, { figure, isPreload });
      const started = client
        .getQueryCache()
        .getAll()
        .map((query) => query.queryHash);
      // The prefetch handles cancelled reads.
      void client.cancelQueries();

      const current = figure === "p95" ? durations : figures[figure].buckets;
      expect(started[0]).toBe(hashKey(current.queryKey));
      expect(started).not.toContain(hashKey(figures.calls.previousBuckets.queryKey));
      if (figure !== "p95")
        expect(started).toContain(hashKey(figures[figure].previousBuckets.queryKey));
    }
  }
});

test("the waits and context figures add up their tables' rows, so each is read once", () => {
  const { figures, waits, context } = toolsPageOptions(DAY, AT);
  expect(hashKey(figures.waits.total.queryKey)).toBe(hashKey(waits.queryKey));
  expect(hashKey(figures.context.total.queryKey)).toBe(hashKey(context.queryKey));
});

test("each kind's table and trend read its groups a thousand to a page", () => {
  const { kinds } = toolsPageOptions(DAY, AT);
  for (const kind of ROW_KINDS) {
    expect(keyParams(kinds[kind].current.queryKey)).toMatchObject({ limit: 1000 });
    // A trend read 100 groups a page runs its query once per page, one after another.
    expect(keyParams(kinds[kind].trend.queryKey)).toMatchObject({ limit: 1000 });
  }
});
