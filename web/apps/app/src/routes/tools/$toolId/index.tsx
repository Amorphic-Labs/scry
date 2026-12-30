import { prefetchReads } from "#/lib/metric-reads";
import { createFileRoute, notFound } from "@tanstack/react-router";
import { prefetchChartEngine } from "#/components/charts/load-engine";
import { prefetchHistoryImport } from "#/lib/history-import";
import { searchCompare, searchRange } from "#/lib/time-range";
import { prefetchPageMetrics } from "#/lib/time-zone";
import { z } from "zod";
import { ToolPage } from "../-components/tool-page";
import { TOOL_FIGURE_IDS } from "../-components/tool-page-figures";
import { prefetchToolPage, toolPageOptions } from "../-components/tool-page-queries";
import { parseToolId, toolDisplayName, toolId } from "../-components/tool-ref";

export const Route = createFileRoute("/tools/$toolId/")({
  // The picked figure; one this tool lacks, such as a shell command's cost, falls back to its first.
  validateSearch: z.object({ figure: z.enum(TOOL_FIGURE_IDS).optional().catch(undefined) }),
  // The tiles compare against the top bar's compared period, which also judges a slower tool.
  // Its reads are the Tools page's, narrowed to one tool, so they are slow together too.
  staticData: { time: "compare", isSlowPage: true, hasMoney: true },
  loaderDeps: ({ search }) => ({ range: search.range, compare: search.compare, zone: search.zone }),
  loader: ({ context: { queryClient }, deps, params, preload }) => {
    const ref = parseToolId(params.toolId);
    // The path names no kind or no tool, so there is nothing to read.
    if (ref === null) {
      // oxlint-disable-next-line typescript/only-throw-error -- Router's notFound() and redirect() are control flow
      throw notFound();
    }
    const timeWindow = { range: searchRange(deps), compare: searchCompare(deps) };
    // The instant the chart bucket is picked at, which the page reads back, so its keys are the
    // prefetched ones and stay fixed until the next navigation.
    const nowMs = Date.now();
    prefetchHistoryImport(queryClient);
    // A pointer crossing the table can touch many tools. Only warm each one's header until
    // the reader commits, then start the figures without waiting for the zone list.
    if (preload) {
      const reads = toolPageOptions(ref, timeWindow, { nowMs, timeZone: null });
      prefetchReads(queryClient, [reads.identity]);
    } else {
      prefetchChartEngine();
      prefetchPageMetrics(queryClient, deps.zone, (timeZone) => {
        prefetchToolPage(queryClient, toolPageOptions(ref, timeWindow, { nowMs, timeZone }));
      });
    }
    return { nowMs, ref };
  },
  head: ({ params }) => {
    const ref = parseToolId(params.toolId);
    return { meta: [{ title: `${ref === null ? "Tools" : toolDisplayName(ref)} · scry` }] };
  },
  component: ToolRoute,
});

function ToolRoute() {
  const { ref } = Route.useLoaderData();
  // Another tool's page starts fresh: the picked tile and the panels' reads don't carry over.
  return <ToolPage key={toolId(ref)} />;
}
