import { BarChart, LineChart } from "echarts/charts";
import { GridComponent, MarkLineComponent } from "echarts/components";
import { init, use } from "echarts/core";
import { SVGRenderer } from "echarts/renderers";
import { describe, expect, test } from "vite-plus/test";
import { CHART_STYLE_PRESETS } from "#/lib/appearance";
import type { ChartStyle } from "#/lib/appearance";
import {
  categoryBarsOption,
  centres,
  categoryBarsDescription,
  percentileOption,
  stackedTimeOption,
  timeAxisSpan,
  timeSeriesOption,
  timeTickValues,
} from "./options";
import type { CalendarBucketOutput } from "@scry/api/model";
import type { ChartEvent, ChartOption, CategoryBarsInput } from "./options";
import type { ChartTheme } from "./palette";

/** The tests' bucket, as the API names it. */
const HOURLY = { count: 1, unit: "hour", time_zone: "UTC" } as const;

const LIGHT: ChartTheme = {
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
  mutedForeground: "#737373",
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

  modelShades: ["#c95a37", "#e29e47", "#c5617c", "#1b4c9e", "#4f9be6"],
  neutralSteps: ["#333333", "#5c5c5c", "#7a7a7a", "#8f8f8f"],
  fontSans: "Geist Variable",
  fontMono: "Geist Mono Variable",
};
const DARK: ChartTheme = {
  ...LIGHT,
  isDark: true,
  harnesses: {
    "claude-code": "#d0683f",
    codex: "#3a86e6",
    antigravity: "#34a853",
    "grok-build": "#8c86dc",
  },

  modelShades: ["#cf5f37", "#eaa955", "#d06d88", "#2f6fd0", "#86c0f6"],
};
const STYLE = CHART_STYLE_PRESETS.default;

use([BarChart, LineChart, GridComponent, MarkLineComponent, SVGRenderer]);

const HOUR = 3_600_000;
const TIMES = [0, HOUR, 2 * HOUR];

/** A named vertical mark at `at` as its markLine holds it: a dashed line up to a square head. */
function namedMark(at: number, label: Record<string, unknown>) {
  return [
    { coord: [at, Number.NEGATIVE_INFINITY], symbol: "none", lineStyle: { type: [3, 3] }, label },
    { coord: [at, Number.POSITIVE_INFINITY], symbol: "rect" },
  ];
}

test("missing buckets do not widen the time axis beyond its first bucket's start and last bucket's end", () => {
  const endMs = 7 * 24 * HOUR;
  const option = stackedTimeOption(
    {
      data: {
        bucket: { count: 6, unit: "hour", time_zone: "UTC" },
        times: [0, 6 * 24 * HOUR + 18 * HOUR, endMs],
        series: [{ id: "matches", name: "Matches", values: [null, 2, null] }],
        totalSplit: null,
      },
      unit: "count",
      colorBy: "neutral",
      shape: "bars",
    },
    STYLE,
    LIGHT,
  );
  expect(timeAxisSpan(option)).toEqual({ minMs: 0, maxMs: endMs + 6 * HOUR });
});

test("centres preserve a missing hour and a longer bucket across the fall clock change", () => {
  const sparse = {
    times: [0, 2 * HOUR],
    bucket: { count: 1, unit: "hour", time_zone: "UTC" },
  } as const;
  expect(centres(sparse)).toEqual([HOUR / 2, 2.5 * HOUR]);

  // In Los Angeles the two local hours after midnight include the repeated 1 am.
  const start = Date.parse("2026-11-01T07:00:00Z");
  const bucket = { count: 2, unit: "hour", time_zone: "America/Los_Angeles" } as const;
  expect(centres({ times: [start, start + 3 * HOUR], bucket })).toEqual([
    start + 1.5 * HOUR,
    start + 4 * HOUR,
  ]);
});

test("a time axis keeps its edge labels inside the plot", () => {
  const option = stackedTimeOption(
    {
      data: {
        bucket: { count: 1, unit: "hour", time_zone: "UTC" },
        times: TIMES,
        series: [{ id: "a", name: "A", values: [1, 2, 3] }],
        totalSplit: null,
      },
      unit: "count",
      colorBy: "neutral",
      shape: "bars",
    },
    STYLE,
    LIGHT,
  );
  const axis = option.xAxis;
  if (axis === undefined || Array.isArray(axis)) throw new Error("expected one x axis");
  expect(axis.axisLabel).toMatchObject({ alignMinLabel: "left", alignMaxLabel: "right" });
});

function seriesOf(option: ChartOption) {
  return [option.series ?? []].flat();
}

/** The tooltip text for a hover on bucket `dataIndex`, one entry per row. */
function tooltipRows(option: ChartOption, dataIndex: number): string[] {
  const { tooltip } = option;
  if (tooltip === undefined || Array.isArray(tooltip)) throw new Error("the option has no tooltip");
  const { formatter } = tooltip;
  if (typeof formatter !== "function") throw new Error("the tooltip has no formatter");
  const html: unknown = Reflect.apply(formatter, undefined, [[{ dataIndex }]]);
  const box = document.createElement("div");
  box.innerHTML = typeof html === "string" ? html : "";
  return [...box.querySelectorAll("div")]
    .filter((row) => row.querySelector("div") === null)
    .map((row) => [...row.children].map((cell) => cell.textContent).join(" | ") || row.textContent);
}

/** The y axis's label for a tick at `value`. */
function yTick(option: ChartOption, value: number): unknown {
  const { yAxis } = option;
  if (yAxis === undefined || Array.isArray(yAxis)) throw new Error("one y axis expected");
  const formatter: unknown = yAxis.axisLabel?.formatter;
  if (typeof formatter !== "function") throw new Error("the y axis has no tick formatter");
  return Reflect.apply(formatter, undefined, [value]);
}

describe("series colors", () => {
  test("harness series take the harness colors in each theme", () => {
    const data = {
      bucket: HOURLY,
      times: TIMES,
      series: [
        { id: "codex", name: "Codex", values: [1, 2, 3] },
        { id: "claude-code", name: "Claude Code", values: [3, 2, 1] },
      ],
    };
    const input = { data, unit: "usd", colorBy: "harness" } as const;
    expect(seriesOf(timeSeriesOption(input, STYLE, LIGHT)).map((s) => s.color)).toEqual([
      "#2a78d6",
      "#d97757",
    ]);
    expect(seriesOf(timeSeriesOption(input, STYLE, DARK)).map((s) => s.color)).toEqual([
      "#3a86e6",
      "#d0683f",
    ]);
  });

  test("versions use spare creator shades without displacing a named family", () => {
    const models = ["gpt-5", "gpt-5.1", "sonnet-4", "sonnet-4.5", "opus-4"];
    const data = {
      bucket: HOURLY,
      times: TIMES,
      series: models.map((id) => ({ id, name: id, values: [1, 1, 1] })),
    };
    const input = { data, unit: "count", colorBy: "model" } as const;
    for (const theme of [LIGHT, DARK]) {
      const shades = theme.modelShades;
      expect(seriesOf(timeSeriesOption(input, STYLE, theme)).map((s) => s.color)).toEqual([
        shades[4],
        shades[3],
        shades[1],
        shades[2],
        shades[0],
      ]);
    }
  });

  test("model series take their vendor's shades, light and dark", () => {
    const models = [
      "claude-opus-4-1",
      "claude-sonnet-4-5",
      "claude-haiku-4-5",
      "gpt-5-codex",
      "gpt-5",
    ];
    const data = {
      bucket: HOURLY,
      times: TIMES,
      series: models.map((id) => ({ id, name: id, values: [1, 1, 1] })),
    };
    const input = { data, unit: "count", colorBy: "model" } as const;
    expect(seriesOf(timeSeriesOption(input, STYLE, LIGHT)).map((s) => s.color)).toEqual([
      "#c95a37",
      "#e29e47",
      "#c5617c",
      "#1b4c9e",
      "#4f9be6",
    ]);
    expect(seriesOf(timeSeriesOption(input, STYLE, DARK)).map((s) => s.color)).toEqual([
      "#cf5f37",
      "#eaa955",
      "#d06d88",
      "#2f6fd0",
      "#86c0f6",
    ]);
  });

  test("ranked GPT versions use the strongest OpenAI shade first", () => {
    const series = ["gpt-5", "gpt-5.1"].map((id) => ({ id, name: id, values: [1, 1, 1] }));
    const total = {
      line: { id: "total", name: "Total", values: [2, 2, 2] },
      previous: null,
      parts: "stacked",
    } as const;
    const data = { bucket: HOURLY, times: TIMES, series, total };
    for (const theme of [LIGHT, DARK]) {
      const option = timeSeriesOption({ data, unit: "count", colorBy: "model" }, STYLE, theme);
      expect(
        seriesOf(option)
          .slice(0, 2)
          .map((s) => s.color),
      ).toEqual(theme.modelShades.slice(3, 5));
    }
  });

  test("other series take neutral steps, strongest first, and an unknown model is muted", () => {
    const series = ["a", "b", "c"].map((id) => ({ id, name: id, values: [1, 2, 3] }));
    const neutral = {
      data: { bucket: HOURLY, times: TIMES, series },
      unit: "count",
      colorBy: "neutral",
    } as const;
    expect(seriesOf(timeSeriesOption(neutral, STYLE, LIGHT)).map((s) => s.color)).toEqual([
      "#333333",
      "#5c5c5c",
      "#7a7a7a",
    ]);
    const unknown = { ...neutral, colorBy: "model" } as const;
    expect(seriesOf(timeSeriesOption(unknown, STYLE, LIGHT))[0]?.color).toBe(LIGHT.fg3);
  });
});

describe("time series", () => {
  const data = {
    bucket: HOURLY,
    times: TIMES,
    series: [
      { id: "claude-code", name: "Claude Code", values: [1.31, null, 4] },
      { id: "codex", name: "Codex", values: [2.5, 0.5, 1] },
      { id: "forecast", name: "Forecast", values: [2, 2, 2], reference: { seriesId: null } },
    ],
  };

  test("never animates, and a reference series draws dashed", () => {
    const option = timeSeriesOption({ data, unit: "usd", colorBy: "harness" }, STYLE, LIGHT);
    expect(option["animation"]).toBe(false);
    expect(seriesOf(option).map((s) => ("lineStyle" in s ? s.lineStyle.type : null))).toEqual([
      "solid",
      "solid",
      [4, 3],
    ]);
  });

  test("the tooltip shows the time, each series with a value largest first, then references", () => {
    const option = timeSeriesOption({ data, unit: "usd", colorBy: "harness" }, STYLE, LIGHT);
    const rows = tooltipRows(option, 0);
    expect(rows.slice(1)).toEqual(["Codex | $2.50", "Claude Code | $1.31", "Forecast | $2.00"]);
    expect(tooltipRows(option, 1).slice(1)).toEqual(["Codex | $0.50", "Forecast | $2.00"]);
  });

  test("a series' detail for a bucket reads under its value, and only in that bucket", () => {
    const detailed = {
      ...data,
      series: data.series.map((s) =>
        s.id === "codex"
          ? { ...s, bucketDetails: ["API $2.00 · Plan value $0.50", null, null] }
          : s,
      ),
    };
    const option = timeSeriesOption(
      { data: detailed, unit: "usd", colorBy: "harness" },
      STYLE,
      LIGHT,
    );
    expect(tooltipRows(option, 0).slice(1)).toEqual([
      "Codex | $2.50",
      "API $2.00 · Plan value $0.50",
      "Claude Code | $1.31",
      "Forecast | $2.00",
    ]);
    expect(tooltipRows(option, 1).slice(1)).toEqual(["Codex | $0.50", "Forecast | $2.00"]);
  });

  test("a reference series sits under a hairline with a dashed swatch", () => {
    const option = timeSeriesOption({ data, unit: "usd", colorBy: "harness" }, STYLE, LIGHT);
    const { tooltip } = option;
    if (
      tooltip === undefined ||
      Array.isArray(tooltip) ||
      typeof tooltip.formatter !== "function"
    ) {
      throw new Error("the option has no tooltip formatter");
    }
    const box = document.createElement("div");
    box.innerHTML = String(Reflect.apply(tooltip.formatter, undefined, [[{ dataIndex: 0 }]]));
    const footer = box.querySelector(".border-t");
    expect(footer?.textContent).toBe("Forecast$2.00");
    expect(footer?.querySelector(".border-dashed")).not.toBeNull();
  });

  test("a split chart's previous period draws one faint dashed line per series, in its color", () => {
    const split = {
      bucket: HOURLY,
      times: TIMES,
      series: [
        { id: "claude-code", name: "Claude Code", values: [1, 2, 3] },
        { id: "codex", name: "Codex", values: [1, 1, 1] },
        {
          id: "claude-previous",
          name: "Claude Code, previous",
          values: [2, 2, 2],
          reference: { seriesId: "claude-code" },
        },
        {
          id: "codex-previous",
          name: "Codex, previous",
          values: [1, 0.5, 1],
          reference: { seriesId: "codex" },
        },
      ],
    };
    const option = timeSeriesOption({ data: split, unit: "usd", colorBy: "harness" }, STYLE, LIGHT);
    expect(seriesOf(option).map((s) => [s.color, "lineStyle" in s ? s.lineStyle : null])).toEqual([
      [LIGHT.harnesses["claude-code"], { width: 1.5, type: "solid" }],
      [LIGHT.harnesses.codex, { width: 1.5, type: "solid" }],
      [LIGHT.harnesses["claude-code"], { width: 1, type: [4, 3], opacity: 0.7 }],
      [LIGHT.harnesses.codex, { width: 1, type: [4, 3], opacity: 0.7 }],
    ]);
    expect(tooltipRows(option, 1).slice(1)).toEqual([
      "Claude Code | $2.00",
      "Codex | $1.00",
      "Claude Code, previous | $2.00",
      "Codex, previous | $0.50",
    ]);
  });

  test("overlaid lines shade only the series with the largest total, lighter in the dark", () => {
    const input = { data, unit: "usd", colorBy: "harness", isQuiet: true } as const;
    const shaded = (theme: ChartTheme) =>
      seriesOf(timeSeriesOption(input, STYLE, theme)).map((s) =>
        "areaStyle" in s ? s.areaStyle : null,
      );
    // Claude Code totals $5.31 against Codex's $4.00; the forecast is a reference.
    expect(shaded(LIGHT)).toEqual([
      { color: LIGHT.harnesses["claude-code"], opacity: 0.1 },
      null,
      null,
    ]);
    expect(shaded(DARK)).toEqual([
      { color: DARK.harnesses["claude-code"], opacity: 0.08 },
      null,
      null,
    ]);
  });

  test("a bucket without a value is bridged by the line instead of breaking it", () => {
    const option = timeSeriesOption({ data, unit: "usd", colorBy: "harness" }, STYLE, LIGHT);
    expect(seriesOf(option).map((s) => ("connectNulls" in s ? s.connectNulls : null))).toEqual([
      true,
      true,
      true,
    ]);
  });

  test("a series broken at gaps leaves its empty buckets unbridged while the others bridge theirs", () => {
    const [first, ...rest] = data.series;
    if (first === undefined) throw new Error("the fixture has no series");
    const broken = { ...data, series: [{ ...first, isBrokenAtGaps: true }, ...rest] };
    const option = timeSeriesOption(
      { data: broken, unit: "usd", colorBy: "harness" },
      STYLE,
      LIGHT,
    );
    expect(seriesOf(option).map((s) => ("connectNulls" in s ? s.connectNulls : null))).toEqual([
      false,
      true,
      true,
    ]);
  });

  test("series names are escaped in the tooltip", () => {
    const named = {
      bucket: HOURLY,
      times: [0],
      series: [{ id: "x", name: "<b>x</b>", values: [1] }],
    };
    const option = timeSeriesOption(
      { data: named, unit: "count", colorBy: "neutral" },
      STYLE,
      LIGHT,
    );
    expect(tooltipRows(option, 0)[1]).toBe("<b>x</b> | 1");
  });

  test("the chart style sets smoothing, gridlines and end labels", () => {
    const input = { data, unit: "usd", colorBy: "harness" } as const;
    const smooth = timeSeriesOption(input, STYLE, LIGHT);
    expect(seriesOf(smooth)[0]).toMatchObject({ smooth: 0.4 });
    expect(smooth.xAxis).toMatchObject({ splitLine: { show: false } });

    const detailed = timeSeriesOption(input, CHART_STYLE_PRESETS.detailed, LIGHT);
    expect(seriesOf(detailed)[0]).toMatchObject({ smooth: false });
    expect(detailed.xAxis).toMatchObject({ splitLine: { show: true } });

    const labelled = timeSeriesOption(input, CHART_STYLE_PRESETS.labelled, LIGHT);
    expect(seriesOf(labelled)[0]).toMatchObject({ endLabel: { show: true } });
  });

  test("a chart that asks for straight lines draws them under a smooth reader style", () => {
    const option = timeSeriesOption(
      { data, unit: "percent", colorBy: "neutral", lines: "straight" },
      STYLE,
      LIGHT,
    );
    expect(STYLE.lines).toBe("smooth");
    expect(seriesOf(option)).not.toHaveLength(0);
    for (const series of seriesOf(option)) expect(series).toMatchObject({ smooth: false });
  });

  test("each threshold draws a dashed line in its level's color with its label", () => {
    const option = timeSeriesOption(
      {
        data,
        unit: "percent",
        colorBy: "harness",
        thresholds: [
          { value: 90, label: "Alert at 90%", level: "critical" },
          { value: 60, label: "Warn at 60%", level: "warning" },
        ],
      },
      STYLE,
      LIGHT,
    );
    expect(seriesOf(option)[0]).toMatchObject({
      markLine: {
        data: [
          { yAxis: 90, lineStyle: { color: LIGHT.critical }, label: { formatter: "Alert at 90%" } },
          { yAxis: 60, lineStyle: { color: LIGHT.warning }, label: { formatter: "Warn at 60%" } },
        ],
      },
    });
  });

  test.each(["count", "ms", "usd"] as const)(
    "a %s chart draws a threshold line above every value",
    (unit) => {
      const option = timeSeriesOption(
        {
          data: {
            bucket: HOURLY,
            times: TIMES,
            series: [{ id: "a", name: "A", values: [1, 2, 3] }],
          },
          unit,
          colorBy: "neutral",
          thresholds: [{ value: 10, label: "Critical 10", level: "critical" }],
        },
        STYLE,
        LIGHT,
      );
      const chart = init(null, null, { renderer: "svg", ssr: true, width: 600, height: 200 });
      chart.setOption({ ...option, animation: false });
      expect(chart.renderToSVGString()).toContain("Critical 10");
      chart.dispose();
    },
  );

  test("two close thresholds put their labels at opposite ends of the chart", () => {
    const option = timeSeriesOption(
      {
        data,
        unit: "count",
        colorBy: "harness",
        thresholds: [
          { value: 1, label: "Critical 1", level: "critical" },
          { value: 2, label: "Warning 2", level: "warning" },
        ],
      },
      STYLE,
      LIGHT,
    );
    expect(seriesOf(option)[0]).toMatchObject({
      markLine: {
        data: [{ label: { position: "insideEndTop" } }, { label: { position: "insideStartTop" } }],
      },
    });
  });

  test("y ticks are formatted in the chart's unit, one unit per axis", () => {
    const latency = {
      bucket: HOURLY,
      times: TIMES,
      series: [{ id: "claude-code", name: "p50", values: [400, 2500] }],
    };
    const option = timeSeriesOption(
      { data: latency, unit: "ms", colorBy: "harness" },
      STYLE,
      LIGHT,
    );
    expect([0, 500, 1500].map((tick) => yTick(option, tick))).toEqual(["0 s", "0.5 s", "1.5 s"]);

    const fast = timeSeriesOption({ data, unit: "ms", colorBy: "harness" }, STYLE, LIGHT);
    expect(yTick(fast, 0)).toBe("0 ms");

    const spend = timeSeriesOption({ data, unit: "usd", colorBy: "harness" }, STYLE, LIGHT);
    expect([2.5, 30_000].map((tick) => yTick(spend, tick))).toEqual(["$2.50", "$30K"]);

    const attempts = timeSeriesOption({ data, unit: "multiple", colorBy: "harness" }, STYLE, LIGHT);
    expect([1, 1.25].map((tick) => yTick(attempts, tick))).toEqual(["1", "1.25"]);

    const rate = timeSeriesOption(
      { data, unit: "tokens-per-second", colorBy: "harness" },
      STYLE,
      LIGHT,
    );
    expect(yTick(rate, 40)).toBe("40/s");
  });

  test.each([LIGHT, DARK])(
    "signed duration ticks use the largest magnitude in a mixed axis",
    (theme) => {
      const option = timeSeriesOption(
        {
          data: {
            bucket: HOURLY,
            times: TIMES,
            series: [{ id: "remaining", name: "Remaining", values: [-491_440_601, 300_000, null] }],
          },
          unit: "ms",
          colorBy: "neutral",
        },
        STYLE,
        theme,
      );
      expect([-360_000_000, 0, 3_600_000].map((tick) => yTick(option, tick))).toEqual([
        "-100 h",
        "0 h",
        "1 h",
      ]);
    },
  );

  test.each([LIGHT, DARK])(
    "rendered signed duration ticks retain their quantity and unit",
    (theme) => {
      const chart = init(null, null, { renderer: "svg", ssr: true, width: 900, height: 250 });
      try {
        chart.setOption(
          timeSeriesOption(
            {
              data: {
                bucket: HOURLY,
                times: TIMES,
                series: [
                  { id: "remaining", name: "Remaining", values: [-900_000_000, 300_000_000, null] },
                ],
              },
              unit: "ms",
              colorBy: "neutral",
            },
            STYLE,
            theme,
          ),
        );
        const svg = chart.renderToSVGString();
        expect(svg).toContain(">-166.7 h</text>");
        expect(svg).not.toContain("...</text>");
      } finally {
        chart.dispose();
      }
    },
  );

  test("money ticks drop their cents once every tick is whole", () => {
    const week = {
      bucket: HOURLY,
      times: TIMES,
      series: [{ id: "claude-code", name: "Claude Code", values: [4, 15] }],
    };
    const spend = timeSeriesOption({ data: week, unit: "usd", colorBy: "harness" }, STYLE, LIGHT);
    expect([0, 5, 15].map((tick) => yTick(spend, tick))).toEqual(["$0", "$5", "$15"]);
  });

  test("every chart's tick labels take one width, so plots start at the same x", () => {
    const narrow = timeSeriesOption({ data, unit: "percent", colorBy: "harness" }, STYLE, LIGHT);
    const wide = stackedTimeOption(
      { data: { ...data, totalSplit: null }, unit: "usd", colorBy: "harness", shape: "bars" },
      STYLE,
      LIGHT,
    );
    const labelWidth = (option: ChartOption) =>
      Array.isArray(option.yAxis) ? null : option.yAxis?.axisLabel?.width;
    expect(labelWidth(narrow)).toBe(labelWidth(wide));
    expect(labelWidth(narrow)).toBeGreaterThan(0);
  });

  test("a tooltip's title runs to the next point's start, and the last point's bucket end", () => {
    // Los Angeles's 2h buckets from 00:00 PDT on 2026-11-01 start again at 02:00 PST, three
    // hours on; the title reads the end on the reader's clock.
    const at = (time: string) => Date.parse(time);
    const times = [
      at("2026-11-01T07:00:00Z"),
      at("2026-11-01T10:00:00Z"),
      at("2026-11-01T12:00:00Z"),
    ];
    const option = timeSeriesOption(
      {
        data: {
          ...data,
          bucket: { count: 2, unit: "hour", time_zone: "America/Los_Angeles" },
          times,
        },
        unit: "usd",
        colorBy: "harness",
      },
      STYLE,
      LIGHT,
    );
    const clock = new Intl.DateTimeFormat("en-US", {
      hour: "2-digit",
      minute: "2-digit",
      hourCycle: "h23",
    });
    const ends = [0, 1, 2].map((index) => tooltipRows(option, index)[0]?.split("–")[1]);
    expect(ends).toEqual(
      ["2026-11-01T10:00:00Z", "2026-11-01T12:00:00Z", "2026-11-01T14:00:00Z"].map((end) =>
        clock.format(at(end)),
      ),
    );
  });

  test("lines and bars span the same time domain, so the synced crosshair lands on one time", () => {
    const lines = timeSeriesOption({ data, unit: "usd", colorBy: "harness" }, STYLE, LIGHT);
    const bars = stackedTimeOption(
      { data: { ...data, totalSplit: null }, unit: "usd", colorBy: "harness", shape: "bars" },
      STYLE,
      LIGHT,
    );
    expect(lines.xAxis).toMatchObject({ min: 0, max: 3 * HOUR });
    expect(bars.xAxis).toMatchObject({ min: 0, max: 3 * HOUR });
  });

  test("the axis runs from the first bucket's start to the last bucket's end", () => {
    const axis = (bucket: CalendarBucketOutput, times: readonly number[]) =>
      timeSeriesOption(
        { data: { ...data, bucket, times }, unit: "usd", colorBy: "harness" },
        STYLE,
        LIGHT,
      ).xAxis;
    expect(axis(HOURLY, [0])).toMatchObject({ min: 0, max: HOUR });
    // Los Angeles's last 2h bucket here starts at 04:00 PST and ends at 06:00 PST.
    const fallBack = [
      Date.parse("2026-11-01T07:00:00Z"),
      Date.parse("2026-11-01T10:00:00Z"),
      Date.parse("2026-11-01T12:00:00Z"),
    ];
    const twoHours = { count: 2, unit: "hour", time_zone: "America/Los_Angeles" } as const;
    expect(axis(twoHours, fallBack)).toMatchObject({
      min: Date.parse("2026-11-01T07:00:00Z"),
      max: Date.parse("2026-11-01T14:00:00Z"),
    });
  });

  test("a stretch a source didn't report draws a labelled band", () => {
    const gaps = [{ startMs: 0, endMs: HOUR, label: "No Codex data" }];
    const lines = timeSeriesOption({ data, unit: "usd", colorBy: "harness", gaps }, STYLE, LIGHT);
    const bars = stackedTimeOption(
      {
        data: { ...data, totalSplit: null },
        unit: "usd",
        colorBy: "harness",
        shape: "bars",
        gaps,
      },
      STYLE,
      LIGHT,
    );
    for (const option of [lines, bars]) {
      const [first, ...rest] = seriesOf(option);
      expect(first?.markArea?.data).toEqual([
        [{ name: "No Codex data", xAxis: 0 }, { xAxis: HOUR }],
      ]);
      expect(rest.some((s) => "markArea" in s)).toBe(false);
    }
  });

  test("a fixed y maximum steps evenly up to it", () => {
    const option = timeSeriesOption(
      { data, unit: "percent", colorBy: "harness", yMax: 100 },
      STYLE,
      LIGHT,
    );
    expect(option.yAxis).toMatchObject({ max: 100, interval: 25 });
  });

  test("a size's y axis steps by a round number of its binary unit", () => {
    const yAxis = (values: number[]) =>
      timeSeriesOption(
        {
          data: {
            bucket: HOURLY,
            times: TIMES,
            series: [{ id: "memory", name: "Memory", values }],
          },
          unit: "bytes",
          colorBy: "neutral",
        },
        STYLE,
        LIGHT,
      ).yAxis;
    // 1.9 GiB reads in GiB, a quarter of it rounded up to 0.5 GiB, up to 2 GiB.
    expect(yAxis([0.4 * 1024 ** 3, 1.9 * 1024 ** 3, 1.2 * 1024 ** 3])).toMatchObject({
      max: 2 * 1024 ** 3,
      interval: 0.5 * 1024 ** 3,
    });
    expect(yAxis([300 * 1024 ** 2, 700 * 1024 ** 2, 500 * 1024 ** 2])).toMatchObject({
      max: 800 * 1024 ** 2,
      interval: 200 * 1024 ** 2,
    });
  });

  test("a percentage's line fits its y axis to its values in even ticks, within 0 to 100", () => {
    const hit = (values: number[], isQuiet = false) =>
      timeSeriesOption(
        {
          data: {
            bucket: HOURLY,
            times: TIMES,
            series: [{ id: "claude-code", name: "Cache hit", values }],
          },
          unit: "percent",
          colorBy: "harness",
          isQuiet,
        },
        STYLE,
        LIGHT,
      ).yAxis;
    expect(hit([88.4, 90.1, 91.9])).toMatchObject({ min: 86, max: 94, interval: 2 });
    expect(hit([88.4, 90.1, 91.9], true)).toMatchObject({ min: 85, max: 95, interval: 5 });
    expect(hit([97, 99.5, 100])).toMatchObject({ max: 100 });
    expect(hit([0, 1, 0])).toMatchObject({ min: 0 });
    // A value that isn't a number is left out rather than stretching the axis without end.
    expect(hit([88.4, Number.NaN, 91.9])).toMatchObject({ min: 86, max: 94, interval: 2 });
    expect(hit([88.4, Number.POSITIVE_INFINITY, 91.9])).toMatchObject({ min: 86, max: 94 });
  });

  test("event marks label their lines level at the top, on the side toward the plot's middle", () => {
    const events = [
      { timeMs: 0, label: "Deploy" },
      { timeMs: 2 * HOUR, label: "Reset" },
    ];
    const option = timeSeriesOption(
      { data, unit: "usd", colorBy: "harness", events },
      STYLE,
      LIGHT,
    );
    expect(seriesOf(option)[0]).toMatchObject({
      markLine: {
        data: [
          namedMark(0, { formatter: "Deploy", position: "end", align: "left" }),
          namedMark(2 * HOUR, { formatter: "Reset", position: "end", align: "right" }),
        ],
      },
    });
  });

  test("an event mark without a label draws its line alone", () => {
    const option = timeSeriesOption(
      { data, unit: "usd", colorBy: "harness", events: [{ timeMs: HOUR }] },
      STYLE,
      LIGHT,
    );
    expect(seriesOf(option)[0]).toMatchObject({
      markLine: {
        data: [{ xAxis: HOUR, lineStyle: { type: "solid" }, label: { show: false } }],
      },
    });
  });
});

describe("event marks", () => {
  // Twelve hourly buckets: at 1,000 px a long label takes under 2 hours, at 390 px nearly 5.
  const hours = Array.from({ length: 12 }, (_, n) => n * HOUR);
  const data = {
    bucket: HOURLY,
    times: hours,
    series: [{ id: "codex", name: "Codex", values: hours.map(() => 1) }],
  };
  const option = (events: readonly ChartEvent[], { widthPx }: { widthPx: number }) =>
    timeSeriesOption({ data, unit: "usd", colorBy: "harness", events, widthPx }, STYLE, LIGHT);
  const wide = { widthPx: 1000 };
  const markLabels = (events: readonly ChartEvent[], width: { widthPx: number }) => {
    const first = seriesOf(option(events, width))[0];
    const items = first !== undefined && "markLine" in first ? (first.markLine.data ?? []) : [];
    return items.map((item) => {
      const [bottom] = [item].flat();
      const label = bottom?.label;
      return label !== undefined && "formatter" in label ? label.formatter : null;
    });
  };

  test("events in one bucket share a line that names the first and counts the rest", () => {
    const events = [
      { timeMs: 10 * 60_000, label: "Codex 0.172.0", detail: "From 0.171.0, on build-1" },
      { timeMs: 20 * 60_000, label: "Sonnet 5.5" },
    ];
    expect(markLabels(events, wide)).toEqual(["Codex 0.172.0 +1"]);
    expect(tooltipRows(option(events, wide), 0).slice(-3)).toEqual([
      "Codex 0.172.0 | Jan 1, 00:10",
      "From 0.171.0, on build-1",
      "Sonnet 5.5 | Jan 1, 00:20",
    ]);
    expect(tooltipRows(option(events, wide), 1).some((row) => row.includes("0.172.0"))).toBe(false);
  });

  test("bare events in one bucket keep a line each, since each reset happened apart", () => {
    const resets = [{ timeMs: 10 * 60_000 }, { timeMs: 20 * 60_000 }];
    const first = seriesOf(option(resets, wide))[0];
    expect(first).toMatchObject({
      markLine: {
        data: [
          { xAxis: 10 * 60_000, lineStyle: { type: "solid" } },
          { xAxis: 20 * 60_000, lineStyle: { type: "solid" } },
        ],
      },
    });
  });

  test("a label shows only where its chip at the chart's width covers no other head or label", () => {
    const events = [
      { timeMs: 0, label: "Claude Code 2.1.318" },
      { timeMs: HOUR, label: "Codex 0.172.0" },
      { timeMs: 8 * HOUR, label: "Claude Code 2.1.319" },
    ];
    expect(markLabels(events, wide)).toEqual([null, "Codex 0.172.0", "Claude Code 2.1.319"]);
    expect(markLabels(events, { widthPx: 390 })).toEqual([null, "Codex 0.172.0", null]);
  });
});

describe("stacked bars over time", () => {
  const data = {
    bucket: HOURLY,
    times: [0, HOUR, 2 * HOUR, 3 * HOUR],
    series: [
      { id: "claude-code", name: "Claude Code", values: [1, 2, 3, 4] },
      { id: "codex", name: "Codex", values: [1, 0, 1, 2] },
    ],
    previous: { name: "Same period last week", values: [1.5, 1.5, 1.5, 1.5], split: null },
    totalSplit: null,
  };

  test("a bucket no series reported has no total", () => {
    const gappy = {
      bucket: HOURLY,
      times: [0, HOUR, 2 * HOUR],
      series: [{ id: "claude-code", name: "Claude Code", values: [10, null, 10] }],
      totalSplit: null,
    };
    const option = stackedTimeOption(
      { data: gappy, unit: "usd", colorBy: "harness", shape: "bars" },
      STYLE,
      LIGHT,
    );
    expect(tooltipRows(option, 1).slice(1)).toEqual(["Total | –"]);
  });

  test("the bars shape stacks bars under the compared totals dashed", () => {
    const option = stackedTimeOption(
      { data, unit: "usd", colorBy: "harness", shape: "bars" },
      STYLE,
      LIGHT,
    );
    const series = seriesOf(option);
    expect(series.map((s) => [s.type, s.name])).toEqual([
      ["bar", "Claude Code"],
      ["bar", "Codex"],
      ["line", "Same period last week"],
    ]);
    expect(series[1]).toMatchObject({ itemStyle: { borderRadius: 0, borderWidth: 1 } });
    expect(series[2]).toMatchObject({
      color: LIGHT.fg3,
      step: "middle",
      lineStyle: { type: [4, 3] },
    });
    expect(tooltipRows(option, 2).slice(1)).toEqual([
      "Claude Code | $3.00",
      "Codex | $1.00",
      "Total | $4.00",
      "Same period last week | $1.50",
    ]);
  });

  test("a split total prints its parts under the total and the previous period", () => {
    const option = stackedTimeOption(
      {
        data: {
          ...data,
          previous: {
            ...data.previous,
            split: [
              { id: "api", name: "API", values: [1, 1, 1, 1] },
              { id: "plan", name: "Plan value", values: [0.5, 0.5, 0.5, 0.5] },
            ],
          },
          totalSplit: [
            { id: "api", name: "API", values: [1, 1.5, 2.5, 4] },
            { id: "plan", name: "Plan value", values: [1, 0.5, 1.5, 2] },
          ],
        },
        unit: "usd",
        colorBy: "harness",
        shape: "bars",
      },
      STYLE,
      LIGHT,
    );
    expect(tooltipRows(option, 2).slice(3)).toEqual([
      "Total | $4.00",
      "API $2.50 · Plan value $1.50",
      "Same period last week | $1.50",
      "API $1.00 · Plan value $0.50",
    ]);
  });

  test("money reads with the chart's kind, and a split's part with its own", () => {
    const api = { id: "metered", name: "API", moneyKind: "spent" } as const;
    const plan = { id: "included", name: "Plan value", moneyKind: "plan_value" } as const;
    const option = stackedTimeOption(
      {
        data: {
          ...data,
          previous: {
            ...data.previous,
            split: [
              { ...api, values: [1, 1, 1, 1] },
              { ...plan, values: [0.5, 0.5, 0.5, 0.5] },
            ],
          },
          totalSplit: [
            { ...api, values: [1, 1.5, 2.5, 4] },
            { ...plan, values: [1, 0.5, 1.5, 2] },
          ],
        },
        unit: "usd",
        moneyKind: "total",
        colorBy: "harness",
        shape: "bars",
      },
      STYLE,
      LIGHT,
    );
    expect(tooltipRows(option, 2).slice(1)).toEqual([
      "Claude Code | ≈$3.00",
      "Codex | ≈$1.00",
      "Total | ≈$4.00",
      "API $2.50 · Plan value ≈$1.50",
      "Same period last week | ≈$1.50",
      "API $1.00 · Plan value ≈$0.50",
    ]);
  });

  test("the lines shape shades only the series with the largest total", () => {
    const lines = stackedTimeOption(
      { data, unit: "usd", colorBy: "harness", shape: "lines" },
      STYLE,
      LIGHT,
    );
    expect(seriesOf(lines).map((s) => "areaStyle" in s)).toEqual([true, false]);
  });

  test("straight lines also apply to the stack's individual series", () => {
    const lines = stackedTimeOption(
      { data, unit: "usd", colorBy: "harness", shape: "lines" },
      CHART_STYLE_PRESETS.detailed,
      LIGHT,
    );
    for (const line of seriesOf(lines)) expect(line).toMatchObject({ smooth: false });
  });

  test("the lines shape drops the bars and the previous period", () => {
    const lines = stackedTimeOption(
      { data, unit: "usd", colorBy: "harness", shape: "lines" },
      STYLE,
      LIGHT,
    );
    expect(seriesOf(lines).map((s) => s.type)).toEqual(["line", "line"]);
  });

  test("event marks draw once, on the first series, beside the coverage bands", () => {
    const option = stackedTimeOption(
      {
        data,
        unit: "count",
        colorBy: "harness",
        shape: "bars",
        events: [{ timeMs: 3 * HOUR, label: "Claude Code 2.1.318" }],
        gaps: [{ startMs: 0, endMs: HOUR, label: "No Codex data" }],
      },
      STYLE,
      LIGHT,
    );
    const [first, second] = seriesOf(option);
    expect(first).toMatchObject({
      markArea: { data: [[{ xAxis: 0 }, { xAxis: HOUR }]] },
      markLine: {
        data: [namedMark(3 * HOUR, { formatter: "Claude Code 2.1.318", align: "right" })],
      },
    });
    expect(second).not.toHaveProperty("markLine");
  });

  test("the hover card lists the bucket's named events, which a hidden label can't name", () => {
    const option = stackedTimeOption(
      {
        data,
        unit: "count",
        colorBy: "harness",
        shape: "bars",
        events: [
          { timeMs: 0, label: "Claude Code 2.1.318" },
          { timeMs: 30 * 60_000, label: "Codex 0.172.0", detail: "From 0.171.0, on build-1" },
        ],
      },
      STYLE,
      LIGHT,
    );
    expect(tooltipRows(option, 0).slice(-3)).toEqual([
      "Claude Code 2.1.318 | Jan 1, 00:00",
      "Codex 0.172.0 | Jan 1, 00:30",
      "From 0.171.0, on build-1",
    ]);
  });
});

describe("percentile band", () => {
  const group = (id: string, name: string) => ({
    id,
    name,
    p50: [300, 340],
    p95: [900, 1200],
    p99: [2000, 125_000],
  });

  test("one group shades p50–p95 and dashes p99", () => {
    const option = percentileOption(
      {
        data: { bucket: HOURLY, times: [0, HOUR], groups: [group("claude-code", "Claude Code")] },
        unit: "ms",
        colorBy: "harness",
      },
      STYLE,
      LIGHT,
    );
    const series = seriesOf(option);
    for (const line of series) expect(line).toMatchObject({ smooth: 0.4, smoothMonotone: "x" });
    expect(series.map((s) => s.name)).toEqual([
      "Claude Code p50 base",
      "Claude Code p50–p95",
      "Claude Code p50",
      "Claude Code p99",
    ]);
    expect(series[1]).toMatchObject({
      data: [
        [HOUR / 2, 600],
        [1.5 * HOUR, 860],
      ],
      areaStyle: { color: LIGHT.harnesses["claude-code"] },
    });
    expect(series[2]).toMatchObject({ lineStyle: { width: 1.75 } });
    expect(tooltipRows(option, 1)[1]).toBe("Claude Code | 340 ms / 1.20 s / 2 m 05 s");
  });

  test("quiet buckets say so and a missing median leaves the other percentiles readable", () => {
    const option = percentileOption(
      {
        data: {
          bucket: HOURLY,
          times: [0, HOUR],
          groups: [
            { ...group("codex", "Codex"), p50: [null, null], p95: [null, 900], p99: [null, null] },
          ],
        },
        unit: "ms",
        colorBy: "harness",
      },
      STYLE,
      LIGHT,
    );
    expect(tooltipRows(option, 0).slice(1)).toEqual(["No data"]);
    expect(tooltipRows(option, 1).slice(1)).toEqual(["Codex | – / 900 ms / –"]);
  });

  test("several groups compare p50 solid and p95 dashed, without fills", () => {
    const option = percentileOption(
      {
        data: {
          bucket: HOURLY,
          times: [0, HOUR],
          groups: [group("claude-code", "Claude Code"), group("codex", "Codex")],
        },
        unit: "ms",
        colorBy: "harness",
      },
      STYLE,
      LIGHT,
    );
    const series = seriesOf(option);
    expect(series.map((s) => s.name)).toEqual([
      "Claude Code p50",
      "Claude Code p95",
      "Codex p50",
      "Codex p95",
    ]);
    expect(series.some((s) => "areaStyle" in s)).toBe(false);
  });
});

test("category bars stack per category with a total in the tooltip", () => {
  const option = categoryBarsOption(
    {
      data: {
        categories: ["Bash", "Edit"],
        series: [
          { id: "claude-code", name: "Claude Code", values: [10, 4] },
          { id: "codex", name: "Codex", values: [6, 0] },
        ],
        totalSplit: null,
      },
      unit: "count",
      colorBy: "harness",
    },
    STYLE,
    LIGHT,
  );
  expect(option.xAxis).toMatchObject({ type: "category", data: ["Bash", "Edit"] });
  expect(tooltipRows(option, 1)).toEqual(["Edit", "Claude Code | 4", "Total | 4"]);
});

test("explicit model-part colors stay the same in bars and their tooltip swatches", () => {
  const input: CategoryBarsInput = {
    data: {
      categories: ["Call 1"],
      series: [{ id: "input", name: "Input", values: [10] }],
      totalSplit: null,
    },
    unit: "count",
    colorBy: "neutral",
    colors: ["#c95a3773"],
  };
  const option = categoryBarsOption(input, STYLE, LIGHT);
  expect(seriesOf(option)[0]?.color).toBe("#c95a3773");
  expect(
    categoryBarsDescription(input, LIGHT).bucket(0, { includesMissing: true })?.rows[0]?.color,
  ).toBe("#c95a3773");
});

test("a category's total prints what it is made of under it", () => {
  const option = categoryBarsOption(
    {
      data: {
        categories: ["Turn 1"],
        series: [
          { id: "opus", name: "opus", values: [3] },
          { id: "sonnet", name: "sonnet", values: [1] },
        ],
        totalSplit: [
          { id: "metered", name: "API", values: [1] },
          { id: "included", name: "Plan value", values: [3] },
        ],
      },
      unit: "usd",
      colorBy: "model",
    },
    STYLE,
    LIGHT,
  );
  expect(tooltipRows(option, 0)).toEqual([
    "Turn 1",
    "opus | $3.00",
    "sonnet | $1.00",
    "Total | $4.00",
    "API $1.00 · Plan value $3.00",
  ]);
});

test("category bars draw a reference line and marks, and the line tops the axis", () => {
  const option = categoryBarsOption(
    {
      data: {
        categories: ["+0 ms", "+2 s", "+5 s", "+9 s"],
        series: [{ id: "cache_read", name: "Cache read", values: [10, 40, 20, 30] }],
        totalSplit: null,
      },
      unit: "count",
      colorBy: "neutral",
      reference: { value: 200, label: "context window, 200" },
      marks: [{ index: 2, label: "compacted" }],
    },
    STYLE,
    LIGHT,
  );
  expect(seriesOf(option)[0]).toMatchObject({
    markLine: { data: [{ yAxis: 200 }, namedMark(2, { formatter: "compacted" })] },
  });
  // The window tops the axis, in even steps, while the bars stay under it.
  expect(option.yAxis).toMatchObject({ type: "value", max: 200, interval: 50 });
});

test("only the first category mark draws its label, so close marks never overlap", () => {
  const option = categoryBarsOption(
    {
      data: {
        categories: ["+0 ms", "+2 s", "+5 s", "+9 s"],
        series: [{ id: "cache_read", name: "Cache read", values: [10, 40, 20, 30] }],
        totalSplit: null,
      },
      unit: "count",
      colorBy: "neutral",
      marks: [
        { index: 1, label: "compacted 40K" },
        { index: 2, label: "compacted 20K" },
      ],
    },
    STYLE,
    LIGHT,
  );
  expect(seriesOf(option)[0]).toMatchObject({
    markLine: {
      data: [namedMark(1, { formatter: "compacted 40K" }), namedMark(2, { show: false })],
    },
  });
});

describe("a hero's total", () => {
  const parts = [
    { id: "claude-code", name: "Claude Code", values: [1, 2, 3] },
    { id: "codex", name: "Codex", values: [2, null, 1] },
  ];
  const total = (kind: "stacked" | "listed") => ({
    line: { id: "total", name: kind === "stacked" ? "Total" : "All calls", values: [3, 2, 4] },
    previous: { id: "previous", name: "Previous period", values: [2, 2, 2] },
    parts: kind,
  });
  const hero = (kind: "stacked" | "listed") =>
    timeSeriesOption(
      {
        data: { bucket: HOURLY, times: TIMES, series: parts, total: total(kind) },
        unit: "count",
        colorBy: "harness",
        isQuiet: true,
        yTitle: "Calls",
      },
      STYLE,
      LIGHT,
    );

  test("stacks summed parts as areas under an accent total and a faint dashed previous total", () => {
    const series = seriesOf(hero("stacked"));
    expect(series.map((s) => [s.name, "stack" in s ? s.stack : null])).toEqual([
      ["Claude Code", "parts"],
      ["Codex", "parts"],
      ["Total", null],
      ["Previous period", null],
    ]);
    expect(series[0]).toMatchObject({ lineStyle: { width: 0 }, areaStyle: { opacity: 0.14 } });
    expect(series[2]).toMatchObject({ color: LIGHT.accent, lineStyle: { width: 1.25 } });
    expect(series[2]).not.toHaveProperty("areaStyle");
    expect(series[3]).toMatchObject({ color: LIGHT.fg3, lineStyle: { type: [4, 3] } });
    expect(hero("stacked").yAxis).not.toHaveProperty("scale");
  });

  test("lists parts that don't add without drawing them, over an axis not from zero", () => {
    const option = hero("listed");
    expect(seriesOf(option).map((s) => s.name)).toEqual(["All calls", "Previous period"]);
    expect(option.yAxis).toMatchObject({ scale: true, splitNumber: 2 });
  });

  test("the tooltip keeps each part's value, then the total and the previous period", () => {
    expect(tooltipRows(hero("listed"), 0).slice(1)).toEqual([
      "Codex | 2",
      "Claude Code | 1",
      "All calls | 3",
      "Previous period | 2",
    ]);
  });

  test("its axis text is a step fainter and smaller, under a title 22px above the plot", () => {
    const option = hero("stacked");
    expect(option.yAxis).toMatchObject({ axisLabel: { color: LIGHT.fg3, fontSize: 10 } });
    expect(option.xAxis).toMatchObject({ axisLabel: { color: LIGHT.fg3, fontSize: 10 } });
    expect(option.grid).toMatchObject({ top: 22 });
  });
});

test("a monitor's firings shade the plot in their severity's tint", () => {
  const option = timeSeriesOption(
    {
      data: {
        bucket: HOURLY,
        times: TIMES,
        series: [{ id: "v", name: "Value", values: [1, 2, 3] }],
      },
      unit: "count",
      colorBy: "neutral",
      firings: [
        { startMs: TIMES[0] ?? 0, endMs: TIMES[1] ?? 0, level: "critical" },
        { startMs: TIMES[1] ?? 0, endMs: TIMES[2] ?? 0, level: "warning" },
      ],
    },
    STYLE,
    LIGHT,
  );
  expect(seriesOf(option)[0]).toMatchObject({
    markArea: {
      data: [
        [{ xAxis: TIMES[0], itemStyle: { color: LIGHT.criticalTint } }, { xAxis: TIMES[1] }],
        [{ xAxis: TIMES[1], itemStyle: { color: LIGHT.warningTint } }, { xAxis: TIMES[2] }],
      ],
    },
  });
});

test("a time series' and category bars' tooltips read money with the chart's kind", () => {
  const line = timeSeriesOption(
    {
      data: {
        bucket: HOURLY,
        times: TIMES,
        series: [
          { id: "spend", name: "Spend", values: [2, 1, 3] },
          { id: "unknown", name: "Billing unknown", values: [1, 1, 1], moneyKind: "unknown" },
        ],
      },
      unit: "usd",
      moneyKind: "plan_value",
      colorBy: "harness",
    },
    STYLE,
    LIGHT,
  );
  expect(tooltipRows(line, 0).slice(1)).toEqual(["Spend | ≈$2.00", "Billing unknown | ?$1.00"]);
  const whole = timeSeriesOption(
    {
      data: {
        bucket: HOURLY,
        times: TIMES,
        series: [{ id: "claude-code", name: "Claude Code", values: [2, 1, 3] }],
        total: {
          line: { id: "total", name: "Spend", values: [2, 1, 3] },
          previous: { id: "previous", name: "Same period last week", values: [1, 1, 1] },
          parts: "stacked",
        },
      },
      unit: "usd",
      moneyKind: "total",
      colorBy: "harness",
    },
    STYLE,
    LIGHT,
  );
  expect(tooltipRows(whole, 0).slice(1)).toEqual([
    "Claude Code | ≈$2.00",
    "Spend | ≈$2.00",
    "Same period last week | ≈$1.00",
  ]);
  const bars = categoryBarsOption(
    {
      data: {
        categories: ["Turn 1"],
        series: [{ id: "opus", name: "opus", values: [4] }],
        totalSplit: [{ id: "unknown", name: "Billing unknown", values: [4], moneyKind: "unknown" }],
      },
      unit: "usd",
      moneyKind: "total",
      colorBy: "model",
    },
    STYLE,
    LIGHT,
  );
  expect(tooltipRows(bars, 0)).toEqual([
    "Turn 1",
    "opus | ≈$4.00",
    "Total | ≈$4.00",
    "Billing unknown ?$4.00",
  ]);
});

test("a total over one series still prints its split, since it spans billing kinds", () => {
  const option = categoryBarsOption(
    {
      data: {
        categories: ["Turn 1"],
        series: [{ id: "opus", name: "opus", values: [4] }],
        totalSplit: [{ id: "metered", name: "API", values: [4] }],
      },
      unit: "usd",
      colorBy: "model",
    },
    STYLE,
    LIGHT,
  );
  expect(tooltipRows(option, 0)).toEqual(["Turn 1", "opus | $4.00", "Total | $4.00", "API $4.00"]);
});

test("empty data builds a chart with no points rather than failing", () => {
  const option = timeSeriesOption(
    { data: { bucket: HOURLY, times: [], series: [] }, unit: "usd", colorBy: "harness" },
    STYLE,
    LIGHT,
  );
  expect(seriesOf(option)).toEqual([]);
  expect(tooltipRows(option, 0)).toEqual([]);
});

/**
 * The buckets whose point `option` draws visibly on series `seriesIndex`, before and while the
 * pointer is on bucket `hoveredIndex`.
 */
async function drawnPoints(
  option: ChartOption,
  seriesIndex: number,
  hoveredIndex: number,
): Promise<{ resting: number[]; hovered: number[] }> {
  const chart = init(null, null, { renderer: "svg", ssr: true, width: 600, height: 200 });
  chart.setOption({ ...option, animation: false });
  const visible = () => {
    // A hovered point moves to the end of the drawing, so the indices are sorted.
    const indices = [
      ...chart.renderToSVGString().matchAll(/<path [^>]*ecmeta_data_index="(\d+)"[^>]*>/gu),
    ]
      .filter(
        ([path]) =>
          path.includes(`ecmeta_series_index="${seriesIndex}"`) &&
          !path.includes('fill-opacity="0"'),
      )
      .map(([, index]) => Number(index));
    indices.sort((a, b) => a - b);
    return indices;
  };
  const resting = visible();
  chart.dispatchAction({ type: "highlight", seriesIndex, dataIndex: hoveredIndex });
  // ECharts applies a hover's states on its next frame.
  await new Promise<void>((resolve) => {
    const animation = chart.getZr().animation;
    const onFrame = () => {
      animation.off("frame", onFrame);
      resolve();
    };
    animation.on("frame", onFrame);
  });
  const hovered = visible();
  chart.dispose();
  return { resting, hovered };
}

describe("points", () => {
  // A line bridges the gap at bucket 3, so every value but the last joins its neighbours.
  const times = [0, HOUR, 2 * HOUR, 3 * HOUR, 4 * HOUR];
  const values = [1, 2, 3, null, 5];
  const group = { id: "claude-code", name: "Claude Code", p50: values, p95: values, p99: values };
  const charts = [
    {
      chart: "a time series",
      seriesIndex: 0,
      option: (style: ChartStyle) =>
        timeSeriesOption(
          {
            data: { bucket: HOURLY, times, series: [{ id: "a", name: "A", values }] },
            unit: "count",
            colorBy: "neutral",
          },
          style,
          LIGHT,
        ),
    },
    {
      chart: "stacked lines",
      seriesIndex: 0,
      option: (style: ChartStyle) =>
        stackedTimeOption(
          {
            data: {
              bucket: HOURLY,
              times,
              series: [{ id: "a", name: "A", values }],
              totalSplit: null,
            },
            unit: "count",
            colorBy: "neutral",
            shape: "lines",
          },
          style,
          LIGHT,
        ),
    },
    {
      chart: "a percentile chart's p50",
      seriesIndex: 2,
      option: (style: ChartStyle) =>
        percentileOption(
          { data: { bucket: HOURLY, times, groups: [group] }, unit: "ms", colorBy: "harness" },
          style,
          LIGHT,
        ),
    },
    {
      chart: "a percentile chart's p99",
      seriesIndex: 3,
      option: (style: ChartStyle) =>
        percentileOption(
          { data: { bucket: HOURLY, times, groups: [group] }, unit: "ms", colorBy: "harness" },
          style,
          LIGHT,
        ),
    },
    {
      chart: "compared percentiles' p95",
      seriesIndex: 1,
      option: (style: ChartStyle) =>
        percentileOption(
          {
            data: {
              bucket: HOURLY,
              times,
              groups: [group, { ...group, id: "codex", name: "Codex" }],
            },
            unit: "ms",
            colorBy: "harness",
          },
          style,
          LIGHT,
        ),
    },
  ];

  test.each(charts)(
    "with points off, $chart shows a point only on the hovered bucket",
    async ({ option, seriesIndex }) => {
      expect(await drawnPoints(option(STYLE), seriesIndex, 1)).toEqual({
        resting: [],
        hovered: [1],
      });
    },
  );

  test("with points off, a series' only value still shows, which no segment draws, with or without a hover", async () => {
    const option = timeSeriesOption(
      {
        data: {
          bucket: HOURLY,
          times,
          series: [{ id: "a", name: "A", values: [null, null, 3, null, null] }],
        },
        unit: "count",
        colorBy: "neutral",
      },
      STYLE,
      LIGHT,
    );
    expect(await drawnPoints(option, 0, 1)).toEqual({ resting: [2], hovered: [2] });
  });

  test.each(charts)("with points on, $chart shows every point", async ({ option, seriesIndex }) => {
    expect(await drawnPoints(option(CHART_STYLE_PRESETS.detailed), seriesIndex, 1)).toEqual({
      resting: [0, 1, 2, 4],
      hovered: [0, 1, 2, 4],
    });
  });
});

describe("time ticks", () => {
  test("a 4-minute session ticks every minute, so its axis keeps at least 3 labels", () => {
    const start = new Date(2025, 9, 26, 14, 0, 30).getTime();
    const ticks = timeTickValues(start, start + 4 * 60_000, 340);
    expect(ticks.map((tick) => new Date(tick).getMinutes())).toEqual([1, 2, 3, 4]);
  });
});
