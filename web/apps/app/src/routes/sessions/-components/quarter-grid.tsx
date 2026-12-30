import { cn } from "cn";

/**
 * Gridlines at a time column's quarters, the same in every row, so a column of span bars reads as
 * one Gantt chart. Its cell holds it with `relative`.
 */
export function QuarterGrid() {
  return ["left-1/4", "left-1/2", "left-3/4"].map((left) => (
    <i key={left} aria-hidden="true" className={cn("absolute -inset-y-2 w-px bg-grid", left)} />
  ));
}
