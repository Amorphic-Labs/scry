import { useAppearance } from "#/lib/appearance";
import { ChartFrame } from "./chart-frame";
import type { ChartLegendOption, ChartProps } from "./chart-frame";
import { chartDataBuckets, categoryBarsDescription, categoryBarsOption } from "./options";
import type { CategoryBarsData, CategoryBarsInput } from "./options";
import { seriesColor } from "./palette";
import { hasValues } from "./series";
import { useChartTheme } from "./use-chart-theme";

interface CategoryBarsChartProps
  extends ChartProps<CategoryBarsData>, Omit<CategoryBarsInput, "data"> {
  legend?: ChartLegendOption;
}

/** Stacked bars by category, such as spend per tool split by harness. */
export function CategoryBarsChart({
  state,
  label,
  emptyMessage,
  size = "default",
  legend,
  ...input
}: CategoryBarsChartProps) {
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
      isTimeChart={false}
      legend={legend}
      isEmpty={(data) => data.categories.length === 0 || !hasValues(data.series)}
      draw={(data) => ({
        data: () => chartDataBuckets(categoryBarsDescription({ ...input, data }, theme)),
        option: categoryBarsOption({ ...input, data }, chartStyle, theme),
        legend: data.series.map((s, i) => ({
          ...s,
          color: input.colors?.[i] ?? seriesColor(input.colorBy, s.id, i, theme),
        })),
      })}
    />
  );
}
