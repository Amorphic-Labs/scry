import { sankey, sankeyJustify, sankeyLinkHorizontal } from "d3-sankey";
import type { SankeyLink, SankeyNode } from "d3-sankey";
import { useState } from "react";
import type { CSSProperties } from "react";
import { useBoxWidth } from "#/lib/box-width";

export interface FlowNode {
  readonly id: string;
  readonly label: string;
  /** A CSS colour, such as `var(--tok-read)`. */
  readonly color: string;
  /** Hatched and grey, such as billing unknown. */
  readonly isRemainder?: boolean;
}

export interface FlowLink {
  readonly source: string;
  readonly target: string;
  readonly value: number;
  /** The link's colour; its source node's when absent. */
  readonly color?: string;
}

interface FlowSankeyProps {
  nodes: readonly FlowNode[];
  links: readonly FlowLink[];
  format: (value: number) => string;
  /** The flows' unit for screen readers, such as "tokens". */
  measure: string;
  /** Each column's name, outermost first, for the key a phone shows in place of labels. */
  columns?: readonly string[];
  height: number;
  /** The node whose flows stay lit; the rest fade. */
  focusId: string | null;
  onFocus: (id: string | null) => void;
}

type Node = SankeyNode<FlowNode, FlowLink>;

/** A node's label: its name and value as they fit, and its centre's y once spread. */
interface NodeLabel {
  readonly name: string | null;
  readonly value: string | null;
  readonly isStacked: boolean;
  readonly y: number;
}
type Link = SankeyLink<FlowNode, FlowLink>;

const NODE_WIDTH = 10;
const NO_COLUMNS: readonly string[] = [];

/** The box's height, which its `h-(--h)` class reads. */
interface BoxStyle extends CSSProperties {
  "--h": string;
}

/** A key swatch's colour, which its `bg-(--fill)` class reads. */
interface SwatchStyle extends CSSProperties {
  "--fill": string;
}

/** A node's label as its room allows: whole, stacked, the value alone, or nothing. */
function labelFor(name: string, value: string, room: number, height: number) {
  const fits = (text: string) => textWidth(text, 500) <= room;
  if (textWidth(name, 500) + textWidth(` ${value}`, 400) <= room) {
    return { name, value, isStacked: false };
  }
  if (fits(name) && fits(value) && height >= 8) return { name, value, isStacked: true };
  if (fits(value)) return { name: null, value, isStacked: false };
  return { name: null, value: null, isStacked: false };
}

/**
 * A Sankey of flows between columns of nodes, each link as wide as its value. Clicking a node
 * lights its flows and fades the rest; clicking it again clears that. A table of the links under
 * the figure is its text alternative.
 */
export function FlowSankey({
  nodes,
  links,
  format,
  measure,
  columns = NO_COLUMNS,
  height,
  focusId,
  onFocus,
}: FlowSankeyProps) {
  const { ref: boxRef, width } = useBoxWidth();
  const [hovered, setHovered] = useState<string | null>(null);

  const used = links.filter((link) => link.value > 0);
  // Under 480px the labels leave the diagram for a key under it, so every column keeps its room.
  const isNarrow = width > 0 && width < 480;
  const usedIds = new Set(used.flatMap((link) => [link.source, link.target]));
  // Each outer column's labels sit outside it, in a gutter as wide as its longest label, at most
  // 30% of the width; a label longer than that is cut short.
  const targets = new Set(used.map((link) => link.target));
  const sources = new Set(used.map((link) => link.source));
  // A gutter is its longest label plus the gap between label and node; the right one also holds
  // the 8px the extent leaves past the last node.
  const gutterFor = (ids: readonly string[], gap: number) =>
    Math.min(
      Math.round(width * 0.3),
      Math.max(
        40,
        ...ids.map((id) => {
          const node = nodes.find((candidate) => candidate.id === id);
          return node === undefined
            ? 0
            : Math.max(textWidth(node.label, 500), textWidth(format(valueOf(id)), 500)) + gap;
        }),
      ),
    );
  const valueOf = (id: string) =>
    Math.max(
      used.filter((link) => link.source === id).reduce((sum, link) => sum + link.value, 0),
      used.filter((link) => link.target === id).reduce((sum, link) => sum + link.value, 0),
    );
  const leftGutter = isNarrow
    ? 2
    : gutterFor(
        [...sources].filter((id) => !targets.has(id)),
        6,
      );
  const rightGutter = isNarrow
    ? 2
    : gutterFor(
        [...targets].filter((id) => !sources.has(id)),
        14,
      );
  const graph =
    width === 0 || used.length === 0
      ? null
      : sankey<FlowNode, FlowLink>()
          .nodeId((node) => node.id)
          .nodeAlign(sankeyJustify)
          .nodeWidth(NODE_WIDTH)
          .nodePadding(22)
          .nodeSort(null)
          // Gutters at both ends hold the outer columns' labels, outside their nodes.
          .extent([
            [leftGutter, 6],
            [width - rightGutter - 8, height - 6],
          ])({
          nodes: nodes.filter((node) => usedIds.has(node.id)).map((node) => ({ ...node })),
          links: used.map((link) => ({ ...link })),
        });
  // Switching to new tokens can remove the selected cache reads from the diagram.
  const selected = hovered ?? focusId;
  const lit = selected !== null && usedIds.has(selected) ? selected : null;
  const isLit = (link: Link) =>
    lit === null || nodeOf(link.source).id === lit || nodeOf(link.target).id === lit;
  const linkOpacity = (link: Link) => {
    if (!isLit(link)) return 0.06;
    return lit === null ? 0.34 : 0.62;
  };
  const boxStyle: BoxStyle = { "--h": `${String(height)}px` };
  const path = sankeyLinkHorizontal<FlowNode, FlowLink>();
  const labels = graph === null ? new Map<string, NodeLabel>() : nodeLabels(graph.nodes);

  /**
   * Each node's label text and its centre's y. A whole name with its value on one line, or the
   * name over the value on two where the node leaves the height, else the value alone, else
   * nothing: a name never shows without its amount, and the node's title names it on hover. Labels
   * in one column are then spread so none overlaps the next, small nodes' labels included.
   */
  function nodeLabels(laid: readonly Node[]): Map<string, NodeLabel> {
    const placed = laid.map((node) => {
      const x0 = node.x0 ?? 0;
      const y0 = node.y0 ?? 0;
      const h = Math.max(1, (node.y1 ?? 0) - y0);
      const isFirst = (node.depth ?? 0) === 0;
      const labelX = isFirst ? x0 - 6 : x0 + NODE_WIDTH + 6;
      const isLast = (node.sourceLinks?.length ?? 0) === 0;
      // A middle column's label stops short of the next column; the value goes first.
      const nextX = Math.min(
        ...laid
          .filter((other) => (other.depth ?? 0) === (node.depth ?? 0) + 1)
          .map((other) => other.x0 ?? width),
      );
      let room = nextX - labelX - 10;
      if (isFirst) room = leftGutter - 6;
      else if (isLast) room = rightGutter - 14;
      const label = labelFor(node.label, format(node.value ?? 0), room, h);
      return { node, center: y0 + h / 2, label };
    });
    const result = new Map<string, NodeLabel>();
    for (const depth of new Set(placed.map((entry) => entry.node.depth ?? 0))) {
      const column = placed
        .filter((entry) => (entry.node.depth ?? 0) === depth && entry.label.value !== null)
        .toSorted((a, b) => a.center - b.center);
      const half = (entry: (typeof column)[number]) => (entry.label.isStacked ? 15 : 8);
      const ys = column.map((entry) => entry.center);
      // Push each label below the one above it, then back up from the bottom edge.
      for (let index = 1; index < column.length; index += 1) {
        const above = column[index - 1];
        const entry = column[index];
        const previousY = ys[index - 1];
        if (above === undefined || entry === undefined || previousY === undefined) continue;
        ys[index] = Math.max(ys[index] ?? 0, previousY + half(above) + half(entry));
      }
      for (let index = column.length - 1; index >= 0; index -= 1) {
        const entry = column[index];
        if (entry === undefined) continue;
        const below = column[index + 1];
        const belowY = ys[index + 1];
        const limit =
          below === undefined || belowY === undefined
            ? height - half(entry)
            : belowY - half(below) - half(entry);
        ys[index] = Math.min(ys[index] ?? 0, limit);
      }
      for (const [index, entry] of column.entries()) {
        result.set(entry.node.id, { ...entry.label, y: ys[index] ?? entry.center });
      }
    }
    return result;
  }

  return (
    <div className="flex w-full flex-col gap-2">
      <div ref={boxRef} className="relative h-(--h) w-full" style={boxStyle}>
        {graph !== null && (
          // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- an <svg> can't be a <fieldset>; a group names the flows and, unlike role=img, keeps the node buttons reachable
          <svg width={width} height={height} role="group" aria-label={`Flows of ${measure}`}>
            <g fill="none">
              {graph.links.map((link) => (
                <path
                  key={`${nodeOf(link.source).id}>${nodeOf(link.target).id}`}
                  d={path(link) ?? undefined}
                  stroke={link.color ?? nodeOf(link.source).color}
                  strokeWidth={Math.max(1, link.width ?? 1)}
                  strokeOpacity={linkOpacity(link)}
                >
                  <title>{`${nodeOf(link.source).label} → ${nodeOf(link.target).label}: ${format(link.value)} ${measure}`}</title>
                </path>
              ))}
            </g>
            {graph.nodes.map((node) => {
              const x0 = node.x0 ?? 0;
              const y0 = node.y0 ?? 0;
              const h = Math.max(1, (node.y1 ?? 0) - y0);
              const isFirst = (node.depth ?? 0) === 0;
              const labelX = isFirst ? x0 - 6 : x0 + NODE_WIDTH + 6;
              const labelText = labels.get(node.id) ?? {
                name: null,
                value: null,
                isStacked: false,
                y: 0,
              };
              const isDim = lit !== null && lit !== node.id && !touches(node, lit);
              return (
                <g
                  key={node.id}
                  // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- an SVG <g> can't be a <button>; role=button with the key handler below is its only form
                  role="button"
                  // When the key is present its buttons are the keyboard and screen reader targets.
                  aria-hidden={isNarrow}
                  tabIndex={isNarrow ? undefined : 0}
                  aria-label={`${node.label}, ${format(node.value ?? 0)} ${measure}`}
                  aria-pressed={focusId === node.id}
                  className="cursor-pointer outline-none focus-visible:[&>rect]:stroke-foreground"
                  onClick={() => onFocus(focusId === node.id ? null : node.id)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter" || event.key === " ") {
                      event.preventDefault();
                      onFocus(focusId === node.id ? null : node.id);
                    }
                  }}
                  onPointerEnter={() => setHovered(node.id)}
                  onPointerLeave={() => setHovered(null)}
                  opacity={isDim ? 0.4 : 1}
                >
                  <title>{`${node.label}: ${format(node.value ?? 0)} ${measure}`}</title>
                  <rect
                    x={x0}
                    y={y0}
                    width={NODE_WIDTH}
                    height={h}
                    fill={node.isRemainder === true ? "var(--bill-unknown)" : node.color}
                    strokeWidth={2}
                  />
                  {!isNarrow && (
                    <text
                      x={labelX}
                      y={labelText.y}
                      dy="0.35em"
                      textAnchor={isFirst ? "end" : "start"}
                      className="fill-foreground stroke-card stroke-3 text-xs font-medium paint-stroke"
                    >
                      {labelText.name !== null && (
                        <tspan dy={labelText.isStacked ? "-0.55em" : undefined}>
                          {labelText.name}
                        </tspan>
                      )}
                      {/* Two lines read as two words, as the node's name has them. */}
                      {labelText.isStacked && <tspan fontSize={0}> </tspan>}
                      {labelText.value !== null && (
                        <tspan
                          className={
                            labelText.name === null
                              ? "fill-foreground"
                              : "fill-muted-foreground font-normal"
                          }
                          {...(labelText.isStacked ? { x: labelX, dy: "1.15em" } : {})}
                        >
                          {labelText.name !== null && !labelText.isStacked ? " " : ""}
                          {labelText.value}
                        </tspan>
                      )}
                    </text>
                  )}
                </g>
              );
            })}
          </svg>
        )}
      </div>
      {isNarrow && graph !== null && (
        <dl className="flex flex-col gap-1.5 text-xs">
          {[...new Set(graph.nodes.map((node) => node.depth ?? 0))].map((depth) => (
            <div key={depth} className="flex flex-col gap-0.5">
              <dt className="text-muted-foreground">
                {columns[depth] ?? `Column ${String(depth + 1)}`}
              </dt>
              <dd className="-mx-1.5 grid grid-cols-2 gap-y-0.5">
                {graph.nodes
                  .filter((node) => (node.depth ?? 0) === depth)
                  .map((node) => {
                    const swatchStyle: SwatchStyle = {
                      "--fill": node.isRemainder === true ? "var(--bill-unknown)" : node.color,
                    };
                    return (
                      <button
                        key={node.id}
                        type="button"
                        aria-label={`${node.label}, ${format(node.value ?? 0)} ${measure}`}
                        aria-pressed={focusId === node.id}
                        onClick={() => onFocus(focusId === node.id ? null : node.id)}
                        className="group/key flex h-11 min-w-0 pressable items-center gap-1.5 rounded-sm px-1.5 text-left hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring aria-pressed:bg-active"
                      >
                        <span
                          aria-hidden="true"
                          className="mt-2.5 size-2.5 shrink-0 self-start bg-(--fill)"
                          style={swatchStyle}
                        />
                        <span className="min-w-0">
                          <span className="block truncate group-aria-pressed/key:underline">
                            {node.label}
                          </span>{" "}
                          <span className="block text-muted-foreground tabular-nums">
                            {format(node.value ?? 0)}
                          </span>
                        </span>
                      </button>
                    );
                  })}
              </dd>
            </div>
          ))}
        </dl>
      )}
    </div>
  );
}

let canvas: CanvasRenderingContext2D | null = null;

/** The width of `text` at the labels' 12px size and the page's font, in whole pixels (rounded up). */
function textWidth(text: string, weight: 400 | 500): number {
  canvas ??= document.createElement("canvas").getContext("2d");
  if (canvas === null) return text.length * 7;
  canvas.font = `${String(weight)} 12px ${getComputedStyle(document.body).fontFamily}`;
  return Math.ceil(canvas.measureText(text).width);
}

function nodeOf(end: Link["source"]): Node {
  if (typeof end !== "object") throw new Error("a laid-out link ends at a node");
  return end;
}

/** Whether `node` has a link to or from the node `id`. */
function touches(node: Node, id: string): boolean {
  return [...(node.sourceLinks ?? []), ...(node.targetLinks ?? [])].some(
    (link) => nodeOf(link.source).id === id || nodeOf(link.target).id === id,
  );
}
