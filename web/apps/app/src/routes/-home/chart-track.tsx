import { cn } from "cn";
import { useState } from "react";
import type { CSSProperties } from "react";

/** The plot's height, which its `h-(--plot)` class reads. */
export interface PlotStyle extends CSSProperties {
  "--plot": string;
}

/** A mark's height in the plot, which its `bottom-(--y)` class reads. */
export interface GridStyle extends CSSProperties {
  "--y": string;
}

/**
 * The series a chart's key has hidden, by key, and a switch for one: hidden ones show again, shown
 * ones hide.
 */
export function useHiddenSeries(): [ReadonlySet<string>, (key: string) => void] {
  const [hidden, setHidden] = useState<ReadonlySet<string>>(new Set());
  const toggle = (key: string) => {
    const next = new Set(hidden);
    if (next.has(key)) next.delete(key);
    else next.add(key);
    setHidden(next);
  };
  return [hidden, toggle];
}

/**
 * A gridline at `tick` on a plot that reaches `yMax`, with `label` left of the plot, in the gutter,
 * clear of the key's values and fitting any width. The axis at 0 has no label.
 */
export function GridLine({ tick, yMax, label }: { tick: number; yMax: number; label: string }) {
  const grid: GridStyle = { "--y": `${String((tick / yMax) * 100)}%` };
  return (
    <span
      aria-hidden="true"
      className={cn("absolute inset-x-0 bottom-(--y) h-px", tick === 0 ? "bg-axis" : "bg-grid")}
      style={grid}
    >
      {tick > 0 && (
        <span className="pointer-events-none absolute -top-2 left-0 -translate-x-full pr-1.5 text-2xs text-muted-foreground tabular-nums max-sm:top-auto max-sm:bottom-px max-sm:z-2 max-sm:translate-x-0 max-sm:pr-0 max-sm:axis-label-halo">
          {label}
        </span>
      )}
    </span>
  );
}
