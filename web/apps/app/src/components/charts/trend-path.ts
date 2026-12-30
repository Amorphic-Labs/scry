/** How far the horizontal Bézier handles reach between neighbouring buckets, as in ECharts. */
export const TREND_SMOOTHING = 0.4;

type Coordinate = (index: number) => number;

/** Trace a line and, given a lower edge, its closed fill. Only adjacent bucket indices curve. */
export function trendPath(
  indices: readonly number[],
  x: Coordinate,
  y: Coordinate,
  { isSmooth, lower }: { isSmooth: boolean; lower?: Coordinate },
): { stroke: string; fill: string | undefined } {
  const stroke = edge(indices, x, y, { start: "M", isSmooth });
  if (lower === undefined) return { stroke, fill: undefined };
  const base = edge(indices.toReversed(), x, lower, { start: "L", isSmooth });
  return { stroke, fill: `${stroke}${base}Z` };
}

function edge(
  order: readonly number[],
  x: Coordinate,
  y: Coordinate,
  { start, isSmooth }: { start: "M" | "L"; isSmooth: boolean },
): string {
  let path = "";
  for (const [offset, index] of order.entries()) {
    const previous = order[offset - 1];
    const end = `${x(index)},${y(index)}`;
    if (previous === undefined) {
      path += start + end;
    } else if (isSmooth && Math.abs(previous - index) === 1) {
      // Horizontal handles keep the peaks at their buckets. Both edges of a stack use the
      // same fraction of each interval so the bands cannot cross.
      const handle = (x(index) - x(previous)) * TREND_SMOOTHING;
      path += `C${x(previous) + handle},${y(previous)} ${x(index) - handle},${y(index)} ${end}`;
    } else {
      path += `L${end}`;
    }
  }
  return path;
}
