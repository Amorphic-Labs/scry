import {
  getListActivityQueryOptions,
  getListAlertsQueryOptions,
  getListMonitorsQueryOptions,
} from "@scry/api/endpoints/monitors/monitors";
import { noop } from "@tanstack/react-query";
import { prefetchMetricRegistry } from "#/lib/time-zone";
import { createFileRoute } from "@tanstack/react-router";
import { MonitorOverviewPage } from "#/routes/monitors/-components/monitor-overview-page";
import { overviewSearchSchema } from "#/routes/monitors/-components/monitors-search";
import { overviewRunsOptions } from "#/routes/monitors/-components/overview-queries";

export const Route = createFileRoute("/monitors/$monitorId/")({
  validateSearch: overviewSearchSchema,
  staticData: { time: "none" },
  loader: ({ context: { queryClient }, params: { monitorId }, preload }) => {
    // The components show each failure; these reads only start the first screen's work.
    void queryClient.query({ ...getListMonitorsQueryOptions(), staleTime: "static" }).catch(noop);
    if (preload) return { nowMs: Date.now() };
    prefetchMetricRegistry(queryClient);
    void queryClient.query({ ...getListAlertsQueryOptions(), staleTime: "static" }).catch(noop);
    void queryClient.query({ ...getListActivityQueryOptions(), staleTime: "static" }).catch(noop);
    void queryClient
      .infiniteQuery({ ...overviewRunsOptions(monitorId), staleTime: "static" })
      .catch(noop);
    return { nowMs: Date.now() };
  },
  head: () => ({ meta: [{ title: "Monitor · scry" }] }),
  component: Overview,
});

function Overview() {
  const { monitorId } = Route.useParams();
  const { nowMs } = Route.useLoaderData();
  return <MonitorOverviewPage monitorId={monitorId} nowMs={nowMs} />;
}
