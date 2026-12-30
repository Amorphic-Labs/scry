import { isHarness } from "#/lib/harness";
import { useAppearance } from "#/lib/appearance";
import { ChartFrame } from "./chart-frame";
import type { ChartLegendOption, ChartProps } from "./chart-frame";
import type { LegendEntry } from "./chart-legend";
import {
  chartDataBuckets,
  timeSeriesDescription,
  isReferenceLine,
  lineColors,
  timeSeriesOption,
} from "./options";
import type { TimeSeriesData, TimeSeriesInput } from "./options";
import type { ChartTheme } from "./palette";
import { hasValues } from "./series";
import { useChartTheme } from "./use-chart-theme";

interface TimeSeriesChartProps
  extends ChartProps<TimeSeriesData>, Omit<TimeSeriesInput, "data" | "isQuiet" | "widthPx"> {
  legend?: ChartLegendOption;
  /** Estimated phone key rows for the loading state. */
  phoneKeyRows?: number;
  isKeyPending?: boolean;
}

/**
 * The legend's rows: with a total, its line, its parts and its compared period; else each line.
 * The `values` legend, a monitor's, then adds each threshold dashed in its level's color and the
 * firing bands' tint once; other legends leave those to the lines' own labels.
 */
function legendEntries(
  data: TimeSeriesData,
  input: Omit<TimeSeriesInput, "data">,
  { theme, legend }: { theme: ChartTheme; legend: ChartLegendOption | undefined },
): LegendEntry[] {
  const colors = lineColors(data, input.colorBy, theme);
  const { total } = data;
  const lines: LegendEntry[] =
    total === undefined
      ? data.series.map((s, i) => {
          // The values legend lists lines beside dashes and bands, so each draws as its line.
          let swatch: LegendEntry["swatch"] = legend === "values" ? "line" : undefined;
          if (isReferenceLine(s)) swatch = "dashed";
          else if (input.colorBy === "model") swatch = "model";
          else if (input.colorBy === "harness" && isHarness(s.id)) swatch = "logo";
          return {
            ...s,
            ...(swatch === undefined ? {} : { swatch }),
            color: colors[i] ?? theme.fg1,
          };
        })
      : [
          { ...total.line, role: "total", color: theme.accent, swatch: "line" },
          ...data.series.map((s, i) => {
            let swatch: LegendEntry["swatch"] = total.parts === "lines" ? "line" : "square";
            if (input.colorBy === "model") swatch = "model";
            else if (input.colorBy === "harness" && isHarness(s.id)) swatch = "logo";
            return { ...s, color: colors[i] ?? theme.fg1, swatch };
          }),
          ...(total.previous === null
            ? []
            : [
                {
                  ...total.previous,
                  role: "previous" as const,
                  color: theme.fg3,
                  swatch: "dashed" as const,
                },
              ]),
        ];
  const thresholds = (input.thresholds ?? []).map((threshold): LegendEntry => ({
    id: `threshold-${threshold.level}`,
    role: "annotation",
    name: threshold.label,
    values: [],
    color: theme[threshold.level],
    swatch: "dashed",
  }));
  const firings: LegendEntry[] =
    (input.firings ?? []).length === 0
      ? []
      : [
          {
            id: "firing",
            role: "annotation",
            name: "Firing, shaded by severity",
            values: [],
            color: theme.criticalTint,
            swatch: "band",
          },
        ];
  return legend === "values" ? [...lines, ...thresholds, ...firings] : lines;
}

/**
 * Lines over time, sharing the page's crosshair, with optional thresholds, event marks and firing
 * bands; a hero draws a total over its parts.
 */
export function TimeSeriesChart({
  state,
  label,
  emptyMessage,
  size = "default",
  legend,
  phoneKeyRows,
  isKeyPending,
  ...input
}: TimeSeriesChartProps) {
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
      isKeyPending={isKeyPending}
      isEmpty={(data) =>
        !hasValues(data.total === undefined ? data.series : [...data.series, data.total.line])
      }
      draw={(data, { widthPx }) => ({
        data: () => chartDataBuckets(timeSeriesDescription({ ...input, data }, theme)),
        option: timeSeriesOption(
          { ...input, data, isQuiet: size === "hero", ...(widthPx === null ? {} : { widthPx }) },
          chartStyle,
          theme,
        ),
        legend: legendEntries(data, input, { theme, legend }),
      })}
    />
  );
}
