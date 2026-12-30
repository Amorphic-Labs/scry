import { cn } from "cn";
import { useEffect, useRef, useState } from "react";
import type { CSSProperties } from "react";
import { formatAxisDuration } from "#/components/charts/format";
import { spreadPosition, spreadTicksMs } from "./latency-data";
import type { SpreadScale } from "./latency-data";

/** A tick's place on the spread's scale, as a fraction of the column. */
interface TickStyle extends CSSProperties {
  "--start": string;
}

// A tick label's width in px per character at the 2xs size, and the clear space between labels.
const TICK_CHAR_PX = 6;
const TICK_GAP_PX = 8;

/**
 * The ticks of `ticks` whose labels fit `widthPx` without touching: the first starts at its place,
 * the last ends at its place and the rest centre on theirs; the last wins over a middle one.
 */
function fittingTicks<T extends { label: string; position: number }>(
  ticks: readonly T[],
  widthPx: number,
): T[] {
  const span = (tick: T, index: number): [number, number] => {
    const x = tick.position * widthPx;
    const width = tick.label.length * TICK_CHAR_PX;
    if (index === 0) return [x, x + width];
    if (index === ticks.length - 1) return [x - width, x];
    return [x - width / 2, x + width / 2];
  };
  const kept: Array<{ tick: T; end: number }> = [];
  for (const [index, tick] of ticks.entries()) {
    const [start, end] = span(tick, index);
    let isGivenWay = false;
    while (!isGivenWay && kept.length > 0 && start < (kept.at(-1)?.end ?? 0) + TICK_GAP_PX) {
      // A middle tick gives way to the last; any other later tick gives way to the kept one.
      if (index !== ticks.length - 1 || kept.length === 1) isGivenWay = true;
      else kept.pop();
    }
    if (!isGivenWay) kept.push({ tick, end });
  }
  return kept.map(({ tick }) => tick);
}

interface SpreadTicksProps {
  scale: SpreadScale | null;
}

/**
 * The spread column's header: the scale's ticks, each over its place, the first and last kept
 * inside the column, across the width its sort button leaves, dropping any label that would touch
 * another at the column's width; none until the scale is known.
 */
export function SpreadTicks({ scale }: SpreadTicksProps) {
  const [widthPx, setWidthPx] = useState(0);
  const ref = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const element = ref.current;
    if (element === null) return undefined;
    const observer = new ResizeObserver(([entry]) => setWidthPx(entry?.contentRect.width ?? 0));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  const all =
    scale === null
      ? []
      : spreadTicksMs(scale).map((tickMs) => ({
          tickMs,
          position: spreadPosition(scale, tickMs),
          label: formatAxisDuration(tickMs, tickMs),
        }));
  const ticks = widthPx === 0 ? [] : fittingTicks(all, widthPx);
  return (
    <span ref={ref} aria-hidden="true" className="relative block h-4 flex-1 text-2xs font-normal">
      {ticks.map(({ tickMs, position, label }, index) => {
        const style: TickStyle = { "--start": `${String(position * 100)}%` };
        const isFirst = all[0]?.tickMs === tickMs && index === 0;
        const isLast = all.at(-1)?.tickMs === tickMs;
        return (
          <span
            key={tickMs}
            style={style}
            className={cn(
              "absolute top-0 left-(--start) whitespace-nowrap",
              isLast && "-translate-x-full",
              !isFirst && !isLast && "-translate-x-1/2",
            )}
          >
            {label}
          </span>
        );
      })}
    </span>
  );
}
