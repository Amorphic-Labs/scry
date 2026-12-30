import { cn } from "cn";
import { useEffect, useId, useRef, useState } from "react";
import type { FocusEvent, PointerEvent } from "react";
import { PanelError } from "#/components/ui/panel-error";
import { ResetView } from "#/components/ui/reset-view";
import { resetTimeCursor } from "#/lib/time-cursor";
import { Skeleton } from "#/components/ui/skeleton";
import { useAppearance } from "#/lib/appearance";
import { useBoxWidth } from "#/lib/box-width";
import type { ChartStyle } from "#/lib/appearance";
import { ChartLegend, keyLayout } from "./chart-legend";
import { ChartData } from "./chart-data";
import { loadEngine } from "./load-engine";
import type { LegendEntry } from "./chart-legend";
import type { ChartHandle } from "./echarts-engine";
import type { MoneyKind } from "#/lib/billing";
import type { ChartUnit } from "./format";
import type { ChartDataBucket, ChartOption } from "./options";
import type { ChartState } from "./series";

/**
 * A chart's plot height: short 140, hero 208–256, default 220, context 240 or tall 260 px.
 * Query charts use 200 px on phones and 260 px from the small breakpoint. `fill` keeps 220 px as
 * its least and grows to the height of its section (a Panel with `layout="fill"`) where that
 * section's height is set, such as beside a taller neighbour.
 */
type ChartSize = "short" | "hero" | "default" | "context" | "query" | "tall" | "fill";

const SIZE_CLASS = {
  short: "h-35",
  hero: "h-52 sm:h-64",
  default: "h-55",
  context: "h-60",
  query: "h-50 sm:h-65",
  tall: "h-65",
  fill: "min-h-55 flex-1",
} as const satisfies Record<ChartSize, string>;

/** The loaded plot, legend and on-demand text alternative, all from the same fetched facts. */
interface ChartDrawing {
  readonly option: ChartOption;
  readonly legend: readonly LegendEntry[];
  readonly data: () => readonly ChartDataBucket[];
}

interface ChartFrameProps<TData> {
  /** The data once loaded, or the pending or error state that stands in for it. */
  state: ChartState<TData>;
  /** The chart's accessible name, such as "Spend by harness". */
  label: string;
  /** Names the gap when the data is empty, such as "No calls in the last 24 hours". */
  emptyMessage: string;
  size: ChartSize;
  /** The unit of the legend's figures. */
  unit: ChartUnit;
  /**
   * The kind of money a `usd` chart shows, whose prefix its key's figures carry (`MONEY_SYMBOLS`)
   * unless their series names its own; a figure of money with neither reads bare, as money spent.
   */
  moneyKind?: MoneyKind | undefined;
  /** Time charts join the page's crosshair group. */
  isTimeChart: boolean;
  isEmpty: (data: TData) => boolean;
  /** The chart for `data`, at the frame's width in pixels, null until it is measured. */
  draw: (data: TData, frame: { widthPx: number | null }) => ChartDrawing;
  /**
   * In place of the reader's legend style: `key` draws the muted key line, which a `hero` chart
   * draws unless told otherwise; `values` draws each name with its overall value in ink, as a
   * monitor's latest readings; `none` draws no legend, for a chart whose table follows as its key.
   */
  legend?: ChartLegendOption | undefined;
  /** Rows to reserve in a phone's two-column key before the series arrive. */
  phoneKeyRows?: number | undefined;
  /** The plot can draw before a separate read supplies its key. */
  isKeyPending?: boolean | undefined;
}

/** The legend a chart draws in place of the reader's style (`ChartFrameProps["legend"]`). */
export type ChartLegendOption = "key" | "values" | "none";

/** The props every chart takes beside its form's input. */
export interface ChartProps<TData> extends Pick<
  ChartFrameProps<TData>,
  "state" | "label" | "emptyMessage"
> {
  /** The plot's height; `default` unless given. */
  size?: ChartSize;
}

/** The legend form a chart's option or the reader's style names; null for none. */
function legendFormOf(
  option: ChartLegendOption | ChartStyle["legend"],
): ChartStyle["legend"] | null {
  if (option === "none") return null;
  return option === "values" ? "labels" : option;
}

/** Gridlines where the plot will be, with skeleton ticks while loading. */
function AxesFrame({ isLoading }: { isLoading: boolean }) {
  return (
    <div aria-hidden="true" className="absolute inset-0 flex flex-col justify-between pt-6 pb-7">
      {[0, 1, 2, 3].map((tick) => (
        <div key={tick} className="flex items-center gap-1.5">
          {isLoading && <Skeleton className="h-2 w-7.5" />}
          <div className="h-px flex-1 bg-grid" />
        </div>
      ))}
      {isLoading && (
        <div className="absolute inset-x-8 bottom-1 flex justify-between">
          {[0, 1, 2, 3, 4].map((tick) => (
            <Skeleton key={tick} className="h-2 w-8" />
          ))}
        </div>
      )}
    </div>
  );
}

/** Hosts one canvas chart, loading the engine on first use. */
function EngineCanvas({
  option,
  label,
  descriptionId,
  isTimeChart,
}: {
  option: ChartOption;
  label: string;
  descriptionId: string;
  isTimeChart: boolean;
}) {
  const elementRef = useRef<HTMLDivElement>(null);
  const [mounted, setMounted] = useState<ChartHandle | Error | null>(null);

  useEffect(() => {
    const element = elementRef.current;
    if (element === null) return undefined;
    let handle: ChartHandle | null = null;
    let isUnmounted = false;
    async function mount(target: HTMLElement): Promise<void> {
      const { mountChart } = await loadEngine();
      if (isUnmounted) return;
      handle = mountChart(target, { isTimeChart });
      setMounted(handle);
    }
    mount(element).catch((error: unknown) => {
      if (!isUnmounted) setMounted(new Error("cannot load the chart engine", { cause: error }));
    });
    return () => {
      isUnmounted = true;
      handle?.dispose();
    };
  }, [isTimeChart]);

  useEffect(() => {
    if (mounted !== null && !(mounted instanceof Error)) mounted.setOption(option);
  }, [mounted, option]);

  // The point a keyboard has stepped to; arrows move it, as a hover would, over the first series.
  const tipRef = useRef(-1);
  // A failed chunk load reaches the route's error boundary, where a reload offers the fix.
  if (mounted instanceof Error) throw mounted;
  return (
    // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- the keys step the canvas's tooltip, which has no interactive element to carry them
    <figure
      ref={elementRef}
      aria-label={label}
      aria-describedby={descriptionId}
      // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- the canvas has no focusable content; focus lets the arrow keys step its tooltip
      tabIndex={0}
      className="focus-frame min-h-0 flex-1"
      onKeyDown={(event) => {
        if (mounted === null) return;
        if (event.key === "Escape") {
          tipRef.current = -1;
          mounted.hideTip();
          return;
        }
        if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
        event.preventDefault();
        const points = firstSeriesPoints(option);
        if (points.length === 0) return;
        const step = event.key === "ArrowRight" ? 1 : -1;
        tipRef.current = Math.min(points.length - 1, Math.max(0, tipRef.current + step));
        mounted.showTipAt(tipRef.current, isTimeChart ? pointTime(points[tipRef.current]) : null);
      }}
      onBlur={() => {
        tipRef.current = -1;
        if (mounted !== null) mounted.hideTip();
      }}
    />
  );
}

/** The series ID of the legend entry an event came from, or null outside one. */
function legendId(target: EventTarget | null): string | null {
  return target instanceof Element
    ? (target.closest("[data-legend-id]")?.getAttribute("data-legend-id") ?? null)
    : null;
}

/** The first series' points, for stepping the tooltip by keyboard. */
function firstSeriesPoints(option: ChartOption): readonly unknown[] {
  const series = Array.isArray(option.series) ? option.series[0] : option.series;
  const data = series !== undefined && "data" in series ? series.data : undefined;
  return Array.isArray(data) ? data : [];
}

/** Time charts store [time, value] pairs, wrapping an isolated point to give it a visible dot. */
function pointTime(point: unknown): number | null {
  const pair =
    typeof point === "object" && point !== null && "value" in point ? point.value : point;
  return Array.isArray(pair) && typeof pair[0] === "number" ? pair[0] : null;
}

/**
 * The legend's shared interactions (web/DESIGN.md "Charts"): hovering a series' entry dims the
 * others, clicking it hides or shows the series. Applied to the drawn option, so every chart has
 * them without its own code.
 */
function withLegendState(
  option: ChartOption,
  focused: string | null,
  hidden: ReadonlySet<string>,
): ChartOption {
  if (focused === null && hidden.size === 0) return option;
  const all = Array.isArray(option.series) ? option.series : [option.series];
  // A hidden series, or one that left the chart on a refresh, cannot highlight anything.
  const lit =
    focused !== null && !hidden.has(focused) && all.some((line) => line?.id === focused)
      ? focused
      : null;
  const series = all.flatMap((s) => {
    if (s === undefined) return [];
    const id = typeof s.id === "string" ? s.id : null;
    if (id !== null && hidden.has(id)) return [];
    if (lit === null || id === null || id === lit) return [s];
    return [{ ...s, ...dimmed(s) }];
  });
  // ECharts attaches chart-wide thresholds, events and coverage to the first series. If the
  // reader hides it, move those marks to the first line still drawn.
  const first = all[0];
  const visible = series[0];
  if (
    first !== undefined &&
    typeof first.id === "string" &&
    hidden.has(first.id) &&
    visible !== undefined
  ) {
    series[0] = {
      ...visible,
      ...("markLine" in first ? { markLine: first.markLine } : {}),
      ...("markArea" in first ? { markArea: first.markArea } : {}),
    };
  }
  return { ...option, series };
}

/** A series' style block of the given key, or an empty one when it has none. */
function styleOf(series: object, key: "lineStyle" | "itemStyle" | "areaStyle"): object {
  const style: unknown = Reflect.get(series, key);
  return typeof style === "object" && style !== null ? style : {};
}

/** A series drawn at a quarter of its strength, behind the legend's focused one. */
function dimmed(series: object): object {
  return {
    lineStyle: { ...styleOf(series, "lineStyle"), opacity: 0.25 },
    itemStyle: { ...styleOf(series, "itemStyle"), opacity: 0.25 },
    ...("areaStyle" in series
      ? { areaStyle: { ...styleOf(series, "areaStyle"), opacity: 0.04 } }
      : {}),
  };
}

/**
 * The frame every canvas chart shares: the plot area at a fixed height in each state, then the
 * legend. Loading draws a skeleton of the axes; empty keeps the frame and names the gap; an error
 * shows its message and a retry in place.
 */
export function ChartFrame<TData>({
  state,
  label,
  emptyMessage,
  size,
  unit,
  moneyKind,
  isTimeChart,
  isEmpty,
  draw,
  legend,
  phoneKeyRows = size === "hero" ? 2 : 1,
  isKeyPending = false,
}: ChartFrameProps<TData>) {
  const { chartStyle } = useAppearance();
  const descriptionId = useId();
  const sizeClass = SIZE_CLASS[size];
  // Only `fill` passes its section's height down through the frame's states.
  const fillRoot = size === "fill" ? "flex h-full min-h-0 flex-col" : undefined;
  const legendForm = legendFormOf(legend ?? (size === "hero" ? "key" : chartStyle.legend));
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const [hidden, setHidden] = useState<ReadonlySet<string>>(new Set());
  // Another figure on the same chart starts with every series shown.
  const [hiddenLabel, setHiddenLabel] = useState(label);
  if (hiddenLabel !== label) {
    setHiddenLabel(label);
    setHidden(new Set());
  }
  const { ref: boxRef, width: widthPx } = useBoxWidth();
  const pendingKey = legendForm === "key" && <KeySkeleton rows={phoneKeyRows} />;
  switch (state.status) {
    case "pending":
      return (
        <output
          aria-label={`Loading ${label}`}
          className={cn("@container/key", fillRoot ?? "block")}
        >
          <div className={`relative ${sizeClass}`}>
            <AxesFrame isLoading />
          </div>
          {pendingKey}
        </output>
      );
    case "error":
      return (
        // The one error row (web/DESIGN.md "States") runs across the section, at its padding, over
        // the empty axes, so the chart keeps its height.
        <div className={`relative ${sizeClass} ${fillRoot ?? ""}`}>
          <AxesFrame isLoading={false} />
          <div className="absolute inset-x-0 top-0 -mx-5">
            <PanelError
              message={state.message}
              detail={state.detail ?? null}
              lastGoodTime={null}
              onRetry={state.onRetry}
            />
          </div>
        </div>
      );
    case "success": {
      if (isEmpty(state.data)) {
        return (
          <div className={cn("@container/key", fillRoot)}>
            <div className={`relative ${sizeClass}`}>
              <AxesFrame isLoading={false} />
              <div className="absolute inset-0 flex items-center justify-center">
                <p className="bg-card px-3 py-1 text-sm text-muted-foreground">{emptyMessage}</p>
              </div>
            </div>
            {/* The key's line is held, so an empty chart keeps a loaded one's height. */}
            {legendForm === "key" && (
              <div aria-hidden="true" className="invisible">
                {pendingKey}
              </div>
            )}
          </div>
        );
      }
      const {
        option,
        legend: entries,
        data,
      } = draw(state.data, {
        widthPx: widthPx === 0 ? null : widthPx,
      });
      const handleLegendExit = (
        event: FocusEvent<HTMLDivElement> | PointerEvent<HTMLDivElement>,
      ) => {
        // Crossing a swatch or moving straight to the next entry never redraws the whole key.
        if (
          event.relatedTarget instanceof Node &&
          event.currentTarget.contains(event.relatedTarget) &&
          legendId(event.relatedTarget) !== null
        )
          return;
        setFocusedId(null);
      };
      // A key can also name a benchmark or a harness without a line of its own. Only the
      // series drawn before applying the hidden set can be highlighted or toggled.
      const series = Array.isArray(option.series) ? option.series : [option.series];
      const legendContent = isKeyPending
        ? pendingKey
        : legendForm !== null && (
            <ChartLegend
              key={label}
              entries={entries}
              plotted={
                new Set(series.map((line) => line?.id).filter((id) => typeof id === "string"))
              }
              unit={unit}
              moneyKind={moneyKind}
              form={legendForm}
              hidden={hidden}
            />
          );
      return (
        // oxlint-disable-next-line jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions -- delegated clicks on the legend's native toggle buttons
        <div
          ref={boxRef}
          className={cn(
            "@container/key relative flex min-w-0 flex-col [&_[data-legend-id]]:cursor-pointer [&_[data-legend-id]:has([aria-pressed=false])]:opacity-40",
            fillRoot,
            // A filter can leave just one series. Keep the second reserved line.
            legendForm === "key" &&
              phoneKeyRows === 2 &&
              "max-sm:[&_ul]:min-h-23 max-sm:[&_ul]:content-start",
          )}
          onPointerOver={(event) => setFocusedId(legendId(event.target))}
          onPointerOut={handleLegendExit}
          // A legend entry the keyboard reaches highlights its series, as hovering it does.
          onFocus={(event) => setFocusedId(legendId(event.target))}
          onBlur={handleLegendExit}
          onClick={(event) => {
            const id = legendId(event.target);
            if (id === null) return;
            setHidden((current) => {
              const next = new Set(current);
              if (next.has(id)) next.delete(id);
              else next.add(id);
              return next;
            });
          }}
        >
          {/* Reset view: hidden series and hover back to the default (web/DESIGN.md "Charts"). */}
          <ResetView
            isChanged={hidden.size > 0}
            onReset={() => {
              setHidden(new Set());
              setFocusedId(null);
              resetTimeCursor();
            }}
          />
          {/* The canvas stretches over the plot's box as a flex item, not by percentage height, which
              a `fill` box stacked in a column of no definite height resolves to zero. */}
          <div className={`flex flex-col ${sizeClass}`}>
            <EngineCanvas
              option={withLegendState(option, focusedId, hidden)}
              label={label}
              descriptionId={descriptionId}
              isTimeChart={isTimeChart}
            />
          </div>
          {legendContent}
          <ChartData label={label} descriptionId={descriptionId} data={data} />
        </div>
      );
    }
    default: {
      const unknown: never = state;
      throw new Error(`cannot draw chart state ${JSON.stringify(unknown)}`);
    }
  }
}

/** Match the loaded key even when the plot and its labels finish separately. */
function KeySkeleton({ rows }: { rows: number }) {
  return (
    <div className={keyLayout(rows * 2)}>
      {Array.from({ length: rows * 2 }, (_, index) => (
        <Skeleton
          key={index}
          className="my-1.5 h-3 w-24 max-w-full max-sm:my-4 pointer-coarse:my-4"
        />
      ))}
    </div>
  );
}
