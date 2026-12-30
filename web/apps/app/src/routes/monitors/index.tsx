import {
  getListActivityQueryOptions,
  getListAlertsQueryOptions,
  getListMonitorsQueryOptions,
} from "@scry/api/endpoints/monitors/monitors";
import { getListMutesQueryOptions } from "@scry/api/endpoints/attention/attention";
import { noop } from "@tanstack/react-query";
import { createFileRoute } from "@tanstack/react-router";
import { isBelow } from "#/lib/breakpoints";
import { prefetchMetricRegistry } from "#/lib/time-zone";
import { MonitorsPage } from "./-components/monitors-page";
import { monitorsSearchSchema } from "./-components/monitors-search";

export const Route = createFileRoute("/monitors/")({
  validateSearch: monitorsSearchSchema,
  // The page reads no time range: each monitor's history is its own last runs and 7 days.
  staticData: { time: "none" },
  loader: ({ context: { queryClient }, preload }) => {
    // A failure shows in the panel that reads it; the prefetch only starts the fetch.
    void queryClient.query({ ...getListMonitorsQueryOptions(), staleTime: "static" }).catch(noop);
    if (preload) return;
    // Only the desktop table shows thresholds, the one column that needs the registry.
    if (!isBelow("lg")) prefetchMetricRegistry(queryClient);
    void queryClient.query({ ...getListAlertsQueryOptions(), staleTime: "static" }).catch(noop);
    void queryClient.query({ ...getListActivityQueryOptions(), staleTime: "static" }).catch(noop);
    void queryClient.query({ ...getListMutesQueryOptions(), staleTime: "static" }).catch(noop);
  },
  head: () => ({ meta: [{ title: "Monitors · scry" }] }),
  component: MonitorsPage,
});
