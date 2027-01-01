import type { InboxQueryResult } from "@scry/api/endpoints/attention/attention";
import type { InboxItemOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import type { UseQueryResult } from "@tanstack/react-query";
import { INBOX_POLL_MS, defaultWindowInboxOptions } from "#/lib/inbox-queries";
import { isActionableItem } from "#/lib/inbox";

function actionableAlerts(inbox: InboxQueryResult): InboxItemOutput[] {
  return inbox.data.items.filter(isActionableItem);
}

/**
 * The waits and firing alerts no one has acknowledged or muted, in the API's order. The
 * Monitors tab counts them and the bell lists them.
 */
export function useActionableAlerts(): UseQueryResult<InboxItemOutput[]> {
  return useQuery({
    ...defaultWindowInboxOptions(),
    refetchInterval: INBOX_POLL_MS,
    select: actionableAlerts,
  });
}
