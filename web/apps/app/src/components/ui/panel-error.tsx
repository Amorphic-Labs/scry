import { cn } from "cn";
import type { ReactNode } from "react";
import CircleXIcon from "lucide-react/icons/circle-x";
import TriangleAlertIcon from "lucide-react/icons/triangle-alert";
import { Button } from "./button";
import { InfoTip } from "./info-tip";

interface PanelErrorProps {
  /** A short plain message, such as "scry is busy. Try again in a moment." (`describeError`). */
  message: string;
  /** The raw problem or client error, for the tooltip; null or absent when there is none. */
  detail?: string | null;
  /** When the data still shown was fetched, formatted for the reader, or null when none loaded. */
  lastGoodTime: string | null;
  /** Sends the failed request again; absent when the same request can only fail the same way. */
  onRetry?: (() => void) | undefined;
  /** The retry's label; "Retry" unless the row names what it retries. */
  retryLabel?: string;
  /** More actions after the retry, such as a page's "Go to Home". */
  actions?: ReactNode;
}

/**
 * The one error row (web/DESIGN.md "States"): at a panel's padding, a 44px row with the icon, a
 * short plain message and Retry, when a retry can pass, on one centre line; the raw detail waits
 * in a tooltip. With data still shown it is a warning over stale figures that names their time;
 * without data, critical.
 */
export function PanelError({
  message,
  detail,
  lastGoodTime,
  onRetry,
  retryLabel = "Retry",
  actions,
}: PanelErrorProps) {
  const isStale = lastGoodTime !== null;
  const Icon = isStale ? TriangleAlertIcon : CircleXIcon;
  return (
    <div
      role="alert"
      className={cn(
        "flex min-h-11 flex-wrap items-center gap-2 px-5 py-2 text-sm",
        isStale ? "bg-warning-tint" : "bg-critical-tint",
      )}
    >
      <Icon
        aria-hidden="true"
        className={cn("size-3.5 shrink-0", isStale ? "text-warning" : "text-critical")}
      />
      <p className="min-w-0 flex-[1_1_12rem] text-pretty wrap-anywhere">
        {message}
        {isStale && (
          <span className="text-muted-foreground"> Showing data from {lastGoodTime}.</span>
        )}
      </p>
      {detail != null && detail !== "" && (
        <InfoTip label="Error details">
          <p className="wrap-anywhere">{detail}</p>
        </InfoTip>
      )}
      <span className="ml-auto flex flex-wrap items-center gap-2">
        {/* Filled, so its edge holds on any tint; an outline vanishes on the dark warning tint. */}
        {onRetry !== undefined && <Button onClick={onRetry}>{retryLabel}</Button>}
        {actions}
      </span>
    </div>
  );
}
