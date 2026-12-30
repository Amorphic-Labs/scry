import { useQueryClient } from "@tanstack/react-query";
import { cn } from "cn";
import type { QueryClient } from "@tanstack/react-query";
import { useNavigate, useRouter, useSearch } from "@tanstack/react-router";
import CalendarIcon from "lucide-react/icons/calendar";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import TriangleAlertIcon from "lucide-react/icons/triangle-alert";
import { useEffect, useState, useSyncExternalStore, useTransition } from "react";
import { Button } from "#/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { RefreshControl } from "#/components/ui/refresh-control";
import { TimeRangePicker } from "#/components/ui/time-range-picker";
import {
  COMPARES,
  COMPARE_NAMES,
  compareSearchValue,
  rangeLabel,
  rangeSearchValue,
  searchCompare,
  searchRange,
} from "#/lib/time-range";
import { isDueForLiveRefresh, isOnSlowPage } from "#/lib/slow-read";
import type { Compare, TimeRange, TimeUse } from "#/lib/time-range";
import { browserTimeZone, defaultMetricTimeZone, useMetricTimeZoneRead } from "#/lib/time-zone";

// The compare button's short form of each comparison; the menu lists their full names.
const COMPARE_BUTTONS = {
  previous: "vs previous",
  week: "vs last week",
  off: "Compare",
} as const satisfies Record<Compare, string>;

const AUTO_REFRESH_MS = 30_000;

/** The queries the current page reads. */
function pageQueries(queryClient: QueryClient) {
  return queryClient.getQueryCache().findAll({ type: "active" });
}

/**
 * When the oldest data a failed refetch left on the page was fetched, in epoch milliseconds; null
 * when none of the page's queries that hold data has failed.
 */
function staleSinceMs(queryClient: QueryClient): number | null {
  const times = pageQueries(queryClient)
    .filter((query) => query.state.status === "error" && query.state.dataUpdatedAt > 0)
    .map((query) => query.state.dataUpdatedAt);
  return times.length === 0 ? null : Math.min(...times);
}

/** Only the open picker needs to follow the newest fetch on every panel. */
function PageRefresh(props: Omit<React.ComponentProps<typeof RefreshControl>, "updatedAtMs">) {
  const client = useQueryClient();
  const updatedAtMs = useSyncExternalStore(
    (onChange) => client.getQueryCache().subscribe(onChange),
    () => Math.max(0, ...pageQueries(client).map((query) => query.state.dataUpdatedAt)) || null,
  );
  return <RefreshControl {...props} updatedAtMs={updatedAtMs} />;
}

function CompareMenu({
  compare,
  onCompareChange,
}: {
  compare: Compare;
  onCompareChange: (compare: Compare) => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <Button variant="ghost">
            {COMPARE_BUTTONS[compare]}
            <ChevronDownIcon aria-hidden="true" />
          </Button>
        }
      />
      <DropdownMenuContent align="end">
        <DropdownMenuRadioGroup
          value={compare}
          onValueChange={(value) => {
            const next = COMPARES.find((candidate) => candidate === value);
            if (next !== undefined) onCompareChange(next);
          }}
        >
          {COMPARES.map((option) => (
            <DropdownMenuRadioItem key={option} value={option}>
              {COMPARE_NAMES[option]}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

interface TimeControlsProps {
  /** The controls the page reads; "none" hides the button, and "range" the comparison. */
  use: TimeUse;
}

/**
 * The global time controls in the top bar: one button named for the range, with a dot while live
 * refresh runs, whose popover holds the presets, the comparison and live refresh. It stays mounted
 * on a page that reads no range, so the refresh interval the reader picked holds across pages.
 */
export function TimeControls({ use }: TimeControlsProps) {
  const search = useSearch({ from: "__root__" });
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const [intervalMs, setIntervalMs] = useState<number | null>(AUTO_REFRESH_MS);
  const subscribeToCache = (onChange: () => void) =>
    queryClient.getQueryCache().subscribe(onChange);
  const [isRefreshing, startRefresh] = useTransition();
  const staleMs = useSyncExternalStore(subscribeToCache, () => staleSinceMs(queryClient));
  const range = searchRange(search);
  const shortRange = range.kind === "relative" ? rangeSearchValue(range) : "Custom";
  const compare = searchCompare(search);
  const { read: timeZones, timeZone: selectedZone } = useMetricTimeZoneRead({
    isEnabled: use !== "none",
  });
  // Read in the browser only: the top bar mounts this after hydration.
  const browserZone = browserTimeZone();
  // Times read in the zone metric queries cut their buckets in, the browser's until the install's
  // zones load; a pick equal to the default leaves the URL.
  const defaultZone =
    timeZones.data === undefined ? undefined : defaultMetricTimeZone(timeZones.data);
  const timeZone = selectedZone ?? browserZone;
  const router = useRouter();

  useEffect(() => {
    if (intervalMs === null || use === "none") return undefined;
    // A timer, not a query's refetchInterval: one timer refetches every query on the page, at the
    // interval the reader picks or turns off in the bar. Like Query's own polling, it skips its
    // ticks while the tab is in the background.
    const timer = setInterval(() => {
      if (document.hidden) return;
      // A tick waits for the last one's reads: on a loaded server they can outlast the interval,
      // and refetching the page's finished reads beside them would keep the queue from draining.
      if (queryClient.isFetching({ type: "active" }) > 0) return;
      // invalidateQueries doesn't reject, and each query shows its own failure. A slow read, and
      // every read of a slow page, waits out five minutes of ticks; the Refresh button still
      // refetches it.
      const nowMs = Date.now();
      const page = { isSlowPage: isOnSlowPage(router) };
      void queryClient.invalidateQueries({
        predicate: (query) => isDueForLiveRefresh(query, nowMs, page),
      });
    }, intervalMs);
    return () => {
      clearInterval(timer);
    };
  }, [intervalMs, queryClient, router, use]);

  // A failed navigation renders in the route's error component.
  const handleRangeChange = (next: TimeRange) => {
    void navigate({ to: ".", search: (prev) => ({ ...prev, range: rangeSearchValue(next) }) });
  };
  const handleCompareChange = (next: Compare) => {
    void navigate({ to: ".", search: (prev) => ({ ...prev, compare: compareSearchValue(next) }) });
  };
  const handleTimeZoneChange = (next: string) => {
    const zone = next === defaultZone ? undefined : next;
    void navigate({ to: ".", search: (prev) => ({ ...prev, zone }) });
  };

  if (use === "none") return null;
  const isLive = intervalMs !== null;
  const label = rangeLabel(range, timeZone);
  return (
    <TimeRangePicker
      range={range}
      onRangeChange={handleRangeChange}
      timeZone={timeZone}
      timeZones={timeZones.data}
      onTimeZoneChange={handleTimeZoneChange}
      trigger={
        <Button
          // The short form comes last, for a phone, which shows only that.
          aria-label={`Time range: ${label}${isLive ? ", live" : ""}${staleMs === null ? "" : ", stale"}, ${shortRange}`}
          size="time-range"
          className="max-w-80 sm:min-w-0 sm:shrink"
        >
          {staleMs !== null ? (
            // The freshness line's warning, folded into the button that opens it.
            <TriangleAlertIcon aria-hidden="true" className="text-warning" />
          ) : (
            isLive && (
              <span aria-hidden="true" className="size-1.5 shrink-0 rounded-full bg-primary" />
            )
          )}
          {/* A phone keeps the short form, "7d". */}
          {range.kind === "relative" ? (
            <span className="sm:hidden">{shortRange}</span>
          ) : (
            <>
              <CalendarIcon className="min-[400px]:hidden" aria-hidden="true" />
              <span className="max-[400px]:hidden sm:hidden">{shortRange}</span>
            </>
          )}
          <span className="truncate max-sm:hidden">{label}</span>
          <ChevronDownIcon aria-hidden="true" className="max-[360px]:hidden" />
        </Button>
      }
    >
      {use === "compare" && (
        <div className="flex items-center justify-between border-t border-line pt-3 text-xs text-fg-1">
          Compare
          <CompareMenu compare={compare} onCompareChange={handleCompareChange} />
        </div>
      )}
      <div
        className={cn(
          "flex items-center justify-between text-xs text-fg-1",
          use === "range" && "border-t border-line pt-3",
        )}
      >
        Live refresh
        <PageRefresh
          isRefreshing={isRefreshing}
          staleSinceMs={staleMs}
          intervalMs={intervalMs}
          onIntervalChange={setIntervalMs}
          // Only a manual refresh owns the button. Each panel shows its own fetch failure.
          onRefresh={() => startRefresh(async () => queryClient.invalidateQueries())}
        />
      </div>
    </TimeRangePicker>
  );
}
