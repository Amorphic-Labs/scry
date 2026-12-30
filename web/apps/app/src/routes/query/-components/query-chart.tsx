import { useAppearance } from "#/lib/appearance";
import { TREND_SMOOTHING } from "#/components/charts/trend-path";
import { dataSeriesId } from "#/components/charts/series";
import { ChartFrame } from "#/components/charts/chart-frame";
import { formatAxisTime } from "#/components/charts/format";
import { hasSeriesColor, seriesColor } from "#/components/charts/palette";
import type { ColorBy } from "#/components/charts/palette";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import type { QueryPlot, QueryShape } from "./query-result";

interface QueryChartProps {
  plot: QueryPlot;
  shape: QueryShape;
}

/**
 * How a query's series are colored: one series in the measure's cobalt; one value column split by
 * harnesses or models alone in the app's own harness or model colors; anything else in neutral steps.
 */
function queryColorBy(plot: QueryPlot): ColorBy {
  if (plot.series.length === 1) return "accent";
  if (plot.valueColumns.length !== 1 || plot.splitColumns.length !== 1) return "neutral";
  for (const colorBy of ["harness", "model"] as const) {
    if (plot.series.every(({ name }) => hasSeriesColor(colorBy, name))) return colorBy;
  }
  return "neutral";
}

/** The query's points along its time or category axis, without inventing a calendar bucket for arbitrary SQL. */
export function QueryChart({ plot, shape }: QueryChartProps) {
  const theme = useChartTheme();
  const { chartStyle } = useAppearance();
  const { axis } = plot;
  const colorBy = queryColorBy(plot);
  const colorOf = (series: QueryPlot["series"][number], index: number) =>
    seriesColor(colorBy, colorBy === "neutral" ? series.id : series.name, index, theme);
  const xs = [...new Set(plot.series.flatMap((series) => series.points.map(([x]) => x)))];
  xs.sort((a, b) => a - b);
  const startMs = xs[0] ?? 0;
  const lastMs = xs.at(-1) ?? 0;
  const xName = (x: number) =>
    axis.kind === "time" ? new Date(x).toISOString() : (axis.categories[x] ?? "");
  const axisText = { color: theme.mutedForeground, fontFamily: theme.fontSans, fontSize: 11 };
  const xAxis =
    axis.kind === "time"
      ? {
          type: "time" as const,
          min: startMs,
          max: Math.max(lastMs, startMs + 1000),
          axisLabel: {
            ...axisText,
            hideOverlap: true,
            formatter: (value: number) => formatAxisTime(value, lastMs - startMs),
          },
        }
      : {
          type: "category" as const,
          data: [...axis.categories],
          axisLabel: { ...axisText, hideOverlap: true },
        };
  return (
    <ChartFrame
      state={{ status: "success", data: plot }}
      label="Query visualization"
      emptyMessage="No numeric points to plot."
      size="query"
      legend="key"
      unit="count"
      isTimeChart={axis.kind === "time"}
      isEmpty={(data) => data.series.length === 0}
      draw={(data) => ({
        data: () => {
          const columns = data.series.map((series) => ({
            ...series,
            values: new Map(series.points),
          }));
          return xs.map((x) => ({
            id: String(x),
            title: xName(x),
            rows: columns.map((series) => {
              const value = series.values.get(x) ?? null;
              const hasDuplicateName = columns.some(
                (other) => other.id !== series.id && other.name === series.name,
              );
              return {
                id: series.id,
                name: hasDuplicateName ? `${series.name} (${series.id})` : series.name,
                value: value === null ? "No data" : String(value),
              };
            }),
          }));
        },
        option: {
          animation: false,
          // Let long SQL ticks grow the gutter, with a little clearance at the canvas edge.
          grid: { left: 36, right: 12, top: 24, bottom: 28, outerBounds: { left: 2 } },
          textStyle: { fontFamily: theme.fontSans, color: theme.foreground },
          tooltip: {
            trigger: "axis",
            renderMode: "richText",
            confine: true,
            backgroundColor: theme.popover,
            borderColor: theme.lineStrong,
            textStyle: { color: theme.foreground, fontFamily: theme.fontSans, fontSize: 12 },
          },
          xAxis: {
            ...xAxis,
            axisLine: { lineStyle: { color: theme.axis } },
            splitLine: { show: chartStyle.gridlines === "both", lineStyle: { color: theme.grid } },
          },
          yAxis: {
            type: "value",
            // Several value columns are named by the key instead.
            name: data.valueColumns.length === 1 ? (data.valueColumns[0] ?? "") : "",
            nameTextStyle: { ...axisText, align: "left" },
            nameGap: 10,
            axisLabel: axisText,
            splitLine: { lineStyle: { color: theme.grid } },
          },
          series: data.series.map((series, index) => {
            const values = new Map(series.points);
            // Every shape takes a slot at every x: stacks add by index, a category sits at its
            // index, and a line breaks where its series has no row instead of bridging the gap.
            const slots = xs.map((x) => ({
              x: axis.kind === "time" ? x : xName(x),
              value: values.get(x) ?? null,
            }));
            return {
              id: dataSeriesId(series.id),
              name: series.name,
              type: shape === "line" ? "line" : "bar",
              ...(shape === "stacked" ? { stack: "query" } : {}),
              ...(shape === "line"
                ? {
                    lineStyle: { width: 1.5 },
                    symbol: chartStyle.points ? "circle" : "none",
                    symbolSize: 4,
                    smooth: chartStyle.lines === "smooth" ? TREND_SMOOTHING : false,
                    smoothMonotone: "x" as const,
                  }
                : {}),
              data: slots.map(({ x, value }, place) => {
                const isAlone =
                  value !== null &&
                  (slots[place - 1]?.value ?? null) === null &&
                  (slots[place + 1]?.value ?? null) === null;
                // A point with no neighbour draws no line, so it shows as a dot.
                return shape === "line" && isAlone
                  ? { value: [x, value], symbol: "circle", symbolSize: 4 }
                  : [x, value];
              }),
              itemStyle: { color: colorOf(series, index) },
            };
          }),
        },
        legend: data.series.map((series, index) => ({
          id: series.id,
          name: series.name,
          values: series.points.map(([, value]) => value),
          color: colorOf(series, index),
        })),
      })}
    />
  );
}
