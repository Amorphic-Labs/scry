import type { PanelState } from "#/components/ui/panel";
import { failureOf, panelState } from "#/lib/refresh-failure";
import type { QueryRead } from "#/lib/refresh-failure";

/**
 * A panel's state over `queries`: their failure, pending until each has data, then empty saying
 * `emptyMessage`, which is null when the panel has something to show.
 */
export function stateOf(
  queries: readonly QueryRead[],
  { emptyMessage, isPageStale }: { emptyMessage: string | null; isPageStale: boolean },
): PanelState {
  const failure = failureOf(queries);
  if (failure !== null) return panelState(failure, { isPageStale });
  if (queries.some((query) => query.data === undefined)) return { status: "pending" };
  return emptyMessage === null ? { status: "success" } : { status: "empty", message: emptyMessage };
}
