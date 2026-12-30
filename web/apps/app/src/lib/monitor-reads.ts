import {
  getListActivityQueryKey,
  getListAlertsQueryKey,
  getListMonitorsQueryKey,
} from "@scry/api/endpoints/monitors/monitors";
import type { QueryClient } from "@tanstack/react-query";

/**
 * Refetches the reads a change to a monitor shows in, which resolves once they have: the monitors,
 * their alerts and their activity.
 */
export function invalidateMonitorReads(queryClient: QueryClient): Promise<unknown> {
  return Promise.all(
    [getListMonitorsQueryKey(), getListAlertsQueryKey(), getListActivityQueryKey()].map(
      (queryKey) => queryClient.invalidateQueries({ queryKey }),
    ),
  );
}
