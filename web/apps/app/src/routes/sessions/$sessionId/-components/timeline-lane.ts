import type { CSSProperties } from "react";

/** The fixed desktop label column, shared by the overview, tracks and rows. */
export const LABEL_COLUMN =
  "flex min-w-0 shrink-0 basis-3/5 items-center min-[1101px]:basis-105 min-[1101px]:group-data-[view=flame]/trace:basis-48";

/** The time lane of a timeline row, beside its label column. */
export const LANE_COLUMN = "relative mr-5 min-w-0 flex-1";

/** A place on the time lane, as a percentage of the session's span. */
export interface LaneStyle extends CSSProperties {
  "--at": string;
}

/** A fraction of the lane, as a CSS percentage. */
export function percent(fraction: number): string {
  return `${String(fraction * 100)}%`;
}
