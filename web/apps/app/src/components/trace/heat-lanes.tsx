import { cn } from "cn";
import { useState } from "react";
import type { CSSProperties, ReactNode } from "react";
import { TimeTrack } from "#/components/trace/time-track";
import { timeShare } from "#/lib/time-cursor";
import type { TimeSpan } from "#/lib/time-range";

/** A bar's place and height, which its `left-(--x)`, `w-(--w)` and `h-(--h)` classes read. */
interface BarStyle extends CSSProperties {
  "--x": string;
  "--w": string;
  "--h": string;
}

// Each lane tone's one fill, written out so Tailwind keeps them.
const TONE_BAR = {
  heat: "bg-series-1",
  critical: "bg-critical",
  warning: "bg-warning",
} as const;

/** One cell of a lane: a bucket of time, its bar's height, and what the readout says of it. */
interface HeatCell {
  readonly startMs: number;
  readonly endMs: number;
  /** The bar's height as a share of the lane's, 0 to 1, from its count on a scale every lane shares. */
  readonly share: number;
  /** The readout line while the cell is hovered or focused. */
  readonly text: string;
  /** Marks the cell with a dot, the cue that doesn't rest on colour (the slowest, the worst). */
  readonly isMarked?: boolean;
}

/** One lane: its name in the gutter and its cells on the page's ruler. */
export interface HeatLane {
  readonly id: string;
  /** The gutter's content: a name, a logo, a link. */
  readonly label: ReactNode;
  /** A figure at the gutter's right end, such as the lane's calls. */
  readonly aside?: ReactNode;
  readonly cells: readonly HeatCell[];
  /**
   * The bars' fill: `critical` and `warning` in their state's hue, so a failure never reads as a
   * cool, healthy color; `heat` in the first series color.
   */
  readonly tone?: "heat" | "critical" | "warning";
}

/** A strip of bars over the lanes, one per bucket, as tall as its share of the busiest. */
interface MarginalStrip {
  readonly label: string;
  readonly bars: ReadonlyArray<{ startMs: number; endMs: number; value: number; text: string }>;
}

interface HeatLanesProps {
  /** The lanes' text alternative: what it shows and its notable cells. */
  summary: string;
  lanes: readonly HeatLane[];
  /** The window the lanes span: `startMs` plus `durationMs`, end excluded. */
  span: TimeSpan;
  marginal?: MarginalStrip | undefined;
  /** The scale's key, at the foot's left. */
  legend: ReactNode;
  /** A row after the lanes, such as a "Show all" button, before the key. */
  more?: ReactNode;
}

/**
 * Lanes of time buckets on the page's ruler, each a bar whose height carries its count on a scale
 * the lanes share, as a failure timeline: the gutter keeps the ruler's width, so a cell sits
 * under the tick of its time, and the shared cursor crosses every lane. Hovering a cell reads it
 * out at the foot.
 */
export function HeatLanes({ summary, lanes, span, marginal, legend, more }: HeatLanesProps) {
  const [readout, setReadout] = useState<string | null>(null);
  const { startMs } = span;
  const endMs = startMs + span.durationMs;
  const place = (from: number, to: number) => {
    const left = timeShare(from, startMs, endMs);
    const right = timeShare(to, startMs, endMs);
    return {
      x: `${String(left * 100)}%`,
      w: `max(2px, calc(${String((right - left) * 100)}% - 1px))`,
    };
  };
  const peak = Math.max(0, ...(marginal?.bars.map((bar) => bar.value) ?? []));
  return (
    <div className="flex flex-col">
      {/* oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- no form for a <fieldset>; a group names the lanes and, unlike role=img, keeps their links reachable */}
      <div role="group" aria-label={summary} className="flex flex-col">
        {marginal !== undefined && (
          <div className="grid grid-cols-gutter pr-5 max-sm:grid-cols-1">
            <div className="flex items-end justify-between pr-3 pb-1 pl-5 text-2xs text-muted-foreground max-sm:hidden">
              <span>{marginal.label}</span>
              <span>peak {peak.toLocaleString()}</span>
            </div>
            <TimeTrack span={span} className="h-8">
              {marginal.bars.map((bar) => {
                const { x, w } = place(bar.startMs, bar.endMs);
                const barStyle: BarStyle = {
                  "--x": x,
                  "--w": w,
                  "--h": peak === 0 ? "0%" : `${String(Math.max(4, (bar.value / peak) * 100))}%`,
                };
                return (
                  <span
                    key={bar.startMs}
                    className="absolute bottom-0 left-(--x) h-(--h) w-(--w) bg-neutral-3 hover:bg-foreground"
                    style={barStyle}
                    onPointerEnter={() => setReadout(bar.text)}
                    onPointerLeave={() => setReadout(null)}
                  />
                );
              })}
            </TimeTrack>
          </div>
        )}
        {lanes.map((lane) => (
          <div key={lane.id} className="row-rule grid grid-cols-gutter pr-5 max-sm:grid-cols-1">
            <div className="flex h-8 min-w-0 items-center gap-1.5 pr-3 pl-5 text-xs text-fg-1 max-sm:h-5">
              {lane.label}
              {lane.aside !== undefined && (
                <span className="ml-auto shrink-0 text-2xs text-muted-foreground">
                  {lane.aside}
                </span>
              )}
            </div>
            <TimeTrack span={span} className="h-8">
              {lane.cells.map((cell) => {
                // A bar in its state's one hue whose height carries the count, from the lane's
                // floor to 3px under the rule above; at least 6px, so one failure reads as a block.
                const { x, w } = place(cell.startMs, cell.endMs);
                const cellStyle: BarStyle = {
                  "--x": x,
                  "--w": w,
                  "--h": `max(6px, calc(${String(cell.share)} * (100% - 3px)))`,
                };
                return (
                  <span
                    key={cell.startMs}
                    className={cn(
                      "absolute bottom-0 left-(--x) grid h-(--h) w-(--w) place-items-start justify-center pt-0.5 hover:outline-1 hover:outline-foreground",
                      TONE_BAR[lane.tone ?? "heat"],
                    )}
                    style={cellStyle}
                    onPointerEnter={() => setReadout(cell.text)}
                    onPointerLeave={() => setReadout(null)}
                  >
                    {cell.isMarked === true && (
                      <span className="size-1 rounded-full bg-background" />
                    )}
                  </span>
                );
              })}
            </TimeTrack>
          </div>
        ))}
      </div>
      {more}
      {/* The key closes the section 16px over its foot, as a chart's axis labels do. */}
      <div className="flex flex-wrap items-center gap-x-4 gap-y-1 px-5 pt-2 pb-4 text-2xs text-muted-foreground">
        {legend}
        <p
          aria-live="polite"
          className="ml-auto min-w-0 truncate text-xs text-fg-1 max-sm:ml-0 max-sm:w-full"
        >
          {readout}
        </p>
      </div>
    </div>
  );
}
