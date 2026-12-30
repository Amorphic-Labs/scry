import { prefetchMetricRegistry } from "#/lib/time-zone";
import { getListMonitorsQueryOptions } from "@scry/api/endpoints/monitors/monitors";
import { noop } from "@tanstack/react-query";
import { createFileRoute } from "@tanstack/react-router";
import { z } from "zod";
import { MonitorEditorPage } from "./-components/monitor-editor-page";

export const Route = createFileRoute("/monitors/new")({
  validateSearch: z.object({
    kind: z.enum(["threshold", "match"]).default("threshold").catch("threshold"),
    sql: z.string().max(100_000).optional().catch(undefined),
    queryRangeSeconds: z.number().int().positive().max(2_147_483_647).optional().catch(undefined),
  }),
  // The editor reads no time range: its preview is the monitor's own range, and a threshold
  // monitor's the last 24 hours too.
  staticData: { time: "none" },
  loader: ({ context: { queryClient } }) => {
    // A failure shows in the page that reads it; the prefetch only starts the fetch.
    void queryClient.query({ ...getListMonitorsQueryOptions(), staleTime: "static" }).catch(noop);
    prefetchMetricRegistry(queryClient);
    // The instant the preview's first read is made at, which the page reads back.
    return { nowMs: Date.now() };
  },
  head: () => ({ meta: [{ title: "New monitor · scry" }] }),
  component: NewMonitor,
});

function NewMonitor() {
  const { nowMs } = Route.useLoaderData();
  const { kind, sql, queryRangeSeconds } = Route.useSearch();
  return (
    <MonitorEditorPage
      // A new kind starts a new draft.
      key={kind}
      target={{ newKind: kind }}
      nowMs={nowMs}
      initialSql={sql}
      initialRangeSeconds={queryRangeSeconds}
    />
  );
}
