import { cn } from "cn";
import { hierarchy, partition } from "d3-hierarchy";
import type { HierarchyRectangularNode } from "d3-hierarchy";
import { useLayoutEffect, useRef, useState } from "react";
import type { CSSProperties, ReactNode } from "react";
import { formatShare } from "#/components/charts/format";
import { CardRow, CardTitle, PointerCard, cardAnchorAt } from "#/components/ui/hover-card";
import type { CardAnchor } from "#/components/ui/hover-card";
import { Swatch } from "#/components/ui/swatch";
import {
  ROW_LINK,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { focusSeries } from "#/components/charts/legend-focus";
import { EASE_OUT, ZOOM_MS } from "./zoom-motion";
import { nodeAt, nodesOnPath, totalOf } from "./zoom-treemap";
import type { MapNode } from "./zoom-treemap";

interface ZoomSunburstProps {
  root: MapNode;
  /** The zoom path from the root, each step a node's id. */
  path: readonly string[];
  onZoom: (path: readonly string[]) => void;
  format: (value: number) => string;
  /** What the values count, such as "calls". */
  measure: string;
  /** The chart's diameter in pixels. */
  size: number;
  /** A node's fill at its depth under the focus (1 for the inner ring, 2 for the outer). */
  fill: (node: MapNode, depth: number) => string;
  /** More rows for a node's hover card, such as how its calls ended. */
  details?: (node: MapNode) => ReactNode;
  /** The legend's first column heading, naming what its rows are, such as "Kind and tool". */
  legendHeading: string;
  /** A key under the chart for the shades the legend doesn't list, such as how calls ended. */
  figureKey: ReactNode;
  /**
   * The legend's row budget, and the dialog with every row that its "+N more" rows open; without
   * it the legend lists every row.
   */
  rowLimit?: { rows: number; onShowAll: () => void };
  /** Classes for the legend's box, such as a height it scrolls within. */
  legendClassName?: string;
}

type Laid = HierarchyRectangularNode<MapNode>;

const RINGS = 2;
const GAP = 0.004;
// The share figures' slot: the widest share's width ("100%", "<1%"), right-aligned, so every
// figure ends on one edge and none is clipped by the Calls cell beside it.
const SHARE_SLOT = "flex w-9 shrink-0 justify-end";

/** A legend row: an arc, or the "+N more" row standing for the arcs under `parent` it hides. */
type LegendRow =
  | { kind: "arc"; node: Laid }
  | { kind: "more"; parent: Laid; hidden: readonly Laid[] };

/**
 * The legend's rows within `maxRows`: the inner arcs, largest first (past the budget, the rest
 * behind one "+N more" row), then their parts that have parts of their own (a kind's tools, not a
 * tool's outcomes), each arc naming its largest part before any names its second, and an arc that
 * shows some of its parts ending on a "+N more" row for the rest.
 */
export function legendRows(ring: readonly Laid[], maxRows: number): LegendRow[] {
  const arcs = ring.length > maxRows ? ring.slice(0, maxRows - 1) : ring;
  const parts = arcs.map((node) =>
    (node.children ?? []).filter((part) => part.children !== undefined),
  );
  const shown = parts.map(() => 0);
  const rowCount = () => {
    let rows = arcs.length + (arcs.length < ring.length ? 1 : 0);
    for (const [i, list] of parts.entries()) {
      const count = shown[i] ?? 0;
      rows += count + (count > 0 && count < list.length ? 1 : 0);
    }
    return rows;
  };
  // Rank by rank: once an arc can't fit its next part, no arc goes on to a later one.
  for (let rank = 0; ; rank += 1) {
    let isAdded = false;
    let isCut = false;
    for (const [i, list] of parts.entries()) {
      if (shown[i] !== rank || rank >= list.length) continue;
      shown[i] = rank + 1;
      if (rowCount() > maxRows) {
        shown[i] = rank;
        isCut = true;
      } else {
        isAdded = true;
      }
    }
    if (!isAdded || isCut) break;
  }
  const rows = arcs.flatMap((node, i): LegendRow[] => {
    const list = parts[i] ?? [];
    const count = shown[i] ?? 0;
    return [
      { kind: "arc", node },
      ...list.slice(0, count).map((part): LegendRow => ({ kind: "arc", node: part })),
      ...(count > 0 && count < list.length
        ? [{ kind: "more", parent: node, hidden: list.slice(count) } as const]
        : []),
    ];
  });
  const parent = ring[0]?.parent ?? null;
  return arcs.length < ring.length && parent !== null
    ? [...rows, { kind: "more", parent, hidden: ring.slice(arcs.length) }]
    : rows;
}

/** The SVG path of a ring segment from angle `a0` to `a1` (radians, clockwise from 12) and radius `r0` to `r1`. */
function arcPath(a0: number, a1: number, r0: number, r1: number): string {
  const large = a1 - a0 > Math.PI ? 1 : 0;
  const point = (angle: number, radius: number) =>
    `${(radius * Math.sin(angle)).toFixed(2)} ${(-radius * Math.cos(angle)).toFixed(2)}`;
  // A whole ring is two half arcs, since one arc can't start and end at the same point.
  if (a1 - a0 >= Math.PI * 2 - 1e-6) {
    return `M ${point(0, r1)} A ${r1} ${r1} 0 1 1 ${point(Math.PI, r1)} A ${r1} ${r1} 0 1 1 ${point(0, r1)} M ${point(0, r0)} A ${r0} ${r0} 0 1 0 ${point(Math.PI, r0)} A ${r0} ${r0} 0 1 0 ${point(0, r0)} Z`;
  }
  return `M ${point(a0, r1)} A ${r1} ${r1} 0 ${large} 1 ${point(a1, r1)} L ${point(a1, r0)} A ${r0} ${r0} 0 ${large} 0 ${point(a0, r0)} Z`;
}

/**
 * A zoomable sunburst (web/DESIGN.md "Charts"): the focus as the centre disc, its children as
 * the inner ring and theirs as the outer, each arc as wide as its share. Hovering an arc or a row
 * opens the shared hover card and lights that arc and row, dimming the other arcs; clicking zooms
 * into it, the centre zooms out, and so does Escape.
 * The ranked list beside it names every inner arc and the parts under each, and is the chart's
 * keyboard and screen-reader view.
 */
export function ZoomSunburst({
  root,
  path,
  onZoom,
  format,
  measure,
  size,
  fill,
  details,
  legendHeading,
  figureKey,
  rowLimit,
  legendClassName,
}: ZoomSunburstProps) {
  const chartRef = useRef<HTMLDivElement>(null);
  const layerRef = useRef<SVGGElement>(null);
  const [hovered, setHovered] = useState<{ node: MapNode; anchor: CardAnchor | null } | null>(null);
  const focus = nodeAt(root, path);
  const focusPath = nodesOnPath(root, path).map((node) => node.id);
  const key = focusPath.join("/");
  const previousFocus = useRef({ key, depth: focusPath.length });
  // The rings grow in from the arc clicked, or settle back out, unless motion is reduced.
  useLayoutEffect(() => {
    // The arc that was lit may be gone, as the one clicked to zoom is, so nothing stays dimmed.
    focusSeries(chartRef.current, null);
    const layer = layerRef.current;
    const before = previousFocus.current;
    const wasDeeper = before.depth > focusPath.length;
    const changed = before.depth !== focusPath.length;
    previousFocus.current = { key, depth: focusPath.length };
    if (layer === null || !changed) return;
    if (globalThis.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    layer.animate(
      [
        { transform: `scale(${wasDeeper ? 1.25 : 0.7})`, opacity: 0.3 },
        { transform: "none", opacity: 1 },
      ],
      { duration: ZOOM_MS, easing: EASE_OUT },
    );
  }, [key, focusPath.length]);

  const radius = size / 2;
  const tree = hierarchy<MapNode>(focus, (node) =>
    node.children?.filter((child) => totalOf(child) > 0),
  )
    .sum((node) => (node.children === undefined ? node.value : 0))
    // oxlint-disable-next-line unicorn/no-array-sort -- d3-hierarchy's in-place Node#sort, not Array#sort
    .sort((a, b) => (b.value ?? 0) - (a.value ?? 0));
  const total = tree.value ?? 0;
  const laid = total <= 0 ? null : partition<MapNode>().size([Math.PI * 2, tree.height + 1])(tree);
  // The rings are laid out 1px past the radius, so the outer arcs' 1px inset leaves them on it.
  const ringWidth = (radius + 1) / (RINGS + 1.15);
  const inner = ringWidth * 1.15;
  const radiusAt = (y: number) => (y <= 1 ? inner * y : inner + (y - 1) * ringWidth);
  const arcs = laid?.descendants().filter((node) => node.depth > 0 && node.depth <= RINGS) ?? [];
  const pathTo = (node: Laid): string[] => [
    ...focusPath,
    ...node
      .ancestors()
      .toReversed()
      .slice(1)
      .map((ancestor: Laid) => ancestor.data.id),
  ];
  // Only a node with parts zooms; a leaf, such as an outcome, has nothing under it.
  const zoomInto = (node: Laid) => {
    if (node.children !== undefined) onZoom(pathTo(node));
  };
  const zoomOut = () => {
    if (path.length > 0) onZoom(path.slice(0, -1));
  };
  // The card and the readout change only when the pointer reaches another node; the lighting is
  // CSS on data attributes, so it renders nothing.
  const hover = (node: MapNode | null, anchor: CardAnchor | null) => {
    focusSeries(chartRef.current, node?.id ?? null);
    setHovered(node === null ? null : { node, anchor });
  };
  const readout = hovered?.node ?? focus;
  const ring = laid?.children ?? [];
  const rows = legendRows(ring, rowLimit?.rows ?? Number.POSITIVE_INFINITY);
  const shareOf = (node: MapNode) => (total > 0 ? totalOf(node) / total : 0);
  // The largest arc's bar fills the track, so the bars use the column at every depth; the figure
  // beside each bar keeps its exact share.
  const barScale = ring[0] === undefined ? 1 : shareOf(ring[0].data);
  const barLength = (node: MapNode) => (barScale > 0 ? shareOf(node) / barScale : 0);

  return (
    // oxlint-disable-next-line jsx-a11y/no-static-element-interactions -- Escape zooms out from anywhere in the chart and its list
    <div
      ref={chartRef}
      // A lit legend row takes the hover tone, as when the pointer is on it.
      className="group/sunburst grid md:grid-cols-2 [&_tr[data-focused]]:bg-accent"
      onKeyDown={(event) => {
        if (event.key === "Escape" && path.length > 0) {
          event.preventDefault();
          zoomOut();
        }
      }}
    >
      {/* A figure paired with its table (web/DESIGN.md "Sections"): the figure and its key, one
          group centred in the left half against however tall the table runs. */}
      <div className="flex min-w-0 flex-col items-center justify-center gap-3 px-5 py-(--section-head-gap)">
        <svg
          width={size}
          height={size}
          viewBox={`${-radius} ${-radius} ${size} ${size}`}
          role="img"
          aria-label={`${focus.label}: ${format(total)} ${measure}`}
          className="max-w-full"
        >
          <g ref={layerRef}>
            {arcs.map((node) => (
              <path
                key={node.data.id}
                d={arcPath(
                  node.x0 + GAP,
                  Math.max(node.x0 + GAP, node.x1 - GAP),
                  radiusAt(node.y0) + 1,
                  radiusAt(node.y1) - 1,
                )}
                fill={fill(node.data, node.depth)}
                data-series={node.data.id}
                className={cn(
                  "group-data-focusing/sunburst:not-data-focused:opacity-30",
                  node.children !== undefined && "cursor-pointer",
                )}
                onPointerEnter={(event) =>
                  hover(node.data, cardAnchorAt(event.clientX, event.clientY))
                }
                onPointerLeave={() => hover(null, null)}
                onClick={() => zoomInto(node)}
              />
            ))}
          </g>
          <circle
            r={inner - 2}
            className={cn("fill-bg-3", path.length > 0 && "cursor-pointer hover:fill-accent")}
            onClick={zoomOut}
          />
          <text textAnchor="middle" className="pointer-events-none">
            <tspan x={0} dy="-0.3em" className="fill-foreground text-sm font-medium tabular-nums">
              {format(totalOf(readout))}
            </tspan>
            <tspan x={0} dy="1.4em" className="fill-muted-foreground text-2xs">
              {truncate(readout.label, 18)}
            </tspan>
            {path.length > 0 && readout === focus && (
              <tspan x={0} dy="1.4em" className="fill-primary text-2xs">
                zoom out
              </tspan>
            )}
          </text>
        </svg>
        {figureKey}
      </div>
      {/* The legend is the shared table (web/DESIGN.md "Sections"), filling the right half edge to
          edge with its header flush under the title row, as a standalone table sits: its rows carry
          the inset, hover and rules; each row's button zooms, and j, k and Enter work as in every
          table. Its share bars take the width, so each name stays beside its count; the name and
          count columns keep one width at every depth, so zooming never moves them. */}
      <div className={cn("min-w-0", legendClassName)}>
        <Table aria-label={`${focus.label} by ${measure}`}>
          <TableHeader>
            <TableRow>
              <TableHead className="w-64 max-sm:w-48">{legendHeading}</TableHead>
              <TableHead variant="numeric" className="w-20">
                {capitalized(measure)}
              </TableHead>
              <TableHead isFill inset="flush-start">
                {/* Over the figures it heads, which end on one right edge. */}
                <span className={SHARE_SLOT}>
                  <span className="shrink-0">Share</span>
                </span>
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.map((row) => {
              if (row.kind === "more") {
                const hiddenTotal = row.hidden.reduce((sum, node) => sum + (node.value ?? 0), 0);
                return (
                  <TableRow key={`more:${row.parent.data.id}`}>
                    <TableCell>
                      <button
                        type="button"
                        aria-label={`Show ${row.hidden.length} more under ${row.parent.data.label}`}
                        aria-haspopup="dialog"
                        onClick={rowLimit?.onShowAll}
                        className={cn(
                          ROW_LINK,
                          "cursor-pointer text-left text-muted-foreground",
                          // Under an arc it sits with that arc's parts; past the arcs, with them.
                          row.parent.depth > 0 && "pl-4.5",
                        )}
                      >
                        +{row.hidden.length} more
                      </button>
                    </TableCell>
                    <TableCell variant="numeric">{format(hiddenTotal)}</TableCell>
                    <ShareCell
                      share={total > 0 ? hiddenTotal / total : 0}
                      length={0}
                      color={null}
                    />
                  </TableRow>
                );
              }
              const { node } = row;
              const isPart = node.depth === 2;
              return (
                <TableRow
                  key={node.data.id}
                  data-series={node.data.id}
                  onPointerEnter={(event) =>
                    hover(node.data, cardAnchorAt(event.clientX, event.clientY))
                  }
                  onPointerLeave={() => hover(null, null)}
                >
                  <TableCell>
                    <button
                      type="button"
                      // A row that can't zoom still names its share for the keyboard.
                      aria-label={`${node.data.label}${node.data.note === undefined ? "" : `, ${node.data.note}`}: ${format(node.value ?? 0)} ${measure}, ${formatShare(shareOf(node.data))}${node.children === undefined ? "" : ". Zoom in"}`}
                      onClick={() => zoomInto(node)}
                      onFocus={() => hover(node.data, null)}
                      onBlur={() => hover(null, null)}
                      className={cn(
                        ROW_LINK,
                        // The name column's fixed width, less its cell's insets.
                        "flex max-w-56 min-w-0 items-center gap-2 text-left max-sm:max-w-40",
                        isPart ? "pl-4.5 text-fg-1" : "font-medium",
                        node.children !== undefined && "cursor-pointer",
                      )}
                    >
                      <Swatch color={fill(node.data, node.depth)} />
                      <span className="min-w-0 truncate">{node.data.label}</span>{" "}
                      {node.data.note !== undefined && (
                        <span className="shrink-0 text-xs font-normal text-muted-foreground max-lg:hidden">
                          {node.data.note}
                        </span>
                      )}
                    </button>
                  </TableCell>
                  <TableCell variant="numeric">{format(node.value ?? 0)}</TableCell>
                  <ShareCell
                    share={shareOf(node.data)}
                    length={barLength(node.data)}
                    color={fill(node.data, node.depth)}
                  />
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      </div>
      {hovered?.anchor !== null && hovered !== null && (
        <PointerCard anchor={hovered.anchor} onDismiss={() => hover(null, null)}>
          <CardTitle>{hovered.node.label}</CardTitle>
          <CardRow name={capitalized(measure)}>{format(totalOf(hovered.node))}</CardRow>
          {/* A tool's or program's name keeps its case; only the root's generic words are lowercase. */}
          <CardRow name={`Share of ${path.length === 0 ? `all ${measure}` : focus.label}`}>
            {formatShare(shareOf(hovered.node))}
          </CardRow>
          {details?.(hovered.node)}
        </PointerCard>
      )}
    </div>
  );
}

/** A share bar as long as `length` (0 to 1) of its track, in `color`. */
function ShareBar({ length, color }: { length: number; color: string }) {
  const style: BarStyle = { "--share": `${length * 100}%`, "--bar": color };
  return <span className="block h-full w-(--share) bg-(--bar)" style={style} />;
}

/** A share bar's inline style: its length and colour as custom properties its classes read. */
interface BarStyle extends CSSProperties {
  "--share": string;
  "--bar": string;
}

/**
 * A legend row's share of the focus: the figure, then a bar `length` (0 to 1) of its track in
 * `color`; null draws no bar, for a row that stands for several arcs.
 */
function ShareCell({
  share,
  length,
  color,
}: {
  share: number;
  length: number;
  color: string | null;
}) {
  return (
    <TableCell variant="chart" inset="flush-start">
      {/* A phone leaves the bar no readable length, so the figure stands alone at the edge. */}
      <span className="flex items-center justify-end gap-3">
        <span className={cn(SHARE_SLOT, "text-xs text-muted-foreground tabular-nums")}>
          <span className="shrink-0">{formatShare(share)}</span>
        </span>
        <span aria-hidden="true" className="h-2 min-w-0 flex-1 max-sm:hidden">
          {color !== null && <ShareBar length={length} color={color} />}
        </span>
      </span>
    </TableCell>
  );
}

function truncate(text: string, length: number): string {
  return text.length > length ? `${text.slice(0, length - 1)}…` : text;
}

function capitalized(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}
