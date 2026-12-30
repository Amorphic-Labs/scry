import type { TimelineStepOutput } from "@scry/api/model";
import { spanFraction, stepSpanMs, stepTiming, treeRows } from "./session-steps";
import type { Span } from "./session-steps";

/** The overview strip's most lanes; deeper steps draw in the last. */
export const OVERVIEW_LANE_MAX = 4;

/** How many columns a lane of the overview strip splits the session into. */
export const OVERVIEW_COLUMNS = 400;

/**
 * The steps of each lane of the overview strip, its first lane at the top of the tree: a step's lane
 * is its depth in `children`, and each lane keeps the API's order.
 */
export function overviewLanes(
  steps: readonly TimelineStepOutput[],
  children: ReadonlyMap<string | null, readonly TimelineStepOutput[]>,
): TimelineStepOutput[][] {
  const depths = new Map(
    treeRows(children, new Set()).map((row) => [row.step.id, row.depth] as const),
  );
  const lanes: TimelineStepOutput[][] = [];
  for (const step of steps) {
    const lane = Math.min(OVERVIEW_LANE_MAX - 1, depths.get(step.id) ?? 0);
    while (lanes.length <= lane) lanes.push([]);
    lanes[lane]?.push(step);
  }
  return lanes;
}

/** What a stretch of a lane draws in. */
export interface LaneFill {
  /** The class that colors it. */
  readonly className: string;
  /** A color the class reads as `--fill`, such as a model's; empty where the class alone colors it. */
  readonly color: string;
}

/** Columns of a lane, from `start` up to `end`, excluded. */
interface ColumnRange {
  readonly start: number;
  readonly end: number;
}

/** A stretch of a lane drawn in one fill. */
export interface LaneRun extends ColumnRange {
  readonly fill: LaneFill;
}

/**
 * The columns `step` paints span its displayed interval, or just its completion point. A step
 * with no end recorded, or shorter than a column, still takes its column, and one that starts at the
 * span's end takes the last.
 */
function paintedColumns(
  step: TimelineStepOutput,
  span: Span,
  runningUntilMs: number | null,
): ColumnRange {
  const column = (ms: number) => spanFraction(span, ms) * OVERVIEW_COLUMNS;
  const timing = stepTiming(step, runningUntilMs);
  const start = Math.min(OVERVIEW_COLUMNS - 1, Math.max(0, Math.floor(column(timing.atMs))));
  const end = Math.min(
    OVERVIEW_COLUMNS,
    Math.max(start + 1, Math.ceil(column(timing.atMs + stepSpanMs(timing)))),
  );
  return { start, end };
}

/** A lane's steps in the order the strip paints them: failed steps last, so a failure always shows. */
function paintOrder(steps: readonly TimelineStepOutput[]): TimelineStepOutput[] {
  return [
    ...steps.filter((step) => step.status !== "error"),
    ...steps.filter((step) => step.status === "error"),
  ];
}

/**
 * A lane's steps as runs of columns, so a lane of thousands of steps draws at most one mark per
 * column. A column takes the fill of the last step over it in `paintOrder`. `fillOf` gives a step's
 * fill.
 */
export function laneRuns(
  steps: readonly TimelineStepOutput[],
  span: Span,
  runningUntilMs: number | null,
  fillOf: (step: TimelineStepOutput) => LaneFill,
): LaneRun[] {
  const columns: Array<LaneFill | null> = Array.from({ length: OVERVIEW_COLUMNS }, () => null);
  for (const step of paintOrder(steps)) {
    const { start, end } = paintedColumns(step, span, runningUntilMs);
    const fill = fillOf(step);
    for (let index = start; index < end; index += 1) columns[index] = fill;
  }
  const runs: LaneRun[] = [];
  for (const [index, fill] of columns.entries()) {
    const last = runs.at(-1);
    if (fill === null) continue;
    if (
      last !== undefined &&
      last.end === index &&
      last.fill.className === fill.className &&
      last.fill.color === fill.color
    ) {
      runs[runs.length - 1] = { ...last, end: index + 1 };
    } else {
      runs.push({ start: index, end: index + 1, fill });
    }
  }
  return runs;
}

/**
 * The step of `lane` a click at `atMs` jumps to: the one whose fill `laneRuns` draws in the column
 * the click lands in, else the nearest displayed interval or point. Undefined for an empty lane.
 */
export function stepAt(
  lane: readonly TimelineStepOutput[],
  span: Span,
  atMs: number,
  runningUntilMs: number | null,
): TimelineStepOutput | undefined {
  const column = Math.min(
    OVERVIEW_COLUMNS - 1,
    Math.max(0, Math.floor(spanFraction(span, atMs) * OVERVIEW_COLUMNS)),
  );
  let drawn: TimelineStepOutput | undefined;
  for (const step of paintOrder(lane)) {
    const { start, end } = paintedColumns(step, span, runningUntilMs);
    if (start <= column && column < end) drawn = step;
  }
  if (drawn !== undefined) return drawn;
  const distance = (step: TimelineStepOutput) => {
    const timing = stepTiming(step, runningUntilMs);
    return Math.max(timing.atMs - atMs, atMs - timing.atMs - stepSpanMs(timing));
  };
  let nearest: TimelineStepOutput | undefined;
  for (const step of lane) {
    if (nearest === undefined || distance(step) < distance(nearest)) nearest = step;
  }
  return nearest;
}
