import { useAppearance } from "#/lib/appearance";
import { ChartFrame } from "./chart-frame";
import type { ChartLegendOption, ChartProps } from "./chart-frame";
import { chartDataBuckets, percentileDescription, percentileOption } from "./options";
import type { PercentileData, PercentileInput, PercentileOverall } from "./options";
import { seriesColor } from "./palette";
import { hasValues } from "./series";
import { useChartTheme } from "./use-chart-theme";

interface PercentileChartProps extends ChartProps<PercentileData>, Omit<PercentileInput, "data"> {
  /** `none` where a table under the chart already names every series. */
  legend?: ChartLegendOption;
}

/**
 * Percentiles over time, sharing the page's crosshair: one group as a p50 line in a shaded
 * p50–p95 band with p99 dashed, or several groups as p50 solid and p95 dashed each.
 */
export function PercentileChart({
  state,
  label,
  emptyMessage,
  size = "default",
  legend,
  ...input
}: PercentileChartProps) {
  const { chartStyle } = useAppearance();
  const theme = useChartTheme();
  return (
    <ChartFrame
      state={state}
      label={label}
      emptyMessage={emptyMessage}
      size={size}
      legend={legend}
      phoneKeyRows={2}
      unit={input.unit}
      isTimeChart
      isEmpty={(data) => !hasValues(data.groups.map((g) => ({ values: g.p50 })))}
      draw={(data) => ({
        data: () => chartDataBuckets(percentileDescription({ ...input, data }, theme)),
        option: percentileOption({ ...input, data }, chartStyle, theme),
        // One row per drawn percentile, dashed as on the chart: one group's p95 tops its band and
        // its p99 is dashed; compared groups draw only p50 and a dashed p95.
        legend: data.groups.flatMap((g, i) => {
          const color = seriesColor(input.colorBy, g.id, i, theme);
          const isCompare = data.groups.length > 1;
          const overall = (percentile: keyof PercentileOverall) =>
            g.overall === undefined ? {} : { overall: g.overall[percentile] };
          return [
            { id: `${g.id}-p50`, name: `${g.name} p50`, color, values: g.p50, ...overall("p50") },
            {
              id: `${g.id}-p95`,
              name: `${g.name} p95`,
              color,
              values: g.p95,
              ...(isCompare ? { swatch: "dashed" as const } : {}),
              ...overall("p95"),
            },
            ...(isCompare
              ? []
              : [
                  {
                    id: `${g.id}-p99`,
                    name: `${g.name} p99`,
                    color,
                    values: g.p99,
                    swatch: "dashed" as const,
                    ...overall("p99"),
                  },
                ]),
          ];
        }),
      })}
    />
  );
}
