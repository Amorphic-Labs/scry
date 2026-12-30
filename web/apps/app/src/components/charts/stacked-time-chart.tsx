import { useAppearance } from "#/lib/appearance";
import { ChartFrame } from "./chart-frame";
import type { ChartLegendOption, ChartProps } from "./chart-frame";
import { chartDataBuckets, stackedTimeDescription, stackedTimeOption } from "./options";
import type { StackedTimeData, StackedTimeInput } from "./options";
import { seriesColor } from "./palette";
import { hasValues, sumOf } from "./series";
import { useChartTheme } from "./use-chart-theme";

interface StackedTimeChartProps
  extends ChartProps<StackedTimeData>, Omit<StackedTimeInput, "data" | "widthPx"> {
  legend?: ChartLegendOption;
  phoneKeyRows?: number;
}

/**
 * Stacked bars over time, or one line per series, sharing the page's crosshair. Bars draw the
 * previous period's totals dashed, and the tooltip adds the total and the previous period.
 */
export function StackedTimeChart({
  state,
  label,
  emptyMessage,
  shape,
  size = "default",
  legend,
  phoneKeyRows,
  ...input
}: StackedTimeChartProps) {
  const { chartStyle } = useAppearance();
  const theme = useChartTheme();
  return (
    <ChartFrame
      state={state}
      label={label}
      emptyMessage={emptyMessage}
      size={size}
      unit={input.unit}
      moneyKind={input.moneyKind}
      isTimeChart
      legend={legend}
      phoneKeyRows={phoneKeyRows}
      isEmpty={(data) => !hasValues(data.series)}
      draw={(data, { widthPx }) => ({
        data: () => chartDataBuckets(stackedTimeDescription({ ...input, shape, data }, theme)),
        option: stackedTimeOption(
          { ...input, shape, data, ...(widthPx === null ? {} : { widthPx }) },
          chartStyle,
          theme,
        ),
        legend: [
          // Stacked parts key as squares, as their bars and areas draw.
          ...data.series.map((s, i) => ({
            ...s,
            color: seriesColor(input.colorBy, s.id, i, theme),
            ...(shape === "lines" ? {} : { swatch: "square" as const }),
          })),
          // The lines shape compares no totals, so it draws no previous period; the bars' totals
          // add up, so the previous period's entry reads their sum.
          ...(shape === "lines" || data.previous === undefined
            ? []
            : [
                {
                  ...data.previous,
                  overall: sumOf(data.previous.values),
                  id: "previous",
                  role: "previous" as const,
                  color: theme.fg3,
                  swatch: "dashed" as const,
                },
              ]),
        ],
      })}
    />
  );
}
