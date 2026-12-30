// @vitest-environment node
import { getMetricMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import { QueryClient, hashKey, skipToken } from "@tanstack/react-query";
import { setupServer } from "msw/node";
import { afterAll, beforeAll, expect, test } from "vite-plus/test";
import { DAY_MS } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import type { ReadAt } from "#/lib/metric-reads";
import {
  ERROR_DIMENSIONS,
  MEASURES,
  firstScreenReads,
  latencyPageOptions,
  prefetchLatency,
  readList,
} from "./latency-queries";
import type { Measure } from "./latency-queries";

// Answers the loader's fetches, so none reaches the network.
const server = setupServer(getMetricMockHandler());

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterAll(() => {
  server.close();
});

const DAY: TimeWindow = { range: { kind: "relative", durationMs: DAY_MS }, compare: "previous" };
const AT: ReadAt = { nowMs: Date.parse("2026-11-05T12:00:00Z"), timeZone: "UTC" };

test("Harness filters every figure, comparison, percentile, model, turn and error read", () => {
  for (const read of readList(latencyPageOptions(DAY, "ttft", AT, { harness: "codex" }))) {
    expect(keyParams(read.queryKey)).toMatchObject({ filter: ["harness:codex"] });
  }
});

/** The params a query's key holds, which its request sends. */
function keyParams(queryKey: readonly unknown[]): Record<string, unknown> {
  const params: unknown = queryKey[1];
  if (typeof params !== "object" || params === null) throw new Error("cannot read a key's params");
  return { ...params };
}

/** One read the page's options hold: its key's hash and params, and whether it's skipped. */
interface Read {
  readonly hash: string;
  readonly params: Record<string, unknown>;
  readonly isSkipped: boolean;
}

/** Every read in `options`, found by walking them, apart from the list the loader iterates. */
function readsIn(options: unknown): Read[] {
  if (typeof options !== "object" || options === null) return [];
  if ("queryKey" in options && Array.isArray(options.queryKey)) {
    const { queryKey } = options;
    return [
      {
        hash: hashKey(queryKey),
        params: keyParams(queryKey),
        isSkipped: "queryFn" in options && options.queryFn === skipToken,
      },
    ];
  }
  return Object.values(options).flatMap(readsIn);
}

/** The hashes of the queries `prefetchLatency` starts over `timeWindow` with `measure` at `at`. */
function startedHashes(timeWindow: TimeWindow, measure: Measure, at: ReadAt): Set<string> {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  prefetchLatency(queryClient, timeWindow, measure, at);
  const hashes = new Set(
    queryClient
      .getQueryCache()
      .getAll()
      .map((query) => query.queryHash),
  );
  // The loader's own catch takes the cancelled fetches' rejections.
  void queryClient.cancelQueries();
  return hashes;
}

test("a duration comparison reads one whole line and a single p95 per harness", () => {
  const reads = latencyPageOptions(DAY, "request", AT);
  const { measure, throughput } = reads.figures;
  const opening = firstScreenReads(reads);
  expect(opening).toContain(measure.previousAllBuckets);
  expect(opening).not.toContain(measure.previousBuckets);
  expect(opening).toContain(throughput.allBuckets);
  expect(opening).not.toContain(throughput.buckets);
  expect(opening).toContain(reads.previousHarnesses);
  expect(keyParams(reads.previousHarnesses.queryKey)).toMatchObject({
    period: "previous",
    group_by: ["harness"],
  });
  expect(firstScreenReads(reads, { isPreload: true })).not.toContain(reads.previousHarnesses);
});

test("a direct Latency link starts the selected comparison without the default duration lines", () => {
  const { figures } = latencyPageOptions(DAY, "request", AT);
  for (const figure of ["errors", "calls", "throughput"] as const) {
    for (const isPreload of [true, false]) {
      const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
      prefetchLatency(client, DAY, "request", AT, { figure, isPreload });
      const started = client
        .getQueryCache()
        .getAll()
        .map((query) => query.queryHash);
      // The prefetch handles cancelled reads.
      void client.cancelQueries();

      const selected = figures[figure];
      const isSpeed = figure === "throughput";
      expect(started[0]).toBe(hashKey((isSpeed ? selected.allBuckets : selected.buckets).queryKey));
      expect(started).toContain(
        hashKey((isSpeed ? selected.previousAllBuckets : selected.previousBuckets).queryKey),
      );
      expect(started).not.toContain(hashKey(figures.measure.previousBuckets.queryKey));
      expect(started).not.toContain(hashKey(figures.measure.previousAllBuckets.queryKey));
      if (isSpeed) expect(started).not.toContain(hashKey(selected.previousBuckets.queryKey));
      if (!isSpeed) expect(started).not.toContain(hashKey(selected.allBuckets.queryKey));
    }
  }
});

test("each figure's total keeps no dimension but the errors figure's, which adds up the failures' table, and its chart one series per harness in buckets", () => {
  const { figures } = latencyPageOptions(DAY, "request", AT);
  for (const figure of Object.values(figures)) {
    // The errors figure adds up the failures' table, one count per harness, class and status.
    expect(keyParams(figure.total.queryKey)).toMatchObject({
      group_by: figure === figures.errors ? [...ERROR_DIMENSIONS] : [""],
    });
    expect(keyParams(figure.total.queryKey)).not.toHaveProperty("time_zone");
    expect(keyParams(figure.buckets.queryKey)).toMatchObject({
      group_by: ["harness"],
      time_zone: "UTC",
    });
  }
});

test("each grouped total reads its groups a thousand to a page", () => {
  const { figures, models, errors } = latencyPageOptions(DAY, "request", AT);
  const grouped = [figures.errors.total, ...Object.values(models), errors.attempts];
  for (const options of grouped) {
    expect(keyParams(options.queryKey)).toMatchObject({ limit: 1000 });
  }
});

test("the measure picks the metric of the figures' percentiles and the harness band", () => {
  const ttft = latencyPageOptions(DAY, "ttft", AT);
  expect(ttft.figures.measure.total.queryKey[0]).toContain("latency.ttft_ms");
  expect(ttft.harnesses.queryKey[0]).toContain("latency.ttft_ms");
  // The table shows both current measures, but compares only the selected one.
  expect(ttft.models.request.queryKey[0]).toContain("latency.request_ms");
  expect(ttft.models.ttft.queryKey[0]).toContain("latency.ttft_ms");
  expect(ttft.models.previousMeasure.queryKey[0]).toContain("latency.ttft_ms");
});

test("before the zone loads the loader starts only the first screen's reads that need none", () => {
  const unzonedOptions = latencyPageOptions(DAY, "request", { ...AT, timeZone: null });
  const before = startedHashes(DAY, "request", { ...AT, timeZone: null });
  expect(before).toEqual(
    new Set(
      readsIn(firstScreenReads(unzonedOptions))
        .filter((read) => !read.isSkipped)
        .map((read) => read.hash),
    ),
  );
  // The 4 figure totals and the harnesses.
  expect(before.size).toBe(5);
  const unzoned = readsIn(unzonedOptions);
  // Each read is skipped exactly when, once the zone is known, it is cut or shifted in it.
  const zoned = readsIn(latencyPageOptions(DAY, "request", AT));
  expect(unzoned.map((read) => read.isSkipped)).toEqual(
    zoned.map(({ params }) => "time_zone" in params || params["period"] === "previous"),
  );
});

test("once the zone is known the loader starts the first screen's reads, compared ones only while comparing", () => {
  // Each of the four metrics has two totals and one trend. The opening chart adds the current
  // harness lines and one comparison. The harness table reads one total per period.
  const counts = { previous: 16, off: 10 } as const;
  for (const measure of MEASURES) {
    for (const compare of ["previous", "off"] as const) {
      const timeWindow: TimeWindow = { ...DAY, compare };
      const options = latencyPageOptions(timeWindow, measure, AT);
      const expected = readsIn(firstScreenReads(options))
        .filter((read) => compare !== "off" || read.params["period"] !== "previous")
        .map((read) => read.hash);
      const started = startedHashes(timeWindow, measure, AT);
      expect(started).toEqual(new Set(expected));
      expect(started.size).toBe(counts[compare]);
      // The page names a failed refresh over the same reads.
      expect(new Set(readList(options).map((read) => hashKey(read.queryKey)))).toEqual(
        new Set(readsIn(options).map((read) => read.hash)),
      );
    }
  }
});
