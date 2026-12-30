import { cn } from "cn";
import { useState } from "react";
import type { CSSProperties, PointerEvent, ReactNode } from "react";
import {
  CardDivider,
  CardRow,
  CardTitle,
  PointerCard,
  cardAnchorAt,
} from "#/components/ui/hover-card";
import type { CardAnchor } from "#/components/ui/hover-card";

/** One panel of a small multiple: a thing's values per bucket, on the shared scale. */
interface MultipleItem {
  readonly id: string;
  readonly label: ReactNode;
  readonly mark?: ReactNode;
  readonly values: ReadonlyArray<number | null>;
  /**
   * Each bucket's own value under a running total, aligned with `values`, which the hover card adds
   * beside the total so far.
   */
  readonly bucketValues?: ReadonlyArray<number | null>;
  /** The previous period's values, aligned, drawn dashed behind this period's. */
  readonly previous?: ReadonlyArray<number | null>;
  readonly color: string;
  /** The panel's headline, such as its total. */
  readonly total: string;
  /** A muted note beside the total, such as its share. */
  readonly note?: string;
}

interface SmallMultiplesProps {
  items: readonly MultipleItem[];
  /** The label of the first and last bucket, such as "Nov 5" and "Nov 12". */
  startLabel: string;
  endLabel: string;
  /** Each bucket's title in the hover card, such as "Through Nov 7". */
  bucketLabels: readonly string[];
  /** The compared period's name in the hover card, such as "Previous period". */
  previousName: string;
  /** A value as text: a hovered mark's value, and the shared scale's top. */
  format: (value: number) => string;
  label: string;
  /** `step` draws each value held across its bucket, for running totals. */
  shape?: "area" | "step";
}

interface MarkStyle extends CSSProperties {
  "--mark-x": string;
  "--mark-y": string;
  "--mark-color": string;
}

const VIEWBOX_WIDTH = 240;
const VIEWBOX_HEIGHT = 56;
// Headroom over the shared scale's top, so the tallest line never touches the plot's top edge.
const HEADROOM = 8;

/** Pairs fit side by side even on a phone. Three panels get a full row each until all three fit. */
export function gridClasses(count: number): string {
  return cn(
    "grid gap-x-4 gap-y-5 sm:gap-x-8",
    count === 2 && "grid-cols-2",
    count === 3 && "sm:grid-cols-3",
    count >= 4 && "grid-cols-2 sm:grid-cols-4",
  );
}

/**
 * Small multiples: one small area chart per thing, all on one y scale, so shape and size compare
 * at a glance without a legend. Hovering a panel reads the
 * nearest bucket's value, and the previous period's, in the shared hover card.
 */
export function SmallMultiples({
  items,
  startLabel,
  endLabel,
  bucketLabels,
  previousName,
  format,
  label,
  shape = "area",
}: SmallMultiplesProps) {
  const max = Math.max(
    0,
    ...items.flatMap((item) =>
      [...item.values, ...(item.previous ?? [])].map((value) => value ?? 0),
    ),
  );
  return (
    <ul aria-label={label} className={gridClasses(items.length)}>
      {items.map((item) => (
        <MultiplePanel
          key={item.id}
          item={item}
          max={max}
          shape={shape}
          startLabel={startLabel}
          endLabel={endLabel}
          bucketLabels={bucketLabels}
          previousName={previousName}
          format={format}
        />
      ))}
      <li className="sr-only">Every panel shares one scale, topping at {format(max)}.</li>
    </ul>
  );
}

interface MultiplePanelProps extends Omit<SmallMultiplesProps, "items" | "label" | "shape"> {
  item: MultipleItem;
  max: number;
  shape: "area" | "step";
}

/** One panel, which holds its own hover so a pointer move re-renders only this panel. */
function MultiplePanel({
  item,
  max,
  shape,
  startLabel,
  endLabel,
  bucketLabels,
  previousName,
  format,
}: MultiplePanelProps) {
  const [hovered, setHovered] = useState<{ index: number; anchor: CardAnchor } | null>(null);
  const n = item.values.length;
  const yOf = (value: number | null) =>
    VIEWBOX_HEIGHT - (max === 0 ? 0 : ((value ?? 0) / max) * (VIEWBOX_HEIGHT - HEADROOM));
  // A step's mark sits mid-bucket; an area's on its point.
  const markX = (index: number) => {
    if (shape === "step") return ((index + 0.5) / n) * VIEWBOX_WIDTH;
    return n <= 1 ? 0 : (index / (n - 1)) * VIEWBOX_WIDTH;
  };
  const pathOf = (values: ReadonlyArray<number | null>) =>
    `M${values
      .slice(0, n)
      .map((value, index) => {
        const y = yOf(value);
        if (shape === "step") {
          return `${((index / n) * VIEWBOX_WIDTH).toFixed(1)},${y.toFixed(1)}L${(((index + 1) / n) * VIEWBOX_WIDTH).toFixed(1)},${y.toFixed(1)}`;
        }
        return `${markX(index).toFixed(1)},${y.toFixed(1)}`;
      })
      .join("L")}`;
  const line = pathOf(item.values);
  const area = `${line}L${VIEWBOX_WIDTH},${VIEWBOX_HEIGHT}L0,${VIEWBOX_HEIGHT}Z`;
  const handlePointerMove = (event: PointerEvent<HTMLDivElement>) => {
    if (n === 0) return;
    const plot = event.currentTarget.getBoundingClientRect();
    const share = Math.min(Math.max((event.clientX - plot.left) / plot.width, 0), 1);
    const index =
      shape === "step" ? Math.min(Math.floor(share * n), n - 1) : Math.round(share * (n - 1));
    // The card points at the mark, so it moves only when the nearest bucket changes.
    if (hovered?.index === index) return;
    setHovered({
      index,
      anchor: cardAnchorAt(
        plot.left + (markX(index) / VIEWBOX_WIDTH) * plot.width,
        plot.top + (yOf(item.values[index] ?? null) / VIEWBOX_HEIGHT) * plot.height,
      ),
    });
  };
  const markStyle: MarkStyle | null =
    hovered === null
      ? null
      : {
          "--mark-x": `${String((markX(hovered.index) / VIEWBOX_WIDTH) * 100)}%`,
          "--mark-y": `${String((yOf(item.values[hovered.index] ?? null) / VIEWBOX_HEIGHT) * 100)}%`,
          "--mark-color": item.color,
        };
  const valueText = (value: number | null | undefined) =>
    value === null || value === undefined ? "No data" : format(value);
  return (
    <li className="@container flex min-w-0 flex-col">
      <div className="flex min-w-0 flex-col items-baseline justify-between @min-[12rem]:flex-row @min-[12rem]:gap-2">
        <span className="flex max-w-full min-w-0 items-center gap-1.5">
          {item.mark}
          <span className="truncate">{item.label}</span>
        </span>
        <span className="shrink-0 text-sm font-medium tabular-nums">
          {item.total}
          {item.note !== undefined && (
            <span className="ml-1.5 text-xs font-normal text-muted-foreground">{item.note}</span>
          )}
        </span>
      </div>
      <div
        className="relative mt-3 h-14"
        onPointerMove={handlePointerMove}
        onPointerLeave={() => setHovered(null)}
      >
        <svg
          viewBox={`0 0 ${VIEWBOX_WIDTH} ${VIEWBOX_HEIGHT}`}
          preserveAspectRatio="none"
          className="size-full"
          aria-hidden="true"
        >
          <path d={area} fill={item.color} opacity={0.18} />
          {item.previous !== undefined && (
            <path
              d={pathOf(item.previous)}
              fill="none"
              className="stroke-fg-3"
              strokeWidth={1.25}
              strokeDasharray="3 3"
              vectorEffect="non-scaling-stroke"
            />
          )}
          <path
            d={line}
            fill="none"
            stroke={item.color}
            strokeWidth={1.75}
            vectorEffect="non-scaling-stroke"
          />
          <line
            x1={0}
            x2={VIEWBOX_WIDTH}
            y1={VIEWBOX_HEIGHT - 0.5}
            y2={VIEWBOX_HEIGHT - 0.5}
            className="stroke-axis"
            vectorEffect="non-scaling-stroke"
          />
        </svg>
        {hovered !== null && markStyle !== null && (
          <>
            {/* In HTML, since the stretched SVG would draw a dot as an ellipse. */}
            <span
              aria-hidden="true"
              style={markStyle}
              className="pointer-events-none absolute top-(--mark-y) left-(--mark-x) size-1 -translate-1/2 rounded-full bg-(--mark-color)"
            />
            <PointerCard anchor={hovered.anchor} onDismiss={() => setHovered(null)}>
              <CardTitle>{bucketLabels[hovered.index]}</CardTitle>
              <CardRow name={item.label}>{valueText(item.values[hovered.index])}</CardRow>
              {item.bucketValues !== undefined && (
                <CardRow name="In this bucket">
                  {valueText(item.bucketValues[hovered.index])}
                </CardRow>
              )}
              {item.previous !== undefined && (
                <CardDivider>
                  <CardRow name={previousName}>{valueText(item.previous[hovered.index])}</CardRow>
                </CardDivider>
              )}
            </PointerCard>
          </>
        )}
      </div>
      <div className="mt-1 flex justify-between text-2xs text-muted-foreground">
        <span>{startLabel}</span>
        <span>{endLabel}</span>
      </div>
    </li>
  );
}
