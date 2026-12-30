/**
 * The heat scale (web/DESIGN.md "Colour"): eight steps of one cobalt ramp, low to high, for density
 * and duration. Class names are written out so Tailwind keeps them.
 */
export const HEAT_BG = [
  "bg-heat-1",
  "bg-heat-2",
  "bg-heat-3",
  "bg-heat-4",
  "bg-heat-5",
  "bg-heat-6",
  "bg-heat-7",
  "bg-heat-8",
] as const;

/** The step of `value` on a linear scale up to `max`, for counts such as concurrency. */
export function linearHeatStep(value: number, max: number): number {
  if (value <= 0 || max <= 0) return 0;
  return Math.min(HEAT_BG.length - 1, Math.ceil((value / max) * HEAT_BG.length) - 1);
}

/**
 * A step function by rank among `values`: each eighth of them takes one step, so a skewed spread
 * (most sessions half an hour, a few five hours) still shows its order; 0 stays step 0.
 */
export function quantileHeat(values: readonly number[]): (value: number) => number {
  const sorted = values.filter((value) => value > 0).toSorted((a, b) => a - b);
  return (value) => {
    if (value <= 0 || sorted.length === 0) return 0;
    // Binary search for the first value not below `value`, since a caller may look up every step.
    let below = 0;
    let end = sorted.length;
    while (below < end) {
      const middle = (below + end) >>> 1;
      if ((sorted[middle] ?? 0) < value) below = middle + 1;
      else end = middle;
    }
    return Math.min(HEAT_BG.length - 1, Math.floor((below / sorted.length) * HEAT_BG.length));
  };
}
