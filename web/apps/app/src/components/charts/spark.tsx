import { cn } from "cn";
import { Fragment } from "react";
import type { CSSProperties, ReactNode } from "react";
import { InlineTip } from "#/components/ui/inline-tip";
import type { ChartTheme, ColorBy } from "./palette";
import { seriesColor } from "./palette";
import { bucketTotals, presentValues, sumOf } from "./series";
import type { ChartSeries } from "./series";
import { useAppearance } from "#/lib/appearance";
import { trendPath } from "./trend-path";
import { useChartTheme } from "./use-chart-theme";

/** Stacked areas with a top line, stacked bars, lines overlaid with the top one shaded, or lines alone. */
export type SparkShape = "area" | "bars" | "overlay" | "line";

interface SparkProps {
  series: ReadonlyArray<Pick<ChartSeries, "id" | "values">>;
  colorBy: ColorBy;
  shape: SparkShape;
  /**
   * The smallest range a line's y axis spans, in the values' unit, such as 10 points for a
   * percentage, so a small wobble doesn't fill the spark's height.
   */
  minSpan?: number;
  /**
   * The grey one neutral series draws in: `fg-1` for a table's leading rows, `fg-3` for the rows
   * nested under them, `fg-2` (the default) elsewhere.
   */
  neutralInk?: "fg-1" | "fg-2" | "fg-3";
  /** Sizing; the spark stretches to fill its box. */
  className?: string;
  /**
   * Each bucket's hover text, such as "Turn 3 · $2.10": with it, each bar of a `bars` spark, or a
   * line or area's nearest point under the pointer, reads its own label and value in the shared
   * tooltip, and no buckets merge.
   */
  labels?: readonly string[];
  /**
   * Bars run edge to edge, 1px apart, for a headline tile's spark flush on its bottom border
   * (web/DESIGN.md "Charts"); elsewhere, as in a table cell, each bar keeps a gap on either side.
   */
  isFlush?: boolean;
}

/** Each neutral ink's color in the chart theme. */
const NEUTRAL_INKS = {
  "fg-1": "fg1",
  "fg-2": "mutedForeground",
  "fg-3": "fg3",
} as const satisfies Record<NonNullable<SparkProps["neutralInk"]>, keyof ChartTheme>;

const WIDTH = 100;
const HEIGHT = 32;
// More buckets than this draw as hatching in a spark's width, so neighbours merge first.
const BUCKET_MAX = 30;

/**
 * `values` merged into at most `BUCKET_MAX` buckets, each the mean of the values it covers, so the
 * shape holds even where the last bucket covers fewer; null where none of them has a value.
 */
function sparkBuckets(values: ReadonlyArray<number | null>): Array<number | null> {
  const width = Math.ceil(values.length / BUCKET_MAX);
  if (width <= 1) return [...values];
  return Array.from({ length: Math.ceil(values.length / width) }, (_, bucket) => {
    const present = presentValues(values.slice(bucket * width, (bucket + 1) * width));
    return present.length === 0 ? null : sumOf(present) / present.length;
  });
}

/** The stretches of consecutive buckets that hold a value, each as its bucket indexes. */
function presentRuns(values: ReadonlyArray<number | null>, count: number): number[][] {
  const runs: number[][] = [];
  let run: number[] = [];
  for (let i = 0; i < count; i += 1) {
    if ((values[i] ?? null) === null) {
      if (run.length > 0) runs.push(run);
      run = [];
    } else {
      run.push(i);
    }
  }
  if (run.length > 0) runs.push(run);
  return runs;
}

/** A run's line; a lone bucket's two points meet, and only a round cap draws them. */
function RunLine({ points, color }: { points: readonly string[]; color: string }) {
  return (
    <polyline
      points={points.join(" ")}
      fill="none"
      stroke={color}
      strokeWidth={1.25}
      strokeLinejoin="round"
      strokeLinecap={points.length === 2 && points[0] === points[1] ? "round" : undefined}
      vectorEffect="non-scaling-stroke"
    />
  );
}

/** One point's hover dot: its series' color, and its height as a share of the box from the top. */
interface PointDot {
  readonly id: string;
  readonly color: string;
  readonly top: number;
}

/** A point column's share of the box, which its `grow-(--grow)` class reads. */
interface ColumnStyle extends CSSProperties {
  "--grow": number;
}

/** A hover dot's place and colour, which its `left-(--x)`, `top-(--y)` and `bg-(--fill)` classes read. */
interface DotStyle extends CSSProperties {
  "--x": string;
  "--y": string;
  "--fill": string;
}

/** A stacked bar segment's height and colour, which its `h-(--h)` and `bg-(--fill)` classes read. */
interface SegmentStyle extends CSSProperties {
  "--h": string;
  "--fill": string;
}

/** The coloured segments of one stacked bar, each as tall as its share of the box. */
function BarSegments({
  segments,
  isFlush,
}: {
  segments: ReadonlyArray<{ id: string; color: string; share: number }>;
  isFlush: boolean;
}) {
  return segments.map((segment) => {
    const style: SegmentStyle = {
      "--h": `${String(segment.share * 100)}%`,
      "--fill": segment.color,
    };
    return (
      <span
        key={segment.id}
        className={cn(
          "block h-(--h) min-h-0.5 shrink-0 bg-(--fill)",
          isFlush ? "w-full" : "mx-auto w-7/10",
        )}
        style={style}
      />
    );
  });
}

/**
 * `chart` under one column per point, each covering the stretch nearer its point than any other
 * and reading its `labels` entry in the shared tooltip, with `dots` lit on its point while hovered.
 */
function PointHover({
  chart,
  labels,
  dots,
  className,
}: {
  chart: ReactNode;
  labels: readonly string[];
  dots: ReadonlyArray<readonly PointDot[]>;
  className: string | undefined;
}) {
  const count = dots.length;
  return (
    <div className={cn(className, "relative")}>
      {chart}
      {/* Hover is CSS: the dots sit in their column, positioned against the whole box. */}
      <div className="absolute inset-0 flex overflow-clip">
        {dots.map((pointDots, i) => {
          // The end points sit on the box's edges, so their columns cover half a stretch.
          const columnStyle: ColumnStyle = { "--grow": i === 0 || i === count - 1 ? 1 : 2 };
          return (
            <InlineTip
              // oxlint-disable-next-line react/no-array-index-key -- a bucket's position is its identity
              key={i}
              tip={labels[i]}
            >
              <span
                // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- a point drawn in spans has no source for an <img>; role=img lets its label name it, which a plain span's drops
                role="img"
                aria-label={labels[i]}
                className="group/point h-full grow-(--grow) basis-0"
                style={columnStyle}
              >
                {pointDots.map((dot) => {
                  const dotStyle: DotStyle = {
                    "--x": `${String(count === 1 ? 50 : (i / (count - 1)) * 100)}%`,
                    "--y": `${String(dot.top * 100)}%`,
                    "--fill": dot.color,
                  };
                  return (
                    <span
                      key={dot.id}
                      className="pointer-events-none invisible absolute top-(--y) left-(--x) size-1.5 -translate-x-1/2 -translate-y-1/2 rounded-full bg-(--fill) group-hover/point:visible"
                      style={dotStyle}
                    />
                  );
                })}
              </span>
            </InlineTip>
          );
        })}
      </div>
    </div>
  );
}

/**
 * A mini chart for figures and table cells: no axes and no engine. Lines and areas are plain SVG
 * that scales to its box, keeping 1.25px strokes; bars stand on the box's floor, edge to edge 1px
 * apart in a headline tile (`isFlush`). With `labels`, each bar, or a line or area's nearest point
 * with a dot on it, reads its own entry on hover. It merges neighbouring buckets past 30 unless
 * labelled, and draws one neutral series in `neutralInk` rather than the strongest grey.
 */
export function Spark({
  series: rawSeries,
  colorBy,
  shape,
  minSpan = 0,
  neutralInk = "fg-2",
  className,
  labels,
  isFlush = false,
}: SparkProps) {
  const theme = useChartTheme();
  const { chartStyle } = useAppearance();
  const series = rawSeries.map((s) => ({
    id: s.id,
    values: labels === undefined ? sparkBuckets(s.values) : [...s.values],
  }));
  const count = Math.max(0, ...series.map((s) => s.values.length));
  if (count === 0) return null;
  const isStacked = shape === "area" || shape === "bars";
  const present = series.flatMap((s) => presentValues(s.values));
  // A range no source reported draws nothing: a baseline would read as a measured zero.
  if (present.length === 0) return null;
  // The stretches where some series has a value; a bucket none reported breaks every line there.
  const reportedRuns = presentRuns(
    bucketTotals(
      series.map((s) => s.values),
      count,
    ),
    count,
  );
  const x = (i: number) => (i / (count - 1)) * WIDTH;
  /**
   * A run of buckets at `level` as SVG points. One bucket spans the width, as a bar would; a lone
   * bucket between gaps is a point drawn twice, which the round cap draws as a dot.
   */
  const runPoints = (run: readonly number[], level: (i: number) => number) => {
    if (count === 1) return [`0,${level(0)}`, `${WIDTH},${level(0)}`];
    const points = run.map((i) => `${x(i)},${level(i)}`);
    return points.length === 1 ? [...points, ...points] : points;
  };
  // A labelled line or area fills a box that also holds each point's hover column.
  const hasPointHover = labels !== undefined && shape !== "bars";
  const svgClass = hasPointHover ? "absolute inset-0 size-full" : className;
  // A range of zeros draws a grey baseline in every shape: a harness-colored flat line would read
  // as that harness's data. A line bridges its empty buckets here too; a stack breaks at them.
  if (present.every((value) => value === 0)) {
    const baselineRuns = isStacked
      ? reportedRuns
      : [reportedRuns.flat()].filter((run) => run.length > 0);
    const baseline = (
      <svg
        aria-hidden="true"
        viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
        preserveAspectRatio="none"
        className={svgClass}
      >
        {/* A flat run needs only its ends. */}
        {baselineRuns.map((run) => (
          <RunLine
            key={run[0]}
            points={runPoints([run[0] ?? 0, run.at(-1) ?? 0], () => HEIGHT)}
            color={theme.fg3}
          />
        ))}
      </svg>
    );
    return !hasPointHover ? (
      baseline
    ) : (
      <PointHover
        chart={baseline}
        labels={labels}
        className={className}
        dots={Array.from({ length: count }, (_, i) =>
          series.some((s) => (s.values[i] ?? null) !== null)
            ? [{ id: "baseline", color: theme.fg3, top: 1 }]
            : [],
        )}
      />
    );
  }

  // Lines scale to their own range, so a rate moving between 80% and 95% still shows its shape.
  const tops = Array.from({ length: count }, (_, i) =>
    sumOf(series.map((s) => s.values[i] ?? null)),
  );
  const scaled = isStacked ? tops : present;
  const peak = Math.max(0, ...scaled);
  const low = Math.min(...scaled);
  // A line spans at least `minSpan`, centred on its values, with a margin under its lowest point.
  const pad = Math.max(0, minSpan - (peak - low)) / 2;
  const max = shape === "line" ? peak + pad : peak;
  const min = shape === "line" ? low - pad - (max - low + pad) * 0.15 : 0;
  const y = (value: number) => HEIGHT - ((value - min) / (max - min || 1)) * (HEIGHT - 3);
  const fillOpacity = theme.isDark ? 0.16 : 0.12;
  // Overlaid fills mix into a grey smear along zero, so only the series on top is shaded.
  const totals = series.map((s) => sumOf(s.values));
  const topId = series[totals.indexOf(Math.max(...totals))]?.id;

  // Each layer sits on the running sum of the layers below it when stacked, else on zero. A stack
  // counts one series' missing bucket as nothing where another has a value, and breaks where none
  // has; a line or an overlay bridges its own series' empty buckets with a straight segment, as
  // every line chart does (web/DESIGN.md "Charts"), so a rate with idle hours never breaks apart.
  const layers: Array<{
    id: string;
    color: string;
    lows: number[];
    highs: Array<number | null>;
    runs: number[][];
  }> = [];
  let floor = Array.from({ length: count }, () => 0);
  for (const [index, s] of series.entries()) {
    const lows = isStacked ? floor : floor.map(() => 0);
    const highs = isStacked
      ? lows.map((lowValue, i) => lowValue + (s.values[i] ?? 0))
      : Array.from({ length: count }, (_, i) => s.values[i] ?? null);
    if (isStacked) floor = highs.map((high) => high ?? 0);
    const color =
      colorBy === "neutral" && series.length === 1
        ? theme[NEUTRAL_INKS[neutralInk]]
        : seriesColor(colorBy, s.id, index, theme);
    const valued = Array.from({ length: count }, (_, i) => i).filter(
      (i) => (s.values[i] ?? null) !== null,
    );
    const runs = isStacked ? reportedRuns : [valued].filter((run) => run.length > 0);
    layers.push({ id: s.id, color, lows, highs, runs });
  }

  if (shape === "bars") {
    // Bars stand on the box's floor, in HTML, so a flush spark's gaps stay one pixel however wide
    // the box, and each bar can read its own value on hover.
    return (
      // The layout comes after the caller's classes, which size the box but never change its
      // display: a cell's `block` would stack the bars into one column.
      <div
        aria-hidden={labels === undefined}
        className={cn(className, "flex items-end", isFlush ? "gap-px" : "gap-0")}
      >
        {Array.from({ length: count }, (_, i) => {
          const segments = layers.flatMap(({ id, color, lows, highs }) => {
            const high = highs[i] ?? null;
            const bottom = lows[i] ?? 0;
            return high !== null && high > bottom
              ? [{ id, color, share: (high - bottom) / (peak || 1) }]
              : [];
          });
          const label = labels?.[i];
          const column = (
            <span
              className="flex h-full min-w-0 flex-1 flex-col-reverse"
              role={label === undefined ? undefined : "img"}
              aria-label={label}
            >
              <BarSegments segments={segments} isFlush={isFlush} />
            </span>
          );
          // Open below a flush spark so the card leaves the tile's value in view.
          return label === undefined ? (
            <Fragment key={i}>{column}</Fragment>
          ) : (
            <InlineTip key={i} tip={label} side={isFlush ? "bottom" : "top"}>
              {column}
            </InlineTip>
          );
        })}
      </div>
    );
  }

  const chart = (
    <svg
      aria-hidden="true"
      viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
      preserveAspectRatio="none"
      className={svgClass}
    >
      {layers.map(({ id, color, lows, highs, runs }) => {
        const isFilled = shape === "area" || (shape === "overlay" && id === topId);
        return (
          <g key={id}>
            {runs.map((run) => {
              // Keep sparse sparks literal until there are at least two interior points.
              if (chartStyle.lines === "smooth" && run.length >= 4) {
                const { stroke, fill } = trendPath(run, x, (i) => y(highs[i] ?? 0), {
                  isSmooth: true,
                  ...(isFilled && { lower: (i: number) => y(lows[i] ?? 0) }),
                });
                return (
                  <g key={run[0]}>
                    {fill !== undefined && <path d={fill} fill={color} fillOpacity={fillOpacity} />}
                    <path
                      d={stroke}
                      fill="none"
                      stroke={color}
                      strokeWidth={1.25}
                      vectorEffect="non-scaling-stroke"
                    />
                  </g>
                );
              }
              const top = runPoints(run, (i) => y(highs[i] ?? 0));
              // The fill's lower edge runs back from the run's last bucket to its first.
              const bottom = runPoints(run, (i) => y(lows[i] ?? 0));
              const bottomEdge = bottom.map((_, k) => bottom[bottom.length - 1 - k] ?? "");
              return (
                <g key={run[0]}>
                  {isFilled && (
                    <polygon
                      points={[...top, ...bottomEdge].join(" ")}
                      fill={color}
                      fillOpacity={fillOpacity}
                    />
                  )}
                  <RunLine points={top} color={color} />
                </g>
              );
            })}
          </g>
        );
      })}
    </svg>
  );
  if (labels === undefined) return chart;
  // A stacked layer's dot sits on its own top, and only where its series has a value.
  const dots = Array.from({ length: count }, (_, i) =>
    layers.flatMap(({ id, color, highs }, index) => {
      const high = highs[i] ?? null;
      return high === null || (series[index]?.values[i] ?? null) === null
        ? []
        : [{ id, color, top: y(high) / HEIGHT }];
    }),
  );
  return <PointHover chart={chart} labels={labels} dots={dots} className={className} />;
}
