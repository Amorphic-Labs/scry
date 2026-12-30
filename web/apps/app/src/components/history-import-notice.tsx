import { useHistoryImport } from "@scry/api/endpoints/pipeline/pipeline";
import { useQueryClient } from "@tanstack/react-query";
import TriangleAlertIcon from "lucide-react/icons/triangle-alert";
import { useEffect, useRef } from "react";
import { Alert, AlertDescription } from "#/components/ui/alert";
import { IMPORT_PAUSED } from "#/lib/history-import";
import { refetchAfterBusy } from "#/lib/query-retry";

/** How often the progress reads again, on a slow page or with live refresh off too. */
const IMPORT_POLL_MS = 30_000;

/**
 * One line at the top of a page whose totals leave out the old sessions still being imported, with
 * how many are ready; takes no room otherwise.
 */
export function HistoryImportNotice() {
  const queryClient = useQueryClient();
  const { data } = useHistoryImport({
    query: {
      refetchInterval: (query) => {
        const known = query.state.data?.data;
        // A page opened before the first session is found has an import still to come.
        return known?.is_importing === true ||
          known?.is_waiting_for_disk === true ||
          known?.sessions_total === 0
          ? IMPORT_POLL_MS
          : refetchAfterBusy(query);
      },
    },
  });
  const progress = data?.data;
  const isWaiting = progress?.is_waiting_for_disk === true;
  const isImporting = progress?.is_importing === true || isWaiting;

  // The page's figures were read while sessions were missing, and a slow read keeps its answer for
  // minutes, so they all read again as the notice goes.
  const wasImporting = useRef(false);
  useEffect(() => {
    if (wasImporting.current && !isImporting) void queryClient.invalidateQueries();
    wasImporting.current = isImporting;
  }, [isImporting, queryClient]);

  return (
    // Always mounted, so the live region is there before its text. While empty it is out of the
    // page's flow, so no seam draws around it, and it isn't a note, or a screen reader would find
    // an empty one.
    <div className={isImporting ? undefined : "sr-only"}>
      <Alert variant="warning" role={isImporting ? "note" : "presentation"}>
        {isImporting && <TriangleAlertIcon aria-hidden="true" />}
        <AlertDescription>
          {/* The counts stay out of the live region, or each poll would be announced. */}
          <output>
            {isWaiting && IMPORT_PAUSED}
            {isImporting &&
              !isWaiting &&
              "Importing your history. Totals are incomplete until it finishes."}
          </output>{" "}
          {isImporting && (
            <span className="tabular-nums">
              {progress.sessions_ready.toLocaleString()} of{" "}
              {progress.sessions_total.toLocaleString()} sessions found so far are ready.
            </span>
          )}
        </AlertDescription>
      </Alert>
    </div>
  );
}
