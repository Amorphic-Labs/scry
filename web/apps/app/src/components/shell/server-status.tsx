import { LiveEvent } from "@scry/api/model";
import { useQueryClient } from "@tanstack/react-query";
import type { QueryClient } from "@tanstack/react-query";
import TriangleAlertIcon from "lucide-react/icons/triangle-alert";
import { useEffect, useState, useSyncExternalStore } from "react";
import { formatClockSeconds } from "#/components/charts/format";
import type { LiveFeed, OpenLiveFeed } from "#/lib/live-feed";
import { useReadAge } from "#/lib/read-age";

// Allow two missed two-second ticks and leave half a second to paint the warning.
const SILENCE_MS = 4500;

function oldestReadMs(client: QueryClient): number | null {
  // Include a manual query whose result is still on screen even though it never auto-refreshes.
  const times = client
    .getQueryCache()
    .getAll()
    .filter(
      (query) =>
        query.getObserversCount() > 0 &&
        query.meta?.["preloadOnly"] !== true &&
        query.meta?.["refreshOnError"] !== true,
    )
    .map((query) => query.state.dataUpdatedAt)
    .filter((time) => time > 0);
  return times.length === 0 ? null : Math.min(...times);
}

function FigureAge() {
  const client = useQueryClient();
  const oldestMs = useSyncExternalStore(
    (notify) => client.getQueryCache().subscribe(notify),
    () => oldestReadMs(client),
  );
  const age = useReadAge(oldestMs);
  return oldestMs === null ? (
    "No figures loaded."
  ) : (
    <>
      Figures from {formatClockSeconds(oldestMs)} ({age} ago).
    </>
  );
}

/** One warning under the top bar while the visible page has lost the server's heartbeat. */
export function ServerStatus({ openFeed }: { openFeed: OpenLiveFeed }) {
  const client = useQueryClient();
  const [isSilent, setIsSilent] = useState(false);
  useEffect(() => {
    let feed: LiveFeed | null = null;
    let timer: ReturnType<typeof setTimeout>;
    let missed = false;

    const close = () => {
      clearTimeout(timer);
      feed?.close();
      feed = null;
    };
    const handleError = () => {
      missed = true;
      setIsSilent(true);
    };
    // A proxy can leave the stream open forever or return an HTTP error that stops EventSource
    // reconnecting. Replace a silent stream even if the browser never reports a disconnect.
    const handleSilence = () => {
      handleError();
      listen();
    };
    const listen = () => {
      close();
      if (document.hidden) return;
      feed = openFeed({});
      timer = setTimeout(handleSilence, SILENCE_MS);
      feed.addEventListener("error", handleError);
      feed.addEventListener("message", (message) => {
        const event = LiveEvent.safeParse(JSON.parse(message.data));
        if (!event.success || event.data.kind !== "tick") return;
        clearTimeout(timer);
        timer = setTimeout(handleSilence, SILENCE_MS);
        if (!missed) return;
        missed = false;
        setIsSilent(false);
        // A tick restores the connection, not the figures. Each panel shows its own read failure.
        void client.refetchQueries({ type: "active" }, { cancelRefetch: false });
      });
    };

    listen();
    document.addEventListener("visibilitychange", listen);
    return () => {
      document.removeEventListener("visibilitychange", listen);
      close();
    };
  }, [client, openFeed]);

  if (!isSilent) return null;
  return (
    <div
      data-slot="server-status"
      className="sticky top-top-bar z-30 flex min-h-8 items-center gap-2 border-b border-border bg-background px-5 py-1 text-xs text-muted-foreground"
    >
      <TriangleAlertIcon aria-hidden="true" className="size-3.5 shrink-0 text-warning" />
      <span>
        <output>scry stopped answering.</output> <FigureAge />
      </span>
    </div>
  );
}
