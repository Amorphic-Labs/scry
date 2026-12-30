import { afterEach, expect, test, vi } from "vite-plus/test";
import { CHART_STYLE_PRESETS } from "#/lib/appearance";
import { mountChart } from "./echarts-engine";
import { timeSeriesOption } from "./options";
import type { ChartTheme } from "./palette";

/** The tests' bucket, as the API names it. */
const FOUR_HOURLY = { count: 4, unit: "hour", time_zone: "UTC" } as const;
// A fixed instant off midnight UTC, the buckets' zone, so the axis ticks the same week in every
// runner's zone: 07:00 UTC on 12 October 2026.
const WEEK_START_MS = Date.UTC(2026, 9, 12, 7);

// happy-dom has no canvas, so the engine's chart is a fake that records its options.
const fake = vi.hoisted(() => ({
  options: [] as unknown[],
}));
vi.mock("echarts/core", () => ({
  connect: () => undefined,
  use: () => undefined,
  init: () => ({
    group: "",
    getWidth: () => 700,
    setOption: (option: unknown) => {
      fake.options.push(option);
    },
    on: () => undefined,
    resize: () => undefined,
    dispose: () => undefined,
  }),
}));

afterEach(() => {
  fake.options.length = 0;
});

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

/** The tick times the engine last set on the x axis (a later tooltip-only option leaves them). */
function lastTicks(): unknown {
  const last = fake.options
    .toReversed()
    .find((option) => typeof option === "object" && option !== null && "xAxis" in option);
  if (typeof last !== "object" || !("xAxis" in last)) return undefined;
  const axis: unknown = last.xAxis;
  if (typeof axis !== "object" || axis === null || !("axisLabel" in axis)) return undefined;
  const label: unknown = axis.axisLabel;
  return typeof label === "object" && label !== null && "customValues" in label
    ? label.customValues
    : undefined;
}

test("a week's chart ticks every day once it is mounted", () => {
  const startMs = WEEK_START_MS;
  const times = Array.from({ length: 42 }, (_, i) => startMs + i * 4 * 3_600_000);
  const option = timeSeriesOption(
    {
      data: {
        bucket: FOUR_HOURLY,
        times,
        series: [{ id: "codex", name: "Codex", values: times.map(() => 1) }],
      },
      unit: "usd",
      colorBy: "harness",
    },
    CHART_STYLE_PRESETS.default,
    THEME,
  );
  const handle = mountChart(document.createElement("div"), { isTimeChart: true });
  handle.setOption(option);
  expect(lastTicks()).toHaveLength(7);
  handle.dispose();
});
