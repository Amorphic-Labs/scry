import { createFileRoute } from "@tanstack/react-router";
import { prefetchChartEngine } from "#/components/charts/load-engine";
import { prefetchChangeMarkers } from "#/lib/change-marks";
import { prefetchHistoryImport } from "#/lib/history-import";
import { searchCompare, searchRange } from "#/lib/time-range";
import { prefetchPageMetrics } from "#/lib/time-zone";
import { prefetchTools, toolsSearchSchema } from "./-components/tool-queries";
import { ToolsPage } from "./-components/tools-page";

export const Route = createFileRoute("/tools/")({
  validateSearch: toolsSearchSchema,
  // The figures compare against the top bar's compared period, which also judges a slower row.
  // Its reads cost several CPU-seconds together on a real install, though none costs one alone.
  staticData: { time: "compare", isSlowPage: true, hasMoney: true },
  loaderDeps: ({ search }) => ({
    range: search.range,
    compare: search.compare,
    zone: search.zone,
    harness: search.harness,
    figure: search.figure,
  }),
  loader: ({ context: { queryClient }, deps, preload }) => {
    const timeWindow = { range: searchRange(deps), compare: searchCompare(deps) };
    // The instant the chart bucket is picked at, which the page reads back, so its keys are the
    // prefetched ones and stay fixed until the next navigation.
    const nowMs = Date.now();
    const scope = { harness: deps.harness, figure: deps.figure, isPreload: preload };
    prefetchHistoryImport(queryClient);
    if (!preload) {
      prefetchChartEngine();
      prefetchChangeMarkers(queryClient, timeWindow, nowMs, { harness: deps.harness });
    }
    prefetchPageMetrics(queryClient, deps.zone, (timeZone) => {
      prefetchTools(queryClient, timeWindow, { nowMs, timeZone }, scope);
    });
    return { nowMs };
  },
  head: () => ({ meta: [{ title: "Tools · scry" }] }),
  component: ToolsPage,
});
