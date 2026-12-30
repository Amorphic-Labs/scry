import { createFileRoute } from "@tanstack/react-router";
import { prefetchHistoryImport } from "#/lib/history-import";
import { searchCompare, searchRange } from "#/lib/time-range";
import { prefetchZoned } from "#/lib/time-zone";
import { PipelinePage } from "./-components/pipeline-page";
import {
  pipelineSearchSchema,
  prefetchOutcomeHistory,
  prefetchPipelineHealth,
} from "./-components/pipeline-queries";
import { prefetchSelfSummary } from "./-components/self-queries";

export const Route = createFileRoute("/settings/pipeline/")({
  validateSearch: pipelineSearchSchema,
  staticData: { isSlowPage: true },
  loaderDeps: ({ search }) => ({ range: search.range, compare: search.compare, zone: search.zone }),
  loader: ({ context: { queryClient }, deps }) => {
    const timeWindow = { range: searchRange(deps), compare: searchCompare(deps) };
    // The instant the window's span is read at, which the page reads back, so its keys are the
    // prefetched ones and stay fixed until the next navigation.
    const nowMs = Date.now();
    // The reads that need no zone start now; the bucketed ones once the install's zones load.
    prefetchHistoryImport(queryClient);
    prefetchPipelineHealth(queryClient, timeWindow, nowMs);
    prefetchZoned(queryClient, deps.zone, (timeZone) => {
      prefetchOutcomeHistory(queryClient, timeWindow, nowMs, timeZone);
      prefetchSelfSummary(queryClient, timeWindow, nowMs, timeZone);
    });
    return { nowMs };
  },
  head: () => ({ meta: [{ title: "Pipeline health · scry" }] }),
  component: PipelinePage,
});
