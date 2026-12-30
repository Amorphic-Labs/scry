import { createFileRoute } from "@tanstack/react-router";
import { prefetchHistoryImport } from "#/lib/history-import";
import { searchCompare, searchRange } from "#/lib/time-range";
import { SessionsPage } from "./-components/sessions-page";
import {
  listFilters,
  prefetchSessionStarts,
  prefetchSessions,
  sessionsSearchSchema,
} from "./-components/session-queries";

export const Route = createFileRoute("/sessions/")({
  validateSearch: sessionsSearchSchema,
  staticData: { hasMoney: true },
  loaderDeps: ({ search }) => ({
    range: search.range,
    compare: search.compare,
    ...listFilters(search),
    q: search.q,
  }),
  loader: ({ context: { queryClient }, deps, preload }) => {
    const { range, compare, ...search } = deps;
    // The instant the window resolves at, which the page reads back, so its keys are the
    // prefetched ones and stay fixed until the next navigation.
    const nowMs = Date.now();
    const timeWindow = { range: searchRange({ range }), compare: searchCompare({ compare }) };
    prefetchHistoryImport(queryClient);
    prefetchSessions(queryClient, timeWindow, nowMs, search);
    if (!preload) prefetchSessionStarts(queryClient, timeWindow, nowMs, search);
    return { nowMs };
  },
  head: () => ({ meta: [{ title: "Sessions · scry" }] }),
  component: SessionsPage,
});
