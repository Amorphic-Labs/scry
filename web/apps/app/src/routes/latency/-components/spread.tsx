import { cn } from "cn";
import type { CSSProperties } from "react";
import { formatDuration } from "#/components/charts/format";
import { TruncatedText } from "#/components/ui/truncated-text";
import { CardRow } from "#/components/ui/hover-card";
import { PHONE_HIDDEN } from "#/components/ui/sortable-table";
import { SORT_ARROW_ROOM } from "#/components/ui/table";
import { spreadPosition } from "./latency-data";
import type { Percentiles, SpreadScale } from "./latency-data";
import type { RowColumn } from "./row-table";
import { SpreadTicks } from "./spread-ticks";

/** A spread mark's place on its track, as fractions of the track, and its model's color. */
interface SpreadMarkStyle extends CSSProperties {
  "--start": string;
  "--width": string;
  "--fill": string;
}

/** A mark of a spread from `startMs` to `endMs` on `scale`, at least 2px wide, in `fill`. */
function SpreadMark({
  scale,
  startMs,
  endMs,
  fill,
  className,
}: {
  scale: SpreadScale;
  startMs: number;
  endMs: number;
  fill: string;
  className: string;
}) {
  const start = spreadPosition(scale, startMs);
  const style: SpreadMarkStyle = {
    "--start": `${String(start * 100)}%`,
    "--width": `max(2px, ${String((spreadPosition(scale, endMs) - start) * 100)}%)`,
    "--fill": fill,
  };
  return (
    <i style={style} className={cn("absolute left-(--start) w-(--width) bg-(--fill)", className)} />
  );
}

interface SpreadProps {
  percentiles: Percentiles;
  scale: SpreadScale;
  fill: string;
}

/**
 * A spread on the shared log `scale` (web/DESIGN.md "Charts"): a dot at p50 in `fill`, a tick at
 * p95, and a hairline between them; nothing without both. The values are read out beside it, so
 * it is hidden from screen readers.
 */
export function Spread({ percentiles: { p50, p95 }, scale, fill }: SpreadProps) {
  if (p50 === null || p95 === null) return null;
  return (
    <TruncatedText
      className="relative z-1 h-4 flex-1 overflow-visible"
      tip={
        <>
          <CardRow name="p50, the dot">{formatDuration(p50)}</CardRow>
          <CardRow name="p95, the tick">{formatDuration(p95)}</CardRow>
        </>
      }
    >
      <span aria-hidden="true" className="relative block h-4">
        <SpreadMark
          scale={scale}
          startMs={p50}
          endMs={p95}
          fill="var(--neutral-3)"
          className="top-row-centre h-px"
        />
        <SpreadMark
          scale={scale}
          startMs={p95}
          endMs={p95}
          fill="var(--foreground)"
          className="top-0.5 h-3 w-px! -translate-x-1/2"
        />
        <SpreadMark
          scale={scale}
          startMs={p50}
          endMs={p50}
          fill={fill}
          className="top-1 size-2! -translate-x-1/2 rounded-full"
        />
      </span>
    </TruncatedText>
  );
}
/**
 * The fixed widths of the columns around a spread, the same in the harness and model tables, so
 * their plots start and end at one x: the name and count before it, and the numbers after it. The
 * plot takes the rest, and the numbers pack right after it.
 */
export const SPREAD_LEAD = {
  name: "w-48 sm:@max-[68rem]:w-36",
  count: "w-28 sm:@max-[68rem]:w-20",
} as const;
export const SPREAD_TAIL = {
  percentile: "w-20",
  change: "w-28",
  otherP95: "w-28",
  speed: "w-30",
  slow: "w-32",
} as const;

/**
 * A column of each row's spread on `scale` in its `fill`, under the scale's ticks, sorted by p50;
 * the marks draw once the scale is known.
 */
export function spreadColumn<TRow>(
  scale: SpreadScale | null,
  percentiles: (row: TRow) => Percentiles,
  fill: (row: TRow) => string,
): RowColumn<TRow> {
  return {
    key: "spread",
    label: "Spread, p50 to p95",
    heading: <SpreadTicks scale={scale} />,
    isNumeric: false,
    isChart: true,
    // The fill column: with the columns around it fixed (`SPREAD_LEAD`, `SPREAD_TAIL`), the plot
    // sits at the same x in the harness and model tables.
    className: PHONE_HIDDEN,
    isFill: true,
    cell: (row) =>
      scale === null ? null : (
        // The track leaves the room the header's sort arrow takes right of its ticks, so each
        // mark sits under its place on the scale.
        <span className="flex">
          <Spread percentiles={percentiles(row)} scale={scale} fill={fill(row)} />
          <span className={SORT_ARROW_ROOM} />
        </span>
      ),
    sortValue: (row) => percentiles(row).p50,
  };
}
