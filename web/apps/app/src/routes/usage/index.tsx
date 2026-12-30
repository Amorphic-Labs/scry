import { createFileRoute } from "@tanstack/react-router";
import { prefetchChartEngine } from "#/components/charts/load-engine";
import { prefetchChangeMarkers } from "#/lib/change-marks";
import { prefetchHistoryImport } from "#/lib/history-import";
import { searchCompare, searchRange } from "#/lib/time-range";
import { prefetchZoned } from "#/lib/time-zone";
import { UsagePage } from "./-components/usage-page";
import {
  usageSearchSchema,
  prefetchUsageZoned,
  prefetchUsageZoneFree,
} from "./-components/usage-queries";

export const Route = createFileRoute("/usage/")({
  validateSearch: usageSearchSchema,
  // The page compares every figure against the top bar's compared period.
  staticData: { time: "compare", hasMoney: true },
  loaderDeps: ({ search }) => ({ range: search.range, compare: search.compare, zone: search.zone }),
  loader: ({ context: { queryClient }, deps, preload }) => {
    const timeWindow = { range: searchRange(deps), compare: searchCompare(deps) };
    // The instant the chart bucket is picked at, which the page reads back, so its keys are the
    // prefetched ones and stay fixed until the next navigation.
    const nowMs = Date.now();
    prefetchHistoryImport(queryClient);
    // On hover, warm only the figures shared by the tiles, chart and model table.
    if (!preload) {
      prefetchChartEngine();
      prefetchChangeMarkers(queryClient, timeWindow, nowMs, {});
      prefetchUsageZoneFree(queryClient, timeWindow, nowMs);
    }
    // The charts are cut in the zone, and the compared totals shifted on its clock, so their reads
    // wait for the install's zones, which load once and stay cached; the page doesn't.
    prefetchZoned(queryClient, deps.zone, (timeZone) => {
      prefetchUsageZoned(queryClient, timeWindow, nowMs, timeZone);
    });
    return { nowMs };
  },
  head: () => ({ meta: [{ title: "Usage · scry" }] }),
  component: UsagePage,
});
