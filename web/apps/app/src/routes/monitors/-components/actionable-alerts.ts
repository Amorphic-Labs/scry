import type { InboxQueryResult } from "@scry/api/endpoints/attention/attention";
import type { InboxItemOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import type { UseQueryResult } from "@tanstack/react-query";
import { INBOX_POLL_MS, defaultWindowInboxOptions } from "#/lib/inbox-queries";
import { isActionableAlert } from "#/lib/inbox";

function actionableAlerts(inbox: InboxQueryResult): InboxItemOutput[] {
  return inbox.data.items.filter(isActionableAlert);
}

/**
 * The firing alerts no one has acknowledged or muted, as inbox items in the API's order: the
 * Monitors tab counts them and the bell lists them.
 */
export function useActionableAlerts(): UseQueryResult<InboxItemOutput[]> {
  return useQuery({
    ...defaultWindowInboxOptions(),
    refetchInterval: INBOX_POLL_MS,
    select: actionableAlerts,
  });
}
