import { createFileRoute } from "@tanstack/react-router";
import { prefetchChartEngine } from "#/components/charts/load-engine";
import { prefetchChangeMarkers } from "#/lib/change-marks";
import { prefetchHistoryImport } from "#/lib/history-import";
import { searchCompare, searchRange } from "#/lib/time-range";
import { prefetchPageMetrics } from "#/lib/time-zone";
import { LatencyPage } from "./-components/latency-page";
import { latencySearchSchema, prefetchLatency } from "./-components/latency-queries";

export const Route = createFileRoute("/latency/")({
  validateSearch: latencySearchSchema,
  // The figures, a model's p95 and the failures compare against the top bar's compared period.
  staticData: { time: "compare", isSlowPage: true },
  loaderDeps: ({ search }) => ({
    range: search.range,
    compare: search.compare,
    zone: search.zone,
    measure: search.measure,
    harness: search.harness,
    figure: search.figure,
  }),
  loader: ({ context: { queryClient }, deps, preload }) => {
    const timeWindow = { range: searchRange(deps), compare: searchCompare(deps) };
    // The instant the chart bucket is picked at, which the page reads back, so its keys are the
    // prefetched ones and stay fixed until the next navigation.
    const nowMs = Date.now();
    prefetchHistoryImport(queryClient);
    if (!preload) {
      prefetchChartEngine();
      prefetchChangeMarkers(queryClient, timeWindow, nowMs, { harness: deps.harness });
    }
    // Only bucketed and compared reads wait for the install's zones.
    prefetchPageMetrics(queryClient, deps.zone, (timeZone) => {
      prefetchLatency(
        queryClient,
        timeWindow,
        deps.measure,
        { nowMs, timeZone },
        { harness: deps.harness, figure: deps.figure, isPreload: preload },
      );
    });
    return { nowMs };
  },
  head: () => ({ meta: [{ title: "Latency · scry" }] }),
  component: LatencyPage,
});
