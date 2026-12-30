import { useQuery } from "@tanstack/react-query";
import type { StackedTimeData } from "#/components/charts/options";
import { StackedTimeChart } from "#/components/charts/stacked-time-chart";
import { Panel } from "#/components/ui/panel";
import { useHasShown } from "#/lib/has-shown";
import { chartState } from "#/lib/metric-reads";
import type { ReadAt } from "#/lib/metric-reads";
import { failureOf, panelState } from "#/lib/refresh-failure";
import { inRangePhrase } from "#/lib/time-range";
import type { TimeRange, TimeWindow } from "#/lib/time-range";
import { activityBars } from "./activity-data";
import { calendarOptions, calendarRange } from "./token-queries";

interface TokenCalendarProps {
  timeWindow: TimeWindow;
  at: ReadAt;
  /** The zone the days are cut in and named in. */
  phraseZone: string;
  isPageStale: boolean;
}

/** The fewest days the strip draws, so a new install's first day isn't one bar as wide as the panel. */
const MIN_DAYS = 14;

/**
 * `bars` from their first day with tokens, or `MIN_DAYS` before their end if that's earlier, so
 * days before scry held any draw no long empty axis.
 */
function fromFirstDay(bars: StackedTimeData): StackedTimeData {
  const firstWithTokens = bars.times.findIndex((_, index) =>
    bars.series.some((series) => (series.values[index] ?? 0) > 0),
  );
  const first = Math.min(firstWithTokens, bars.times.length - MIN_DAYS);
  if (first <= 0) return bars;
  return {
    ...bars,
    times: bars.times.slice(first),
    series: bars.series.map((series) => ({ ...series, values: series.values.slice(first) })),
  };
}

/** `range` from `startMs` when that's later than its own start. */
function startingAt(range: TimeRange, startMs: number | undefined): TimeRange {
  if (startMs === undefined || range.kind === "relative" || startMs <= range.startMs) return range;
  return range.kind === "since"
    ? { kind: "since", startMs }
    : { kind: "absolute", startMs, durationMs: range.startMs + range.durationMs - startMs };
}

/**
 * New tokens per day over the last 12 whole weeks to the range's end, from the first day with any,
 * one bar per day, so the weeks' trend, a busy day and the quiet weekends read by height in one
 * short strip; it reads once it shows.
 */
export function TokenCalendar({ timeWindow, at, phraseZone, isPageStale }: TokenCalendarProps) {
  const [ref, hasShown] = useHasShown();
  const read = useQuery({ ...calendarOptions(timeWindow, at), enabled: hasShown });
  const bars = chartState(read, (response) =>
    fromFirstDay(activityBars(response, { measure: "tokens" })),
  );
  const shownRange = startingAt(
    calendarRange(timeWindow.range, at.nowMs, phraseZone),
    bars.status === "success" ? bars.data.times[0] : undefined,
  );
  return (
    <Panel
      ref={ref}
      title="Tokens per day"
      sub={`new tokens ${inRangePhrase(shownRange, phraseZone)}`}
      subWidth="wide"
      body="padded"
      state={panelState(failureOf([read]), { isPageStale })}
    >
      <StackedTimeChart
        state={bars}
        label="New tokens by day"
        emptyMessage={`No new tokens ${inRangePhrase(shownRange, phraseZone)}`}
        unit="count"
        colorBy="accent"
        shape="bars"
        size="short"
        legend="none"
      />
    </Panel>
  );
}
