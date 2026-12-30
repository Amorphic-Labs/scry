import { prefetchMetricRegistry } from "#/lib/time-zone";
import { getListMonitorsQueryOptions } from "@scry/api/endpoints/monitors/monitors";
import { noop } from "@tanstack/react-query";
import { createFileRoute } from "@tanstack/react-router";
import { MonitorEditorPage } from "../-components/monitor-editor-page";

export const Route = createFileRoute("/monitors/$monitorId/edit")({
  // The editor reads no time range: its preview is the last 24 hours and the monitor's own range.
  staticData: { time: "none" },
  loader: ({ context: { queryClient } }) => {
    // A failure shows in the page that reads it; the prefetch only starts the fetch.
    void queryClient.query({ ...getListMonitorsQueryOptions(), staleTime: "static" }).catch(noop);
    prefetchMetricRegistry(queryClient);
    // The instant the preview's first read is made at, which the page reads back.
    return { nowMs: Date.now() };
  },
  head: () => ({ meta: [{ title: "Edit monitor · scry" }] }),
  component: EditMonitor,
});

function EditMonitor() {
  const { monitorId } = Route.useParams();
  const { nowMs } = Route.useLoaderData();
  return <MonitorEditorPage target={{ monitorId }} nowMs={nowMs} />;
}
