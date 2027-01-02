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

// Six visible pages can take every HTTP/1 connection. Only the tab holding the lock opens
// the heartbeat feed. The other tabs receive its ticks, never the live events themselves.
function shareHeartbeat(
  signal: AbortSignal,
  listen: (channel?: BroadcastChannel) => void,
  onTick: () => void,
) {
  if (typeof LockManager === "undefined" || typeof BroadcastChannel === "undefined") {
    listen();
    return;
  }
  const name = "scry-heartbeat";
  const channel = new BroadcastChannel(name);
  channel.addEventListener("message", (event: MessageEvent<unknown>) => {
    if (!signal.aborted && event.data === null) onTick();
  });
  signal.addEventListener("abort", () => channel.close());
  // Hiding a tab cancels a queued request or releases its lock to the next visible tab.
  void navigator.locks
    .request(name, { signal }, async () => {
      if (signal.aborted) return;
      listen(channel);
      await new Promise<void>((resolve) => signal.addEventListener("abort", () => resolve()));
    })
    .catch(() => {
      // A browser can refuse storage access. Keep detecting outages in this tab.
      if (!signal.aborted) listen();
    });
}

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
      Figures from {formatClockSeconds(oldestMs)} ({age === "0 s" ? "just now" : `${age} ago`}).
    </>
  );
}

// The warning can wrap on a phone. The sticky headers below it need its whole height.
function measureStatus(line: HTMLDivElement | null) {
  const shell = line?.parentElement;
  if (!line || !shell) return undefined;
  const measure = () => {
    shell.style.setProperty(
      "--status-bottom",
      `calc(var(--spacing-top-bar) + ${line.offsetHeight}px)`,
    );
  };
  const observer = new ResizeObserver(measure);
  observer.observe(line);
  return () => {
    observer.disconnect();
    shell.style.removeProperty("--status-bottom");
  };
}

/**
 * One warning under the top bar while the visible page has lost the server's heartbeat. Without a
 * feed to open it stays silent.
 */
export function ServerStatus({ openFeed }: { openFeed: OpenLiveFeed | null }) {
  const client = useQueryClient();
  const [isSilent, setIsSilent] = useState(false);
  useEffect(() => {
    if (openFeed === null) return undefined;
    let feed: LiveFeed | null = null;
    let subscription: AbortController | null = null;
    let timer: ReturnType<typeof setTimeout>;
    let channel: BroadcastChannel | undefined;
    let missed = false;

    const close = () => {
      subscription?.abort();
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
    const watch = () => {
      clearTimeout(timer);
      const startMs = Date.now();
      timer = setTimeout(() => {
        // A suspended laptop hasn't been listening. Give the new connection its first tick.
        if (Date.now() - startMs < 2 * SILENCE_MS) handleError();
        if (feed !== null) {
          feed.close();
          connect(channel);
        }
        watch();
      }, SILENCE_MS);
    };
    const handleTick = () => {
      watch();
      if (!missed) return;
      missed = false;
      setIsSilent(false);
      // A tick restores the connection, not the figures. Each panel shows its own read failure.
      void client.refetchQueries({ type: "active" }, { cancelRefetch: false });
    };
    const connect = (shared?: BroadcastChannel) => {
      channel = shared;
      const stream = openFeed({});
      feed = stream;
      stream.addEventListener("error", () => {
        if (feed === stream) handleError();
      });
      stream.addEventListener("message", (message) => {
        if (feed !== stream) return;
        const event = LiveEvent.safeParse(JSON.parse(message.data));
        if (!event.success || event.data.kind !== "tick") return;
        // oxlint-disable-next-line unicorn/require-post-message-target-origin -- BroadcastChannel is same-origin and takes one argument
        channel?.postMessage(null);
        handleTick();
      });
    };
    const listen = () => {
      close();
      if (document.hidden) return;
      watch();
      subscription = new AbortController();
      shareHeartbeat(subscription.signal, connect, handleTick);
    };

    listen();
    document.addEventListener("visibilitychange", listen);
    return () => {
      document.removeEventListener("visibilitychange", listen);
      close();
    };
  }, [client, openFeed]);

  // Mount the live region before its message. Only the age beside it changes each second.
  return (
    <div
      ref={isSilent ? measureStatus : undefined}
      data-slot={isSilent ? "server-status" : undefined}
      className={
        isSilent
          ? "sticky top-top-bar z-30 flex min-h-8 items-center gap-2 border-b border-border bg-background px-5 py-1 text-xs text-muted-foreground"
          : "sr-only"
      }
    >
      {isSilent && (
        <TriangleAlertIcon aria-hidden="true" className="size-3.5 shrink-0 text-warning" />
      )}
      <span>
        <output>{isSilent && "scry stopped answering."}</output> {isSilent && <FigureAge />}
      </span>
    </div>
  );
}
