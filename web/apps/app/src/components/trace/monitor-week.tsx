import type { RecentRunOutput } from "@scry/api/model";
import { cn } from "cn";
import type { CSSProperties } from "react";
import { InlineTip } from "#/components/ui/inline-tip";
import { formatAxisMoment, formatWeekdayDay } from "#/components/charts/format";
import { TimeTrack } from "#/components/trace/time-track";
import { HEAT_BG, linearHeatStep } from "#/lib/heat";
import { timeShare } from "#/lib/time-cursor";
import { DAY_MS } from "#/lib/time-range";
import type { TimeSpan } from "#/lib/time-range";
import { browserTimeZone } from "#/lib/time-zone";

const WEEK_MS = 7 * DAY_MS;

/** A mark's place on the ruler, which its `left-(--x)` and `w-(--w)` classes read; a point has no width. */
interface MarkStyle extends CSSProperties {
  "--x": string;
  "--w"?: string;
}

/** The week a monitor's history covers: the 7 × 24 hours that end at `nowMs`. */
export function weekSpan(nowMs: number): TimeSpan {
  return { startMs: nowMs - WEEK_MS, durationMs: WEEK_MS };
}

interface MonitorWeekAxisProps {
  nowMs: number;
}

/**
 * The week's ruler, for a table header over monitor timelines: a tick each day, the shared cursor
 * over it, so a moment hovered in one row lines up with every other.
 */
export function MonitorWeekAxis({ nowMs }: MonitorWeekAxisProps) {
  const span = weekSpan(nowMs);
  const { startMs } = span;
  const ticks = Array.from({ length: 7 }, (_, index) => startMs + (index + 1) * DAY_MS);
  return (
    <TimeTrack span={span} className="h-8">
      {/* The last day's tick gives its room to "now". */}
      {ticks.slice(0, -2).map((tick, index) => {
        const style: MarkStyle = { "--x": `${String(timeShare(tick, startMs, nowMs) * 100)}%` };
        return (
          <span
            key={tick}
            className="absolute inset-y-1.5 left-(--x) flex items-end border-l border-axis pl-1 text-2xs font-normal text-muted-foreground"
            style={style}
          >
            {/* Days back from now, since the history's days end at now, not at midnight. */}
            {6 - index} d
          </span>
        );
      })}
      <span className="absolute inset-y-1.5 right-0 flex items-end text-2xs font-normal text-muted-foreground">
        now
      </span>
    </TimeTrack>
  );
}

interface MonitorWeekProps {
  /** Firings in each of the 7 days, oldest first, each the 24 hours ending that many days ago. */
  counts: readonly number[];
  /** Its latest runs, newest first. */
  runs: readonly RecentRunOutput[];
  nowMs: number;
  /** The most firings any monitor on the page had in a day, which the heat scale tops out at. */
  peak: number;
  /** Whether the week's count follows the strip; off where a column beside it holds the count. */
  hasCount?: boolean;
}

/**
 * A monitor's week as spans on the page's week ruler: each day a cell shaded on the heat scale by
 * its firings, its latest runs as marks at the time each was due, drawn by what it found.
 */
export function MonitorWeek({ counts, runs, nowMs, peak, hasCount = true }: MonitorWeekProps) {
  const span = weekSpan(nowMs);
  const { startMs } = span;
  const total = counts.reduce((sum, count) => sum + count, 0);
  const crossed = runs.filter((run) => run.outcome.kind === "crossing").length;
  const failed = runs.filter((run) => run.outcome.kind === "failed").length;
  const zone = browserTimeZone();
  return (
    <div className="flex items-center gap-3">
      {/* The cursor runs to the 32px row's edges, so stacked rows draw one unbroken line. */}
      <TimeTrack span={span} className="h-5 min-w-0 flex-1" cursorClassName="-inset-y-1.5">
        <span className="sr-only">
          {total} firings in 7 days; {runs.length} recent runs, {crossed} crossed, {failed} failed
        </span>
        {counts.map((count, index) => {
          const style: MarkStyle = {
            "--x": `calc(${String((index / counts.length) * 100)}% + 1px)`,
            "--w": `calc(${String(100 / counts.length)}% - 2px)`,
          };
          return (
            <InlineTip
              // oxlint-disable-next-line react/no-array-index-key -- a day's position is its identity
              key={index}
              // Name each 24 hours for the calendar day that holds most of them.
              tip={`${formatWeekdayDay(startMs + (index + 0.5) * DAY_MS, zone)} · ${count === 1 ? "1 firing" : `${count} firings`}`}
            >
              <span
                aria-hidden="true"
                className="absolute inset-y-0 left-(--x) flex w-(--w) items-center"
                style={style}
              >
                {/* Even a quiet day's hairline can be hovered anywhere in its column. */}
                <span
                  className={cn(
                    "w-full",
                    count === 0 ? "h-px bg-line" : cn("h-2", HEAT_BG[linearHeatStep(count, peak)]),
                  )}
                />
              </span>
            </InlineTip>
          );
        })}
        {runs.map((run) => {
          const atMs = Date.parse(run.scheduled_at);
          if (atMs < startMs) return null;
          const style: MarkStyle = { "--x": `${String(timeShare(atMs, startMs, nowMs) * 100)}%` };
          return (
            <InlineTip
              key={run.scheduled_at}
              tip={`${run.outcome.kind.replace("_", " ")} at ${formatAxisMoment(atMs, WEEK_MS)}`}
            >
              <span
                aria-hidden="true"
                className={cn("absolute inset-y-0 left-(--x) w-0.5 -translate-x-1/2", runMark(run))}
                style={style}
              />
            </InlineTip>
          );
        })}
      </TimeTrack>
      {hasCount && (
        <InlineTip tip={`${total} ${total === 1 ? "firing" : "firings"} in 7 days`}>
          <span aria-hidden="true" className="w-6 shrink-0 text-right text-xs text-fg-1">
            {total}
          </span>
        </InlineTip>
      )}
    </div>
  );
}

function runMark(run: RecentRunOutput): string {
  const { outcome } = run;
  switch (outcome.kind) {
    case "ok":
      return "bg-fg-3";
    case "crossing":
      return outcome.severity === "critical" ? "bg-critical" : "bg-warning";
    case "no_data":
      return "bg-transparent ring-1 ring-fg-3";
    case "failed":
      return "w-1 bg-critical";
    default: {
      const unknown: never = outcome;
      throw new Error(`unhandled run outcome ${JSON.stringify(unknown)}`);
    }
  }
}
