import type { AlertOutput } from "@scry/api/model";
import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { InboxItemSheet } from "#/components/inbox-item-sheet";
import { RefreshWarning } from "#/components/refresh-warning";
import { inboxOptions } from "#/lib/inbox-queries";
import { failedPanel } from "#/lib/refresh-failure";
import { DEFAULT_WINDOW } from "#/lib/time-range";
import type { TimeRange, TimeWindow } from "#/lib/time-range";

/** A retained alert's Open button, which opens its inbox item's sheet in place. */
export function AlertLink({ alert }: { alert: AlertOutput }) {
  const { state } = alert;
  if (alert.category === "resource" || state.kind === "pending" || !("alert_id" in state))
    return null;
  // Any range finds an open alert's inbox item.
  if (state.kind !== "resolved")
    return <AlertSheetLink alertId={state.alert_id} window={DEFAULT_WINDOW} />;
  // A resolved episode is read over the second it resolved in, where the inbox's capped answer
  // still has to hold it.
  const resolvedMs = Date.parse(state.resolved_at);
  const range: TimeRange = {
    kind: "absolute",
    startMs: Math.floor(resolvedMs / 1000) * 1000,
    durationMs: 1000,
  };
  return <AlertSheetLink alertId={state.alert_id} window={{ range, compare: "off" }} />;
}

/** Opens alert `alertId`'s inbox item, read over `window`, once the read proves it holds it. */
function AlertSheetLink({ alertId, window }: { alertId: string; window: TimeWindow }) {
  const inbox = useQuery(inboxOptions(window, 0));
  const [isOpen, setIsOpen] = useState(false);
  switch (inbox.status) {
    case "pending":
      return <span className="text-xs text-muted-foreground">Checking the inbox…</span>;
    case "error":
      // The item can't open without the inbox, so the cell names why in its warning.
      return (
        <span className="inline-flex justify-end">
          <RefreshWarning
            failure={{ ...failedPanel(inbox), message: "Couldn't read the inbox." }}
            means="This alert's item can't open until it loads."
          />
        </span>
      );
    case "success": {
      const item = inbox.data.data.items.find(({ id }) => id === alertId);
      if (item === undefined)
        return <span className="text-xs text-muted-foreground">Unavailable in the inbox</span>;
      return (
        <>
          <button type="button" className="hover:underline" onClick={() => setIsOpen(true)}>
            Open
          </button>
          {isOpen && (
            <InboxItemSheet
              item={item}
              nowMs={inbox.dataUpdatedAt}
              modal={false}
              onClose={() => setIsOpen(false)}
            />
          )}
        </>
      );
    }
    default: {
      const unknown: never = inbox;
      throw new Error(`cannot show inbox status ${JSON.stringify(unknown)}`);
    }
  }
}
