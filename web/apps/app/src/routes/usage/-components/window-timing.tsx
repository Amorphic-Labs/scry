import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { InlineTip } from "#/components/ui/inline-tip";
import { useRowTooltip } from "#/components/ui/row-tooltip";
import { waitText } from "./quota-data";
import type { WindowMeter } from "./quota-data";

interface WindowTimingProps {
  weekdayClock: Intl.DateTimeFormat;
  name: string;
  meter: WindowMeter;
  openedMs: number | null;
  resetMs: number | null;
  nowMs: number;
}

/** Keep both clocks available on row focus when the narrow table shows only time remaining. */
export function WindowTiming({
  weekdayClock,
  name,
  meter,
  openedMs,
  resetMs,
  nowMs,
}: WindowTimingProps) {
  const row = useRowTooltip();
  return (
    <InlineTip
      row={row}
      tip={
        <>
          <CardTitle>{name}</CardTitle>
          {openedMs !== null && <CardRow name="Opened">{weekdayClock.format(openedMs)}</CardRow>}
          <CardRow name="Resets">{meter.resetLabel ?? "unknown"}</CardRow>
          <CardRow name="Outlook">{meter.outlook}</CardRow>
        </>
      }
    >
      <span className="block truncate text-muted-foreground @max-[31rem]:text-right @max-[31rem]:text-foreground">
        {resetMs === null ? (
          "unknown"
        ) : (
          <>
            <span className="inline-block w-16 text-foreground @max-[31rem]:hidden">
              {weekdayClock.format(resetMs)}
            </span>
            in {waitText(resetMs - nowMs)}
          </>
        )}
      </span>
    </InlineTip>
  );
}
