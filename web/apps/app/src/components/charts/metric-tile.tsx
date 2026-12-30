import { useLayoutEffect, useRef, useState } from "react";
import type { CSSProperties, ComponentProps, ReactNode } from "react";
import { Skeleton } from "#/components/ui/skeleton";
import { FigureNumber } from "./figure-number";

/** A caveat that holds now, in plain words, with what the reader can do about it (`WarningTip`). */
export interface FigureWarning {
  readonly message: string;
  readonly action?: ReactNode;
}

/**
 * A tile's trend row: 24px under the reading, 8px clear of it, edge to edge across the tile and
 * flush on its bottom border, as the session header's Spent spark is; at the tile's foot, so a
 * taller sibling never lifts it. Its room stays while it loads and while the selected tab hides
 * it, so nothing moves.
 */
export const TREND_CLASS =
  "-mx-5 mt-auto flex h-8 min-w-0 pt-2 group-aria-selected:invisible max-sm:-mx-3";

// One headline metric's tile, the same on every page (web/DESIGN.md "Charts"): its label with the
// info icon, then its value with the change or a note on one line, then its trend. `FigureTabs`
// draws it as a tab ("large graph": selecting it drives the chart below); `MetricTile` draws it as
// a preview, its trend opening a popover.

/** A tile's frame: its border, card background and side padding. */
export const METRIC_TILE_CLASS =
  "group relative flex min-w-0 flex-col border-t border-l border-line bg-card px-5 pt-3 text-left max-sm:px-3";
/** A tile's label row: its label, then its info and warning icons. */
export const METRIC_LABEL_CLASS = "flex h-6 items-center gap-1.5 text-xs/4.5 text-muted-foreground";
/** A tile's reading: the value and its change never shrink; only a note gives way, cut short. */
export const METRIC_READING_CLASS =
  "flex items-baseline gap-x-2 whitespace-nowrap max-sm:flex-col max-sm:[&>[data-slot=figure-note]]:max-w-full [&>:not([data-slot=figure-note])]:shrink-0";

// Allow 14rem per tile where that keeps a full strip on one line. When wrapping, leave 16rem
// for a long reading such as Latency's output speed. The measured content always wins.
const TILE_WIDTH_MIN = 256;
const SINGLE_ROW_MIN = 224;
// The narrow floor goes with the stacked reading below sm. A scrollbar can make the row
// narrower than 640px while the viewport still uses side-by-side readings.
const PHONE_ROW_WIDTH = 640;
const PHONE_TILE_WIDTH_MIN = 150;

/** The narrowest a tile gets at this viewport width. */
export function tileWidthMin(viewportWidth: number): number {
  return viewportWidth < PHONE_ROW_WIDTH ? PHONE_TILE_WIDTH_MIN : TILE_WIDTH_MIN;
}

/** The width `line`'s parts take side by side, a note left out, since it gives way. */
function lineWidth(line: Element | null): number {
  if (line === null) return 0;
  const parts = [...line.children].filter(
    (part) =>
      part.getAttribute("data-slot") !== "figure-note" && !part.classList.contains("sr-only"),
  );
  const style = getComputedStyle(line);
  const widths = parts.map((part) => part.getBoundingClientRect().width);
  if (style.flexDirection === "column") return Math.max(0, ...widths);
  const gap = Number.parseFloat(style.columnGap) || 0;
  return widths.reduce((sum, width) => sum + width, 0) + gap * Math.max(0, parts.length - 1);
}

/**
 * How many columns `row`'s tiles take: as many as fit with each as wide as the widest tile's label
 * or reading and its sides, evened out across rows, so six tiles that fit four to a row sit three
 * and three.
 */
function tileColumns(row: HTMLElement): number {
  const tiles = [...row.querySelectorAll<HTMLElement>(':scope > [data-slot="metric-tile"]')];
  const widths = tiles.map((tile) => {
    const style = getComputedStyle(tile);
    const borders = tile.offsetWidth - tile.clientWidth;
    const padding =
      (Number.parseFloat(style.paddingLeft) || 0) + (Number.parseFloat(style.paddingRight) || 0);
    const label = tile.querySelector('[data-slot="metric-label"]');
    const reading = tile.querySelector('[data-slot="metric-value"]');
    return Math.max(lineWidth(label), lineWidth(reading)) + padding + borders;
  });
  const minWidth = tileWidthMin(window.innerWidth);
  const singleRowWidth = Math.max(Math.min(minWidth, SINGLE_ROW_MIN), ...widths);
  if (singleRowWidth * tiles.length <= row.clientWidth) return tiles.length;
  const tileWidth = Math.max(minWidth, ...widths);
  const fit = Math.max(1, Math.min(tiles.length, Math.floor(row.clientWidth / tileWidth)));
  return Math.ceil(tiles.length / Math.ceil(tiles.length / fit));
}

/** The column count `tile-row` reads. */
interface TileColumnsStyle extends CSSProperties {
  "--tile-columns": string;
}

/**
 * A row of equal headline tiles that fill each line, wrapping to fewer tiles per row where they
 * don't fit, so a tile's text never shrinks or gets cut (web/DESIGN.md "Charts").
 */
export function MetricTileRow(props: Omit<ComponentProps<"div">, "ref" | "className" | "style">) {
  const rowRef = useRef<HTMLDivElement>(null);
  const [columns, setColumns] = useState(1);
  // On mount, on every resize, and when a tile's text changes, since a figure arriving widens its
  // tile without resizing the row; never on a render that changed neither, as reading the tiles'
  // widths forces a layout. A layout effect, so the first paint already has the columns.
  useLayoutEffect(() => {
    const row = rowRef.current;
    if (row === null) return undefined;
    const measure = () => setColumns(tileColumns(row));
    measure();
    const resizes = new ResizeObserver(measure);
    resizes.observe(row);
    // Several panels can finish in the same frame. Read layout once after their DOM writes.
    let frame = 0;
    const edits = new MutationObserver(() => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(measure);
    });
    edits.observe(row, { childList: true, subtree: true, characterData: true });
    return () => {
      resizes.disconnect();
      edits.disconnect();
      cancelAnimationFrame(frame);
    };
  }, []);
  const tileColumnsStyle: TileColumnsStyle = { "--tile-columns": String(columns) };
  return (
    // Each tile draws a seam on its left and top; the row hangs 1px up and left into this clip, so
    // only the seams between tiles show.
    <div className="overflow-clip">
      <div
        ref={rowRef}
        {...props}
        className="-mt-px -ml-px flex tile-row flex-wrap"
        style={tileColumnsStyle}
      />
    </div>
  );
}

export interface MetricTileProps {
  label: string;
  info: ReactNode;
  value: string | null;
  trend: ReactNode;
}

/** A headline with a trend preview. A null value reserves space while the reading loads. */
export function MetricTile({ label, info, value, trend }: MetricTileProps) {
  return (
    <div data-slot="metric-tile" className={METRIC_TILE_CLASS}>
      <span data-slot="metric-label" className={METRIC_LABEL_CLASS}>
        <span className="shrink-0">{label}</span>
        {info}
      </span>
      {value === null ? (
        <Skeleton className="my-0.5 h-6.5 w-24" />
      ) : (
        <span data-slot="metric-value" className={METRIC_READING_CLASS}>
          <FigureNumber text={value} isStale={false} />
        </span>
      )}
      {/* Kept without a trend, so the tile is as tall as its siblings. */}
      <span data-slot="metric-trend" className={TREND_CLASS}>
        {trend}
      </span>
    </div>
  );
}
