import type { UseQueryResult } from "@tanstack/react-query";
import type { PanelState } from "#/components/ui/panel";
import { failedPanel } from "./refresh-failure";

/**
 * The state of a panel that shows one query: pending, failed (in plain words, `describeError`),
 * empty with `emptyMessage`, or showing its data when `emptyMessage` is null.
 */
export function queryPanelState(
  query: UseQueryResult<unknown, unknown>,
  emptyMessage: string | null,
): PanelState {
  if (query.status === "pending") {
    // A read still retrying after a failure says why at once (`failureOf` in refresh-failure.ts).
    return query.failureReason === null
      ? { status: "pending" }
      : failedPanel({
          data: query.data,
          dataUpdatedAt: query.dataUpdatedAt,
          refetch: query.refetch,
          error: query.failureReason,
        });
  }
  if (query.status === "error") return failedPanel(query);
  if (emptyMessage === null) return { status: "success" };
  return {
    status: "empty",
    message: emptyMessage,
    onRefresh: () => {
      // An empty answer can change. A failed read shows in this panel.
      void query.refetch({ cancelRefetch: false });
    },
  };
}
