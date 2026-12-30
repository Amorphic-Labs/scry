// @vitest-environment node
import { BarChart, LineChart } from "echarts/charts";
import { GridComponent } from "echarts/components";
import { init, use } from "echarts/core";
import { SVGRenderer } from "echarts/renderers";
import { describe, expect, test } from "vite-plus/test";
import { CHART_STYLE_PRESETS } from "#/lib/appearance";
import { stackedTimeOption, timeSeriesOption, timeTickValues } from "./options";
import type { ChartOption } from "./options";
import type { ChartTheme } from "./palette";

/** The tests' bucket, as the API names it. */
const FOUR_HOURLY = { count: 4, unit: "hour", time_zone: "UTC" } as const;

use([BarChart, LineChart, GridComponent, SVGRenderer]);

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const THEME: ChartTheme = {
  isDark: false,
  card: "#ffffff",
  popover: "#ffffff",
  hover: "#f6f6f6",
  line: "#efefef",
  lineStrong: "#e0e0e0",
  line3: "#8a8a8a",
  grid: "#f1f1f1",
  axis: "#dedede",
  foreground: "#111111",
  fg1: "#4f4f4f",
  mutedForeground: "#6b6b6b",
  fg3: "#a3a3a3",
  accent: "#087c56",
  critical: "#c4302b",
  warning: "#965a00",
  criticalTint: "#fcecea",
  warningTint: "#fbf1e0",
  harnesses: {
    "claude-code": "#d97757",
    codex: "#2a78d6",
    antigravity: "#319e4e",
    "grok-build": "#736cd3",
  },

  modelShades: [],
  neutralSteps: [],
  fontSans: "sans-serif",
  fontMono: "monospace",
};
const START = new Date(2026, 9, 26).getTime();
const TIMES = Array.from({ length: 42 }, (_, i) => START + i * 4 * HOUR);

/** Where `option` draws `timeMs`, on a canvas 600px wide. */
function pixelOf(timeMs: number, option: ChartOption): number {
  const chart = init(null, null, { renderer: "svg", ssr: true, width: 600, height: 200 });
  chart.setOption(option);
  const [x] = chart.convertToPixel({ xAxisIndex: 0, yAxisIndex: 0 }, [timeMs, 0]);
  chart.dispose();
  return x ?? Number.NaN;
}

/** A line chart of `peak`-high data. */
function lineChart(peak: number, yTitle?: string): ChartOption {
  return timeSeriesOption(
    {
      data: {
        bucket: FOUR_HOURLY,
        times: TIMES,
        series: [{ id: "claude-code", name: "Claude", values: TIMES.map(() => peak) }],
      },
      unit: "usd",
      colorBy: "harness",
      ...(yTitle === undefined ? {} : { yTitle }),
    },
    CHART_STYLE_PRESETS.default,
    THEME,
  );
}

describe("time axis", () => {
  test("two charts of different heights draw one time at the same x", () => {
    const time = TIMES[10] ?? 0;
    expect(pixelOf(time, lineChart(9))).toBe(pixelOf(time, lineChart(50_000, "$ per 4 hours")));
  });

  test("a bar chart draws one time at the same x as a line chart", () => {
    const bars = stackedTimeOption(
      {
        data: {
          bucket: FOUR_HOURLY,
          times: TIMES,
          series: [{ id: "opus", name: "Opus", values: TIMES.map(() => 4) }],
          totalSplit: null,
        },
        unit: "usd",
        colorBy: "model",
        shape: "bars",
      },
      CHART_STYLE_PRESETS.default,
      THEME,
    );
    for (const time of [TIMES[0] ?? 0, TIMES[10] ?? 0, TIMES.at(-1) ?? 0]) {
      expect(pixelOf(time, bars)).toBe(pixelOf(time, lineChart(9)));
    }
  });

  test("a week ticks at every day's midnight on a wide chart and every second day on a phone", () => {
    const min = START - 2 * HOUR;
    const max = START + 7 * DAY - 2 * HOUR;
    const days = (ticks: number[]) => ticks.map((tick) => new Date(tick).getDate());
    expect(days(timeTickValues(min, max, 700))).toEqual([26, 27, 28, 29, 30, 31, 1]);
    // Even steps across a month's end: no "31 Sat 1 Sun" pair.
    expect(days(timeTickValues(min, max, 340))).toEqual([26, 28, 30, 1]);
  });

  test("a day ticks on round clock hours", () => {
    const ticks = timeTickValues(START + 30 * 60_000, START + DAY, 600);
    expect(ticks.map((tick) => new Date(tick).getHours())).toEqual([3, 6, 9, 12, 15, 18, 21, 0]);
  });

  test("a narrow phone keeps three dates visible across a week or a month", () => {
    const start = START - 2 * HOUR;
    for (const days of [7, 30]) {
      expect(timeTickValues(start, start + days * DAY, 270)).toHaveLength(3);
    }
  });
});
