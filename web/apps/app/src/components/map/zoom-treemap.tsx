import { cn } from "cn";
import { hierarchy, treemap, treemapSquarify } from "d3-hierarchy";
import type { HierarchyRectangularNode } from "d3-hierarchy";
import { useState } from "react";
import { cardAnchorAt, PointerCard } from "#/components/ui/hover-card";
import type { CardAnchor } from "#/components/ui/hover-card";
import { useBoxWidth } from "#/lib/box-width";
import { anchorKeyboardCard } from "#/lib/time-cursor";
import type { CSSProperties, ReactNode } from "react";
import { magnitudeClasses } from "./map-scale";
import { fitsText, headerText, tileText } from "./tile-label";
import { useZoomMotion } from "./zoom-motion";

/** A region of a map: a leaf with its own value, or a group whose value is its children's sum. */
export interface MapNode {
  readonly id: string;
  readonly label: string;
  /** A leaf's value; a group's is its children's sum. */
  readonly value: number;
  readonly children?: readonly MapNode[];
  /** Drawn hatched and greyed: a remainder the map can't break down, such as "outside the top 100". */
  readonly isRemainder?: boolean;
  /** A short second line under the label, such as the harness or a count. */
  readonly note?: string;
}

interface ZoomTreemapProps {
  root: MapNode;
  /** The zoom path: ids from the root's child down to the region in view. */
  path: readonly string[];
  onZoom: (path: readonly string[]) => void;
  /** The selected region's id, outlined; null for none. */
  selectedId: string | null;
  onSelect: (node: MapNode, path: readonly string[]) => void;
  /** The map's value as the tiles print it, such as "$12.40". */
  format: (value: number) => string;
  /** What the values are, for the readout and screen readers, such as "spent". */
  measure: string;
  /** The map's height in pixels at 640px and up; a phone gets three quarters of it. */
  height: number;
  /** Shown in place of the map when the view holds nothing. */
  empty: ReactNode;
  /** The zoom path's crumbs, which lead the readout's row over the map and zoom back out. */
  nav: ReactNode;
  /** A tile's own colour classes, such as a state's; the magnitude scale when it returns undefined. */
  tone?: (node: MapNode) => string | undefined;
}

type Laid = HierarchyRectangularNode<MapNode>;

/** A box or tile's place and size in pixels, which its `left-(--x)`, `top-(--y)`, `w-(--w)` and `h-(--h)` classes read. */
interface RectStyle extends CSSProperties {
  "--x"?: string;
  "--y"?: string;
  "--w"?: string;
  "--h": string;
}

/** `node`'s child of that id, typed as `node` is: a derived node's children are its own kind. */
function childAt<T extends MapNode>(node: T, id: string): T | undefined {
  return node.children?.find((child): child is T => child.id === id);
}

/** The node at `path` under `root`, or the deepest one the path still reaches. */
export function nodeAt<T extends MapNode>(root: T, path: readonly string[]): T {
  let node = root;
  for (const id of path) {
    const next = childAt(node, id);
    if (next === undefined) break;
    node = next;
  }
  return node;
}

/** The nodes from the root's child down to `path`'s end, as far as the path reaches. */
export function nodesOnPath<T extends MapNode>(root: T, path: readonly string[]): T[] {
  const nodes: T[] = [];
  let node = root;
  for (const id of path) {
    const next = childAt(node, id);
    if (next === undefined) break;
    nodes.push(next);
    node = next;
  }
  return nodes;
}

/** A group's value is its children's sum; a leaf's its own. */
export function totalOf(node: MapNode): number {
  return node.children === undefined
    ? node.value
    : node.children.reduce((sum, child) => sum + totalOf(child), 0);
}

const GROUP_HEADER = 20;

/** Fit the tree once per focus or size change, independent of the highlighted tile. */
function layoutTiles(focus: MapNode, width: number, boxHeight: number) {
  const focusTotal = totalOf(focus);
  // A region with one child shows its grandchildren instead, so a single group never fills the map.
  const skipped: string[] = [];
  // Each grandchild a group shows in place of its one child, with that child's id for the path.
  const passedThrough = new Map<string, string>();
  let laidFocus = focus;
  for (
    let only = shown(laidFocus);
    only?.length === 1 && only[0] !== undefined && shown(only[0]) !== undefined;
    only = shown(laidFocus)
  ) {
    laidFocus = only[0];
    skipped.push(laidFocus.id);
  }
  const laid =
    width === 0 || focusTotal <= 0
      ? null
      : treemap<MapNode>()
          .tile(treemapSquarify.ratio(1.4))
          .size([width, boxHeight])
          .paddingInner(2)
          .paddingTop((node) =>
            node.depth === 1 && node.children !== undefined ? GROUP_HEADER : 0,
          )
          .paddingRight((node) => (node.depth === 1 && node.children !== undefined ? 2 : 0))
          .paddingBottom((node) => (node.depth === 1 && node.children !== undefined ? 2 : 0))
          .paddingLeft((node) => (node.depth === 1 && node.children !== undefined ? 2 : 0))
          .round(true)(
          hierarchy<MapNode>(laidFocus, (node) => {
            if (!isExpanded(node, laidFocus)) return undefined;
            const children = shown(node);
            // A group with one child shows its grandchildren instead, as the focus does.
            const only = children?.length === 1 ? children[0] : undefined;
            const grandchildren =
              only === undefined || node === laidFocus ? undefined : shown(only);
            if (only === undefined || grandchildren === undefined) return children;
            for (const grandchild of grandchildren) passedThrough.set(grandchild.id, only.id);
            return grandchildren;
          })
            .sum((node) => (isExpanded(node, laidFocus) ? 0 : totalOf(node)))
            // oxlint-disable-next-line unicorn/no-array-sort -- d3-hierarchy's in-place Node#sort, not Array#sort
            .sort((a, b) => (b.value ?? 0) - (a.value ?? 0)),
        );
  const tiles = laid?.descendants().filter((node) => node.depth > 0) ?? [];
  return { focusTotal, tiles, skipped, passedThrough, laid };
}

/**
 * A zoomable treemap: the region in view fills the box, its
 * children as groups with their own children inside. Clicking a region zooms the map into it, the
 * region's tile growing to fill the box, and selects it; the readout after the crumbs over the map
 * gives the view's total, or what the pointer or focus is on. Every tile is a button, so the map is a keyboard list too.
 */
export function ZoomTreemap({
  root,
  path,
  onZoom,
  selectedId,
  onSelect,
  format,
  measure,
  height,
  empty,
  nav,
  tone,
}: ZoomTreemapProps) {
  const { ref: boxRef, width, isPhone } = useBoxWidth();
  const [tip, setTip] = useState<{ id: string; anchor: CardAnchor } | null>(null);

  const clear = () => setTip(null);
  const boxHeight = isPhone ? Math.round(height * 0.75) : height;
  const boxStyle: RectStyle = { "--h": `${String(boxHeight)}px` };
  const focus = nodeAt(root, path);
  const focusPath = nodesOnPath(root, path).map((node) => node.id);
  const { focusTotal, tiles, skipped, passedThrough, laid } = layoutTiles(focus, width, boxHeight);
  const leaves = tiles.filter((node) => node.children === undefined);
  const maxLeaf = Math.max(
    0,
    ...leaves.filter((node) => node.data.isRemainder !== true).map((n) => n.value ?? 0),
  );

  const layerRef = useZoomMotion(
    focusPath,
    tiles.map((node) => ({
      id: node.data.id,
      x: node.x0,
      y: node.y0,
      w: node.x1 - node.x0,
      h: node.y1 - node.y0,
    })),
    width,
    boxHeight,
  );

  const pathTo = (node: Laid): string[] => [
    ...focusPath,
    ...skipped,
    ...node
      .ancestors()
      .toReversed()
      .slice(1)
      .flatMap((ancestor: Laid) => {
        const between = passedThrough.get(ancestor.data.id);
        return between === undefined ? [ancestor.data.id] : [between, ancestor.data.id];
      }),
  ];
  const zoomable = (node: MapNode) => node.children !== undefined && node.children.length > 0;
  const activate = (node: Laid) => {
    const nodePath = pathTo(node);
    onSelect(node.data, nodePath);
    if (zoomable(node.data)) onZoom(nodePath);
    else if (node.depth === 2) onZoom(nodePath.slice(0, -1));
  };
  const tileClass = (node: Laid, value: number) => {
    // A group lies under its own tiles, so its hover never lifts or fills it, which would cover them.
    if (node.children !== undefined) return "text-foreground hover:text-primary";
    if (node.data.isRemainder === true) {
      return "border border-dashed border-fg-3 text-muted-foreground";
    }
    return cn(
      tone?.(node.data) ?? magnitudeClasses(value, maxLeaf),
      "hover:z-1 hover:brightness-115",
    );
  };
  const highlighted = tip === null ? undefined : tiles.find((node) => node.data.id === tip.id);
  const readout = highlighted?.data ?? focus;
  const readoutTotal = totalOf(readout);

  return (
    <div className="flex flex-col gap-3">
      <div className="flex min-h-6 min-w-0 items-center gap-3 text-xs">
        {nav}
        {/* An empty map says so in its body; a "$0.00" here would only repeat it. */}
        <p
          aria-live="polite"
          className={cn(
            "ml-auto flex min-w-0 shrink items-center gap-1.5 text-muted-foreground",
            laid === null && "invisible",
          )}
        >
          {readout !== focus && <span className="truncate text-foreground">{readout.label}</span>}
          <span className="shrink-0 tabular-nums">
            {format(readoutTotal)} {measure}
            {readout !== focus &&
              focusTotal > 0 &&
              ` · ${formatShareOf(readoutTotal / focusTotal)}`}
          </span>
        </p>
      </div>
      <div ref={boxRef} className="relative h-(--h) overflow-hidden" style={boxStyle}>
        {laid === null && width > 0 && (
          <div className="grid h-full place-items-center p-6 text-center text-sm text-muted-foreground">
            {empty}
          </div>
        )}
        <div
          ref={layerRef}
          className="absolute inset-0 origin-top-left"
          // A chart drawn in buttons: its tiles are marks, not the section's controls.
          data-chart
          // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- no form for a <fieldset>; a group names the tiles and keeps their buttons reachable, which role=img would hide
          role="group"
          aria-label={`${focus.label}, ${measure} by region`}
        >
          {tiles.map((node) => {
            const w = node.x1 - node.x0;
            const h = node.y1 - node.y0;
            const isGroup = node.children !== undefined;
            const value = node.value ?? 0;
            const share = focusTotal > 0 ? value / focusTotal : 0;
            // The amount and the note stay together, as the tile prints them.
            const note = node.data.note === undefined ? "" : `, ${node.data.note},`;
            // A voice command can use the printed fragment, even when a path lost its start.
            const title = isGroup ? headerText(node.data.label, w) : null;
            const name =
              title !== null && title !== node.data.label
                ? `${title}, ${node.data.label}`
                : node.data.label;
            const label = `${name}, ${format(value)}${note} ${measure}, ${Math.round(share * 1000) / 10}% of ${focus.label}`;
            const isSelected = node.data.id === selectedId;
            const highlight = (anchor: CardAnchor) => setTip({ id: node.data.id, anchor });
            const tileStyle: RectStyle = {
              "--x": `${String(node.x0)}px`,
              "--y": `${String(node.y0)}px`,
              "--w": `${String(w)}px`,
              "--h": `${String(h)}px`,
            };
            return (
              <button
                key={`${node.depth}-${node.data.id}`}
                type="button"
                aria-label={label}
                aria-current={isSelected || undefined}
                onClick={(event) => {
                  event.stopPropagation();
                  clear();
                  activate(node);
                }}
                onPointerEnter={(event) => highlight(cardAnchorAt(event.clientX, event.clientY))}
                onPointerLeave={clear}
                onFocus={(event) => {
                  if (!event.currentTarget.matches(":focus-visible")) return;
                  anchorKeyboardCard();
                  const box = event.currentTarget.getBoundingClientRect();
                  highlight(cardAnchorAt(box.left + box.width / 2, box.top + box.height / 2));
                }}
                onBlur={clear}
                onKeyDown={(event) => {
                  if (event.key === "Escape") clear();
                }}
                className={cn(
                  "absolute top-(--y) left-(--x) flex h-(--h) w-(--w) flex-col items-stretch justify-start overflow-hidden text-left -outline-offset-2 focus-visible:z-2 focus-visible:outline-2 focus-visible:outline-foreground",
                  tileClass(node, value),
                  isSelected && "z-2 outline-2 outline-foreground",
                )}
                style={tileStyle}
              >
                {isGroup ? (
                  <GroupHeader
                    name={node.data.label}
                    title={title}
                    amount={format(value)}
                    width={w}
                  />
                ) : (
                  <TileText
                    name={node.data.label}
                    amount={format(value)}
                    note={node.data.note}
                    width={w}
                    height={h}
                  />
                )}
              </button>
            );
          })}
        </div>
        {tip !== null &&
          highlighted !== undefined &&
          isTipNeeded(highlighted, format(readoutTotal)) && (
            // A tile too small to name itself gets its name beside the pointer; screen readers
            // have the tile's label already.
            <PointerCard anchor={tip.anchor} onDismiss={clear}>
              <p className="font-medium">{readout.label}</p>
              <p className="text-muted-foreground">
                {format(readoutTotal)} {measure}
                {focusTotal > 0 && ` · ${formatShareOf(readoutTotal / focusTotal)}`}
                {readout.note !== undefined && ` · ${readout.note}`}
              </p>
            </PointerCard>
          )}
      </div>
    </div>
  );
}

/** A node's children with anything to show. */
function shown(node: MapNode): MapNode[] | undefined {
  const children = node.children?.filter((child) => totalOf(child) > 0);
  return children === undefined || children.length === 0 ? undefined : children;
}

/** Two levels are in view: the focus's children, and inside each of them, theirs. */
function isExpanded(node: MapNode, focus: MapNode): boolean {
  return (node === focus || focus.children?.includes(node) === true) && shown(node) !== undefined;
}

/** Whether a tile prints less than its whole name, so its tooltip must name it. */
function isTipNeeded(tile: Laid, amount: string): boolean {
  const width = tile.x1 - tile.x0;
  const { label } = tile.data;
  return tile.children !== undefined
    ? headerText(label, width) !== label
    : tileText(label, amount, width, tile.y1 - tile.y0).isPartial;
}

/** A group's header strip: its name, and its amount when both fit. */
function GroupHeader({
  name,
  title,
  amount,
  width,
}: {
  name: string;
  title: string | null;
  amount: string;
  width: number;
}) {
  return (
    <span className="flex h-5 items-center gap-2 px-1.5 text-xs/5">
      {title !== null && <span className="min-w-0 font-medium whitespace-nowrap">{title}</span>}
      {title === name && fitsText(`${name}  ${amount}`, width) && (
        <span className="ml-auto shrink-0 text-muted-foreground">{amount}</span>
      )}
    </span>
  );
}

/** A tile's name and amount, or its amount alone, or nothing: never a cut fragment. */
function TileText({
  name,
  amount,
  note,
  width,
  height,
}: {
  name: string;
  amount: string;
  note: string | undefined;
  width: number;
  height: number;
}) {
  const text = tileText(name, amount, width, height);
  if (text.name === null && text.amount === null) return null;
  const withNote =
    note !== undefined &&
    text.name !== null &&
    height >= (text.name.length + 2) * 16 + 8 &&
    fitsText(`${amount} · ${note}`, width);
  return (
    <span className="flex flex-col gap-0.5 px-1.5 py-1 text-xs/4 whitespace-nowrap">
      {text.name?.map((line, index) => (
        // oxlint-disable-next-line react/no-array-index-key -- a wrapped name's lines never reorder
        <span key={index} className="font-medium">
          {line}{" "}
        </span>
      ))}
      {text.amount !== null && (
        <span className={text.name === null ? "font-medium" : "opacity-80"}>
          {withNote ? `${amount} · ${note}` : amount}
        </span>
      )}
    </span>
  );
}

function formatShareOf(share: number): string {
  return share < 0.001 ? "<0.1%" : `${(share * 100).toFixed(share < 0.1 ? 1 : 0)}%`;
}
