import { cn } from "cn";
import RefreshCwIcon from "lucide-react/icons/refresh-cw";
import TriangleAlertIcon from "lucide-react/icons/triangle-alert";
import { useSyncExternalStore } from "react";
import { formatClockTime } from "#/components/charts/format";
import { Spinner } from "./spinner";
import { Button } from "./button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "./dropdown-menu";

const REFRESH_OPTIONS = [
  { label: "Paused", intervalMs: null },
  { label: "Every 30 seconds", intervalMs: 30_000 },
  { label: "Every minute", intervalMs: 60_000 },
  { label: "Every 5 minutes", intervalMs: 300_000 },
] as const;

/** Re-renders its subscriber once a second, so the freshness line counts up. */
function subscribeToSeconds(onTick: () => void): () => void {
  const timer = setInterval(onTick, 1000);
  return () => {
    clearInterval(timer);
  };
}

/** The clock, whole seconds only, so every read within a second returns the same snapshot. */
function currentSecondMs(): number {
  return Math.floor(Date.now() / 1000) * 1000;
}

/** An age as the freshness line reads it: "12 s", "4 m", "2 h", "3 d". */
function ageText(ageMs: number): string {
  const seconds = Math.floor(ageMs / 1000);
  if (seconds < 60) return `${seconds} s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)} m`;
  if (seconds < 86_400) return `${Math.floor(seconds / 3600)} h`;
  return `${Math.floor(seconds / 86_400)} d`;
}

/** The freshness line's first word: a failed refresh outranks a paused one. */
function freshnessWord({ isStale, isPaused }: { isStale: boolean; isPaused: boolean }): string {
  if (isStale) return "Stale";
  return isPaused ? "Paused" : "Live";
}

interface RefreshControlProps {
  /** When the data shown was last fetched, in epoch milliseconds, or null before any fetch. */
  updatedAtMs: number | null;
  /**
   * When the oldest data a failed refresh left on screen was fetched, in epoch milliseconds, or
   * null while every refresh succeeds.
   */
  staleSinceMs: number | null;
  /** How often the app refreshes, or null while auto-refresh is paused. */
  intervalMs: number | null;
  onIntervalChange: (intervalMs: number | null) => void;
  /** Refetches now. */
  onRefresh: () => void;
  isRefreshing?: boolean;
}

/**
 * The freshness line ("● Live, 12 s ago"), which opens the auto-refresh interval's menu, and the
 * refresh button beside it. The dot pulses while auto-refresh runs
 * and greys out paused; after a failed refresh the line warns "Stale, 12:04" with the time of the
 * data still shown.
 */
export function RefreshControl({
  updatedAtMs,
  staleSinceMs,
  intervalMs,
  onIntervalChange,
  onRefresh,
  isRefreshing = false,
}: RefreshControlProps) {
  const nowMs = useSyncExternalStore(subscribeToSeconds, currentSecondMs);
  const isPaused = intervalMs === null;
  const selected = REFRESH_OPTIONS.find((option) => option.intervalMs === intervalMs);

  return (
    <div className="flex items-center pointer-coarse:gap-2">
      <DropdownMenu>
        <DropdownMenuTrigger
          render={
            // As wide as its longest line ("● Paused, 59 m ago"), so Live, Paused and Stale never
            // shift the bar; the line sits at its right end, against the refresh button.
            <Button
              variant="ghost"
              className="w-34 justify-end gap-2 pr-0.5 pl-2 font-normal text-muted-foreground"
            >
              {staleSinceMs === null ? (
                <span
                  aria-hidden="true"
                  className={cn(
                    "relative size-1.75 shrink-0 rounded-full",
                    isPaused
                      ? "bg-fg-3"
                      : "bg-primary after:absolute after:-inset-0.75 after:rounded-full after:border after:border-primary after:opacity-0 motion-safe:after:animate-live-ping",
                  )}
                />
              ) : (
                <TriangleAlertIcon aria-hidden="true" className="text-warning" />
              )}
              <span data-slot="freshness" className={cn(staleSinceMs !== null && "text-warning")}>
                <span className={cn("font-medium", staleSinceMs === null && "text-fg-1")}>
                  {freshnessWord({ isStale: staleSinceMs !== null, isPaused })}
                </span>
                {(staleSinceMs !== null || updatedAtMs !== null) && ", "}
                {/* A slot as wide as the longest age, so the controls beside it hold still as it ticks. */}
                <span className="inline-block min-w-[7ch] text-left tabular-nums">
                  {staleSinceMs !== null && formatClockTime(staleSinceMs)}
                  {staleSinceMs === null &&
                    updatedAtMs !== null &&
                    `${ageText(Math.max(0, nowMs - updatedAtMs))} ago`}
                </span>
              </span>
              <span className="sr-only">
                , auto-refresh {(selected?.label ?? "Paused").toLowerCase()}
              </span>
            </Button>
          }
        />
        <DropdownMenuContent align="end" className="w-40">
          <DropdownMenuGroup>
            <DropdownMenuLabel>Auto-refresh</DropdownMenuLabel>
            <DropdownMenuRadioGroup
              value={selected?.label ?? null}
              onValueChange={(label) => {
                const option = REFRESH_OPTIONS.find((candidate) => candidate.label === label);
                if (option !== undefined) onIntervalChange(option.intervalMs);
              }}
            >
              {REFRESH_OPTIONS.map((option) => (
                <DropdownMenuRadioItem key={option.label} value={option.label}>
                  {option.label}
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          </DropdownMenuGroup>
        </DropdownMenuContent>
      </DropdownMenu>
      <Button
        variant="ghost"
        size="icon"
        aria-label="Refresh"
        aria-busy={isRefreshing || undefined}
        onClick={onRefresh}
      >
        {/* A second press cancels the old read and starts a fresh one. */}
        {isRefreshing ? <Spinner aria-hidden="true" /> : <RefreshCwIcon aria-hidden="true" />}
      </Button>
    </div>
  );
}
