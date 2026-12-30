import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vite-plus/test";
import { setAppearance, CHART_STYLE_PRESETS } from "#/lib/appearance";
import { CategoryBarsChart } from "./category-bars-chart";
import type { ChartOption } from "./options";
import { PercentileChart } from "./percentile-chart";
import { Spark } from "./spark";
import { StackedTimeChart } from "./stacked-time-chart";
import { TimeSeriesChart } from "./time-series-chart";
import { ChartFrame } from "./chart-frame";

/** The tests' bucket, as the API names it. */
const HOURLY = { count: 1, unit: "hour", time_zone: "UTC" } as const;

// happy-dom has no canvas, so the lazily loaded engine is replaced by one that records what the
// kit hands it.
const engine = vi.hoisted(() => ({
  mounts: [] as Array<{ isTimeChart: boolean; options: ChartOption[]; isDisposed: boolean }>,
}));
vi.mock(import("./echarts-engine"), () => ({
  mountChart: (_element: HTMLElement, { isTimeChart }: { isTimeChart: boolean }) => {
    const mount = { isTimeChart, options: [] as ChartOption[], isDisposed: false };
    engine.mounts.push(mount);
    return {
      setOption: (option: ChartOption) => {
        mount.options.push(option);
      },
      dispose: () => {
        mount.isDisposed = true;
      },
      showTipAt: () => undefined,
      hideTip: () => undefined,
    };
  },
}));

const TOKENS = {
  "--claude": "#d97757",
  "--codex": "#2a78d6",
  "--primary": "#087c56",
  "--muted-foreground": "#737373",
};

beforeEach(() => {
  for (const [name, value] of Object.entries(TOKENS)) {
    document.documentElement.style.setProperty(name, value);
  }
  // Most tests read the legend's figures, which the table form lays out as rows.
  setAppearance({
    theme: "light",
    chartStyle: { ...CHART_STYLE_PRESETS.default, legend: "table" },
  });
});

afterEach(() => {
  cleanup();
  engine.mounts.length = 0;
  document.documentElement.classList.remove("dark", "custom-tokens");
});

/** The options of the one chart mounted so far, once the engine has loaded. */
async function drawnOption(): Promise<ChartOption> {
  await waitFor(() => {
    expect(engine.mounts[0]?.options.length).toBeGreaterThan(0);
  });
  const option = engine.mounts[0]?.options.at(-1);
  if (option === undefined) throw new Error("no chart was drawn");
  return option;
}

/** The chart's mounts once the lazily loaded engine would have mounted one. */
async function settledMounts(): Promise<typeof engine.mounts> {
  await act(async () => {
    await import("./echarts-engine");
  });
  return engine.mounts;
}

function seriesNames(option: ChartOption): unknown[] {
  return [option.series ?? []].flat().map((s) => s.name);
}

const HOUR = 3_600_000;
const TIMES = [0, HOUR, 2 * HOUR];
const HARNESS_SERIES = [
  { id: "claude-code", name: "Claude Code", values: [1.31, 2, 3] },
  { id: "codex", name: "Codex", values: [0.5, 1, null] },
];

test("fetched bucket data is available on demand with distinct zero, missing and nonzero values", async () => {
  setAppearance({ chartStyle: CHART_STYLE_PRESETS.default });
  render(
    <TimeSeriesChart
      label="Bucket spend"
      emptyMessage="No calls"
      unit="usd"
      colorBy="neutral"
      state={{
        status: "success",
        data: {
          bucket: HOURLY,
          times: [0, HOUR],
          series: [
            { id: "a", name: "Measured", values: [0, null] },
            { id: "b", name: "Other", values: [1.31, 2.5] },
          ],
        },
      }}
    />,
  );
  expect(screen.queryByRole("table", { name: "Bucket spend data" })).toBeNull();
  const disclosure = screen.getByText("View data", { exact: true });
  expect(disclosure.tagName).toBe("SUMMARY");
  disclosure.focus();
  expect(document.activeElement).toBe(disclosure);
  // happy-dom does not implement the summary's native keyboard activation; dispatch its toggle.
  const details = disclosure.closest("details");
  if (details === null) throw new Error("missing data disclosure");
  details.open = true;
  fireEvent(details, new Event("toggle"));
  const table = await screen.findByRole("table", { name: "Bucket spend data" });
  const text = table.textContent;
  expect(text).toContain("$0.00");
  expect(text).toContain("No data");
  expect(text).toContain("$1.31");
  expect(text).toContain("$2.50");
  expect(within(table).getAllByRole("row")).toHaveLength(5);
  expect(
    screen.getByRole("figure", { name: "Bucket spend" }).getAttribute("aria-describedby"),
  ).toBeTruthy();
  details.open = false;
  fireEvent(details, new Event("toggle"));
  await waitFor(() =>
    expect(screen.queryByRole("table", { name: "Bucket spend data" })).toBeNull(),
  );
});

async function openData(label: string): Promise<HTMLElement> {
  const summary = screen.getByText("View data", { exact: true });
  const details = summary.closest("details");
  if (details === null) throw new Error("missing data disclosure");
  details.open = true;
  fireEvent(details, new Event("toggle"));
  return screen.findByRole("table", { name: `${label} data` });
}

test("the data table is one named Tab stop whose rows take no focus", async () => {
  const data = {
    bucket: HOURLY,
    times: [0, HOUR],
    series: [
      { id: "a", name: "A", values: [10, 20] },
      { id: "b", name: "B", values: [5, 15] },
    ],
  };
  render(
    <TimeSeriesChart
      label="Live buckets"
      emptyMessage="No calls"
      unit="count"
      colorBy="neutral"
      state={{ status: "success", data }}
    />,
  );
  const table = await openData("Live buckets");
  const region = screen.getByRole("region", { name: "Live buckets data" });
  expect(region.contains(table)).toBe(true);
  expect(region.tabIndex).toBe(0);
  for (const row of within(table).getAllByRole("row"))
    expect(row.hasAttribute("tabindex")).toBe(false);
});

test("closed chart disclosures do not produce or mount bucket rows", async () => {
  const data = vi.fn(() => [
    { id: "bucket", title: "Fetched bucket", rows: [{ id: "calls", name: "Calls", value: "3" }] },
  ]);
  render(
    <ChartFrame
      state={{ status: "success", data: 3 }}
      label="Lazy calls"
      emptyMessage="No calls"
      size="default"
      unit="count"
      isTimeChart={false}
      isEmpty={() => false}
      draw={() => ({ option: {}, legend: [], data })}
    />,
  );
  expect(data).not.toHaveBeenCalled();
  expect(screen.queryByText("Fetched bucket")).toBeNull();
  expect((await openData("Lazy calls")).textContent).toContain("Fetched bucketCalls3");
  expect(data).toHaveBeenCalled();
});

test("stacked bucket data retains total and previous billing splits", async () => {
  render(
    <StackedTimeChart
      label="Bucket billing"
      emptyMessage="No spend"
      unit="usd"
      colorBy="neutral"
      shape="bars"
      state={{
        status: "success",
        data: {
          bucket: HOURLY,
          times: TIMES,
          series: [{ id: "model", name: "Model", values: [0, 4, null] }],
          totalSplit: [
            { id: "api", name: "API", values: [0, 1, null] },
            { id: "plan", name: "Plan value", values: [0, 3, null] },
          ],
          previous: {
            name: "Previous period",
            values: [2, 3, null],
            split: [{ id: "api", name: "API", values: [2, 3, null] }],
          },
        },
      }}
    />,
  );
  const rows = within(await openData("Bucket billing")).getAllByRole("row");
  const text = rows.map((row) => row.textContent);
  expect(text.join(" ")).toContain("Total$4.00API $1.00 · Plan value $3.00");
  expect(text.join(" ")).toContain("Previous period$3.00API $3.00");
  expect(text.join(" ")).toContain("TotalNo data");
  expect(text.join(" ")).toContain("Model$0.00");
});

test("percentile bucket data names each percentile and retains a missing p50 beside an available p95", async () => {
  render(
    <PercentileChart
      label="Bucket latency"
      emptyMessage="No calls"
      unit="ms"
      colorBy="neutral"
      state={{
        status: "success",
        data: {
          bucket: HOURLY,
          times: [0, HOUR],
          groups: [{ id: "g", name: "Model", p50: [0, null], p95: [2, 3], p99: [4, null] }],
        },
      }}
    />,
  );
  const table = await openData("Bucket latency");
  expect(table.textContent).toContain("p50 / p95 / p99");
  expect(table.textContent).toContain("0 ms / 2 ms / 4 ms");
  expect(table.textContent).toContain("No data / 3 ms / No data");
  expect(within(table).getAllByRole("row")).toHaveLength(3);
});

test("category data changes with its supplied value and split without turning null into zero", async () => {
  const props = {
    label: "Tool buckets",
    emptyMessage: "No tools",
    unit: "usd",
    colorBy: "neutral",
  } as const;
  const data = {
    categories: ["Read", "Edit"],
    series: [{ id: "model", name: "Model", values: [0, null] }],
    totalSplit: [{ id: "api", name: "API", values: [0, null] }],
  };
  const { rerender } = render(<CategoryBarsChart {...props} state={{ status: "success", data }} />);
  const table = await openData("Tool buckets");
  expect(table.textContent).toContain("ReadModel$0.00");
  expect(table.textContent).toContain("EditModelNo data");
  rerender(
    <CategoryBarsChart
      {...props}
      state={{
        status: "success",
        data: {
          ...data,
          series: [{ id: "model", name: "Model", values: [1.31, null] }],
          totalSplit: [{ id: "api", name: "API", values: [1.31, null] }],
        },
      }}
    />,
  );
  expect(table.textContent).toContain("ReadTotal$1.31API $1.31");
  expect(table.textContent).not.toContain("API $0.00");
});

describe("time series chart", () => {
  const props = {
    label: "Spend by harness",
    emptyMessage: "No calls in the last 24 hours",
    unit: "usd",
    colorBy: "harness",
  } as const;

  test("draws its series on the shared crosshair, with a legend table of no overall values when none are passed", async () => {
    render(
      <TimeSeriesChart
        {...props}
        state={{
          status: "success",
          data: { bucket: HOURLY, times: TIMES, series: HARNESS_SERIES },
        }}
      />,
    );
    const option = await drawnOption();
    expect(engine.mounts[0]?.isTimeChart).toBe(true);
    expect(seriesNames(option)).toEqual(["Claude Code", "Codex"]);
    expect([option.series ?? []].flat().map((s) => s.color)).toEqual(["#d97757", "#2a78d6"]);
    expect(screen.getByRole("figure", { name: "Spend by harness" })).toBeDefined();

    // The table runs edge to edge across a panel's 20px padding, so its text sits on the panel's.
    expect(screen.getByRole("table").closest(".-mx-5")).not.toBeNull();
    const rows = within(screen.getByRole("table")).getAllByRole("row");
    // Without overall values from its caller, the legend shows only each series' max.
    expect(rows.map((row) => row.textContent)).toEqual([
      "SeriesMax",
      "Claude Code$3.00",
      "Codex$1.00",
    ]);
  });

  test("the legend table shows the overall values its caller passes, never its buckets' sum", () => {
    // Overall values from a query with no bucket, which a distinct count makes smaller than the sum.
    const [claude, codex] = HARNESS_SERIES;
    if (claude === undefined || codex === undefined) throw new Error("two harness series");
    const forecast = {
      id: "forecast",
      name: "Forecast",
      values: [2, 2, 2],
      reference: { seriesId: null },
    };
    render(
      <TimeSeriesChart
        {...props}
        state={{
          status: "success",
          data: {
            bucket: HOURLY,
            times: TIMES,
            series: [{ ...claude, overall: 5.12 }, { ...codex, overall: 1.2 }, forecast],
          },
        }}
      />,
    );
    const rows = within(screen.getByRole("table")).getAllByRole("row");
    // A series its caller gave no overall value, such as a forecast, leaves its cell blank.
    expect(rows.map((row) => row.textContent)).toEqual([
      "SeriesOverallMax",
      "Claude Code$5.12$3.00",
      "Codex$1.20$1.00",
      "Forecast$2.00",
    ]);
  });

  test("redraws in the dark theme's colors when the theme changes", async () => {
    render(
      <TimeSeriesChart
        {...props}
        state={{
          status: "success",
          data: { bucket: HOURLY, times: TIMES, series: HARNESS_SERIES },
        }}
      />,
    );
    await drawnOption();
    document.documentElement.style.setProperty("--claude", "#d0683f");
    document.documentElement.classList.add("dark");
    await waitFor(() => {
      const latest = engine.mounts[0]?.options.at(-1);
      expect([latest?.series ?? []].flat()[0]?.color).toBe("#d0683f");
    });
  });

  test("takes model shades and neutral steps from the page's tokens", async () => {
    // The theme read is cached per <html> class, so a test that adds tokens changes the class too.
    document.documentElement.classList.add("custom-tokens");
    document.documentElement.style.setProperty("--model-opus", "#c95a37");
    document.documentElement.style.setProperty("--neutral-1", "#333333");
    const series = [{ id: "claude-opus-4-1", name: "opus", values: [1, 2, 3] }];
    const { rerender } = render(
      <TimeSeriesChart
        {...props}
        colorBy="model"
        state={{ status: "success", data: { bucket: HOURLY, times: TIMES, series } }}
      />,
    );
    expect([(await drawnOption()).series ?? []].flat()[0]?.color).toBe("#c95a37");
    rerender(
      <TimeSeriesChart
        {...props}
        colorBy="neutral"
        state={{ status: "success", data: { bucket: HOURLY, times: TIMES, series } }}
      />,
    );
    await waitFor(() => {
      const latest = engine.mounts[0]?.options.at(-1);
      expect([latest?.series ?? []].flat()[0]?.color).toBe("#333333");
    });
  });

  test("the default style names its series in a key line, not a table", () => {
    setAppearance({ chartStyle: CHART_STYLE_PRESETS.default });
    render(
      <TimeSeriesChart
        {...props}
        state={{
          status: "success",
          data: {
            bucket: HOURLY,
            times: TIMES,
            series: [
              { id: "claude-code", name: "Claude Code", values: [1.31, 2, 3], overall: 6.31 },
              { id: "codex", name: "Codex", values: [0.5, 1, null], overall: 1.5 },
            ],
          },
        }}
      />,
    );

    expect(screen.queryByRole("table")).toBeNull();
    expect(screen.getAllByRole("listitem").map((item) => item.textContent)).toEqual([
      "Claude Code$6.31",
      "Codex$1.50",
    ]);
  });

  test("a harness listed beside the total has no toggle when it has no plotted line", async () => {
    render(
      <TimeSeriesChart
        {...props}
        size="hero"
        state={{
          status: "success",
          data: {
            bucket: HOURLY,
            times: TIMES,
            series: HARNESS_SERIES,
            total: {
              line: { id: "all", name: "All calls", values: [1.81, 3, 3] },
              previous: null,
              parts: "listed",
            },
          },
        }}
      />,
    );

    const harness = screen.getByText("Claude Code");
    expect(harness.closest("button")).toBeNull();
    expect(screen.getByRole("button", { name: "All calls", pressed: true })).toBeDefined();
    fireEvent.pointerOver(harness);
    fireEvent.click(harness);
    const option = await drawnOption();
    expect(seriesNames(option)).toEqual(["All calls"]);
    expect(JSON.stringify(option)).not.toContain('"opacity":0.25');
    expect(screen.queryByRole("button", { name: "Reset view" })).toBeNull();
  });

  test("hiding the first line keeps release markers and missing-data bands", async () => {
    render(
      <TimeSeriesChart
        {...props}
        state={{
          status: "success",
          data: { bucket: HOURLY, times: TIMES, series: HARNESS_SERIES },
        }}
        events={[{ timeMs: HOUR, label: "Release" }]}
        gaps={[{ startMs: HOUR, endMs: 2 * HOUR, label: "Missing data" }]}
      />,
    );
    const first = [(await drawnOption()).series ?? []].flat()[0];
    expect(first).toHaveProperty("markLine");
    expect(first).toHaveProperty("markArea");
    fireEvent.click(screen.getByRole("button", { name: "Claude Code", pressed: true }));
    await waitFor(async () => {
      const current = await drawnOption();
      expect(seriesNames(current)).toEqual(["Codex"]);
      expect([current.series ?? []].flat()[0]).toMatchObject({
        markLine: first?.markLine,
        markArea: first?.markArea,
      });
    });
  });

  test("a legend entry is a button that hides and shows its series from the keyboard", async () => {
    setAppearance({ chartStyle: CHART_STYLE_PRESETS.default });
    render(
      <TimeSeriesChart
        {...props}
        state={{
          status: "success",
          data: { bucket: HOURLY, times: TIMES, series: HARNESS_SERIES },
        }}
      />,
    );
    await drawnOption();
    const codex = screen.getByRole("button", { name: "Codex", pressed: true });

    // Enter or Space on a focused button presses it, as a click does.
    codex.focus();
    fireEvent.click(codex);
    expect(codex.getAttribute("aria-pressed")).toBe("false");
    await waitFor(async () => {
      expect(seriesNames(await drawnOption())).toEqual(["Claude Code"]);
    });
    // The focus stays on the hidden entry, which dims nothing else.
    expect(JSON.stringify(await drawnOption())).not.toContain('"opacity":0.25');

    fireEvent.click(codex);
    expect(codex.getAttribute("aria-pressed")).toBe("true");
  });

  test("models called total and previous toggle independently of both built-in lines", async () => {
    render(
      <TimeSeriesChart
        {...props}
        colorBy="model"
        size="hero"
        state={{
          status: "success",
          data: {
            bucket: HOURLY,
            times: TIMES,
            series: [
              { id: "total", name: "total", values: [1, 2, 3] },
              { id: "previous", name: "previous", values: [2, 3, 4] },
            ],
            total: {
              line: { id: "total", name: "Total", values: [3, 5, 7] },
              previous: { id: "previous", name: "Previous period", values: [4, 5, 6] },
              parts: "stacked",
            },
          },
        }}
      />,
    );
    await drawnOption();
    fireEvent.click(screen.getByRole("button", { name: "total", pressed: true }));
    fireEvent.click(screen.getByRole("button", { name: "Previous period", pressed: true }));
    expect(screen.getByRole("button", { name: "Total", pressed: true })).toBeDefined();
    expect(screen.getByRole("button", { name: "previous", pressed: true })).toBeDefined();
    await waitFor(async () => {
      expect(seriesNames(await drawnOption())).toEqual(["previous", "Total"]);
    });
  });

  test("a hidden series follows its ID when a refresh reassigns its legend number", async () => {
    const chart = (ids: string[]) => (
      <TimeSeriesChart
        {...props}
        colorBy="neutral"
        state={{
          status: "success",
          data: {
            bucket: HOURLY,
            times: TIMES,
            series: ids.map((id, index) => ({
              id,
              name: `#${index + 1} · Code reviewer`,
              values: [1, 2, 3],
            })),
          },
        }}
      />
    );
    const { rerender } = render(chart(["first", "last"]));
    await drawnOption();
    fireEvent.click(screen.getByRole("button", { name: "#2 · Code reviewer", pressed: true }));
    await waitFor(async () => {
      expect(seriesNames(await drawnOption())).toEqual(["#1 · Code reviewer"]);
    });
    rerender(chart(["first", "middle", "last"]));
    expect(screen.getByRole("button", { name: "#2 · Code reviewer", pressed: true })).toBeDefined();
    expect(
      screen.getByRole("button", { name: "#3 · Code reviewer", pressed: false }),
    ).toBeDefined();
    await waitFor(async () => {
      expect(seriesNames(await drawnOption())).toEqual([
        "#1 · Code reviewer",
        "#2 · Code reviewer",
      ]);
    });
  });

  test("another figure on the same chart shows every series again and keeps the chart", async () => {
    setAppearance({ chartStyle: CHART_STYLE_PRESETS.default });
    const state = {
      status: "success",
      data: { bucket: HOURLY, times: TIMES, series: HARNESS_SERIES },
    } as const;
    const { rerender } = render(<TimeSeriesChart {...props} state={state} />);
    await drawnOption();
    fireEvent.click(screen.getByRole("button", { name: "Codex", pressed: true }));
    await waitFor(async () => {
      expect(seriesNames(await drawnOption())).toEqual(["Claude Code"]);
    });

    rerender(<TimeSeriesChart {...props} label="Calls by harness" state={state} />);
    expect(screen.getByRole("button", { name: "Codex", pressed: true })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Reset view" })).toBeNull();
    await waitFor(async () => {
      expect(seriesNames(await drawnOption())).toEqual(["Claude Code", "Codex"]);
    });

    // Back on the first figure, the series hidden there earlier shows too.
    rerender(<TimeSeriesChart {...props} state={state} />);
    expect(screen.getByRole("button", { name: "Codex", pressed: true })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Reset view" })).toBeNull();
    expect(engine.mounts).toHaveLength(1);
  });

  test("the list legend shows the caller's overall value and the max; one series shows no legend", async () => {
    setAppearance({ chartStyle: CHART_STYLE_PRESETS.detailed });
    const withOverall = HARNESS_SERIES.map((s, i) => (i === 0 ? { ...s, overall: 5.12 } : s));
    const { rerender } = render(
      <TimeSeriesChart
        {...props}
        state={{ status: "success", data: { bucket: HOURLY, times: TIMES, series: withOverall } }}
      />,
    );
    // No form shows a mean of the buckets: it combines points, wrong for a percentile or ratio.
    expect(screen.getAllByRole("listitem").map((item) => item.textContent)).toEqual([
      "Claude Codeoverall $5.12 · max $3.00",
      "Codexmax $1.00",
    ]);
    rerender(
      <TimeSeriesChart
        {...props}
        state={{
          status: "success",
          data: { bucket: HOURLY, times: TIMES, series: HARNESS_SERIES.slice(0, 1) },
        }}
      />,
    );
    expect(screen.queryByRole("list")).toBeNull();
    expect(screen.queryByRole("table")).toBeNull();
  });

  test("the labels legend shows the caller's overall value alone, and a name alone without one", () => {
    setAppearance({ chartStyle: CHART_STYLE_PRESETS.labelled });
    const withOverall = HARNESS_SERIES.map((s, i) => (i === 0 ? { ...s, overall: 5.12 } : s));
    render(
      <TimeSeriesChart
        {...props}
        state={{ status: "success", data: { bucket: HOURLY, times: TIMES, series: withOverall } }}
      />,
    );
    expect(screen.getAllByRole("listitem").map((item) => item.textContent)).toEqual([
      "Claude Code$5.12",
      "Codex",
    ]);
  });

  test("loading draws a skeleton of the axes and mounts no engine", async () => {
    render(<TimeSeriesChart {...props} state={{ status: "pending" }} />);
    expect(screen.getByRole("status", { name: "Loading Spend by harness" })).toBeDefined();
    expect(await settledMounts()).toEqual([]);
  });

  test("a hero chart's skeleton holds its key's line, so the panel keeps its height on load", () => {
    // The key's line sits under the plot, its skeleton one level down; the axes' sit deeper.
    const keyLine = () =>
      screen.getByRole("status").querySelector(":scope > div > [data-slot=skeleton]");
    const { rerender } = render(<TimeSeriesChart {...props} state={{ status: "pending" }} />);
    expect(keyLine()).toBeNull();
    rerender(<TimeSeriesChart {...props} size="hero" state={{ status: "pending" }} />);
    expect(keyLine()).not.toBeNull();
  });

  test("under a key legend style, a chart's skeleton holds the key's line it will draw", () => {
    setAppearance({ chartStyle: CHART_STYLE_PRESETS.default });
    render(<TimeSeriesChart {...props} state={{ status: "pending" }} />);
    expect(
      screen.getByRole("status").querySelector(":scope > div > [data-slot=skeleton]"),
    ).not.toBeNull();
  });

  test("empty data keeps the frame and names the gap", async () => {
    render(
      <TimeSeriesChart
        {...props}
        state={{
          status: "success",
          data: {
            bucket: HOURLY,
            times: TIMES,
            series: [{ id: "claude-code", name: "Claude Code", values: [null, null, null] }],
          },
        }}
      />,
    );
    expect(screen.getByText("No calls in the last 24 hours")).toBeDefined();
    expect(await settledMounts()).toEqual([]);
  });

  test("a series without a value in the range has no overall value in the legend, not a zero", () => {
    const unreported = { id: "codex", name: "Codex", values: [null, null, null] };
    render(
      <TimeSeriesChart
        {...props}
        state={{
          status: "success",
          data: {
            bucket: HOURLY,
            times: TIMES,
            series: [HARNESS_SERIES[0] ?? unreported, unreported],
          },
        }}
      />,
    );
    const rows = within(screen.getByRole("table")).getAllByRole("row");
    // The legend shows no mean, and no overall value without its caller's, so one column.
    expect(rows.at(-1)?.textContent).toBe("Codex–");
  });

  test("an error shows its message and retries on request", () => {
    const onRetry = vi.fn<() => void>();
    render(
      <TimeSeriesChart
        {...props}
        state={{ status: "error", message: "The usage query timed out.", onRetry }}
      />,
    );
    const alert = screen.getByRole("alert");
    expect(within(alert).getByText("The usage query timed out.")).toBeDefined();
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(onRetry).toHaveBeenCalledOnce();
  });
});

test("stacked bars over time draw the previous period and join the crosshair", async () => {
  render(
    <StackedTimeChart
      label="Spend by harness"
      emptyMessage="No calls in the last 7 days"
      unit="usd"
      colorBy="harness"
      shape="bars"
      state={{
        status: "success",
        data: {
          bucket: HOURLY,
          times: TIMES,
          series: HARNESS_SERIES,
          previous: { name: "Previous period", values: [1, 1, 1], split: null },
          totalSplit: null,
        },
      }}
    />,
  );
  const option = await drawnOption();
  expect(engine.mounts[0]?.isTimeChart).toBe(true);
  expect(seriesNames(option)).toEqual(["Claude Code", "Codex", "Previous period"]);
});

test("a stacked chart with its rows tabled below draws the key line, not a legend table", () => {
  render(
    <StackedTimeChart
      label="Spend by harness"
      emptyMessage="No calls in the last 7 days"
      unit="usd"
      colorBy="harness"
      shape="bars"
      legend="key"
      state={{
        status: "success",
        data: {
          bucket: HOURLY,
          times: TIMES,
          // The key's figures are its caller's overall values, not the sums of the buckets.
          series: HARNESS_SERIES.map((s, i) => ({ ...s, overall: i === 0 ? 6.31 : 1.5 })),
          totalSplit: null,
        },
      }}
    />,
  );
  expect(screen.queryByRole("table")).toBeNull();
  expect(screen.getAllByRole("listitem").map((item) => item.textContent)).toEqual([
    "Claude Code$6.31",
    "Codex$1.50",
  ]);
});

test("a key with no overall values passed names its series alone", () => {
  render(
    <StackedTimeChart
      label="Spend by harness"
      emptyMessage="No calls in the last 7 days"
      unit="usd"
      colorBy="harness"
      shape="bars"
      legend="key"
      state={{
        status: "success",
        data: { bucket: HOURLY, times: TIMES, series: HARNESS_SERIES, totalSplit: null },
      }}
    />,
  );
  expect(screen.getAllByRole("listitem").map((item) => item.textContent)).toEqual([
    "Claude Code",
    "Codex",
  ]);
});

test("a legend's overall value names what it's made of, such as spend by billing kind", () => {
  const detail = "API $4.00 · Plan value $2.31";
  render(
    <StackedTimeChart
      label="Spend by harness"
      emptyMessage="No calls in the last 7 days"
      unit="usd"
      colorBy="harness"
      shape="bars"
      legend="key"
      state={{
        status: "success",
        data: {
          bucket: HOURLY,
          times: TIMES,
          series: [
            { id: "claude-code", name: "Claude Code", values: [1.31, 2, 3], overall: 6.31, detail },
            { id: "codex", name: "Codex", values: [0.5, 1, null], overall: 1.5 },
          ],
          totalSplit: null,
        },
      }}
    />,
  );
  expect(screen.getAllByRole("listitem").map((item) => item.textContent)).toEqual([
    `Claude Code$6.31, ${detail}`,
    "Codex$1.50",
  ]);
});

test("a percentile band draws one group's band", async () => {
  render(
    <PercentileChart
      label="Model call latency"
      emptyMessage="No model calls in the last 24 hours"
      unit="ms"
      colorBy="harness"
      state={{
        status: "success",
        data: {
          bucket: HOURLY,
          times: [0, HOUR],
          groups: [
            {
              id: "claude-code",
              name: "Claude Code",
              p50: [300, 340],
              p95: [900, 1200],
              p99: [2000, 3000],
            },
          ],
        },
      }}
    />,
  );
  const option = await drawnOption();
  expect(seriesNames(option)).toEqual([
    "Claude Code p50 base",
    "Claude Code p50–p95",
    "Claude Code p50",
    "Claude Code p99",
  ]);
  // Three drawn percentiles need a key: p50 and p95's band solid, p99 dashed as on the chart.
  const rows = within(screen.getByRole("table")).getAllByRole("row").slice(1);
  expect(rows.map((row) => row.querySelector("td")?.textContent)).toEqual([
    "Claude Code p50",
    "Claude Code p95",
    "Claude Code p99",
  ]);
  expect(rows.map((row) => row.querySelector("svg path") !== null)).toEqual([false, false, true]);
});

test("a percentile legend shows the group's percentiles over the range, as its caller passes them", () => {
  render(
    <PercentileChart
      label="Model call latency"
      emptyMessage="No model calls in the last 24 hours"
      unit="ms"
      colorBy="harness"
      state={{
        status: "success",
        data: {
          bucket: HOURLY,
          times: [0, HOUR],
          groups: [
            {
              id: "claude-code",
              name: "Claude Code",
              p50: [300, 340],
              p95: [900, 1200],
              p99: [2000, 3000],
              // The range's own percentiles, each of which reads apart from its buckets' mean
              // (320 ms, 1.1 s and 2.5 s), so a row that showed the mean would fail.
              overall: { p50: 310, p95: 1000, p99: 2600 },
            },
          ],
        },
      }}
    />,
  );
  const rows = within(screen.getByRole("table")).getAllByRole("row");
  expect(rows.map((row) => row.textContent)).toEqual([
    "SeriesOverallMax",
    "Claude Code p50310 ms340 ms",
    "Claude Code p951.00 s1.20 s",
    "Claude Code p992.60 s3.00 s",
  ]);
});

test("compared groups list p50 solid and p95 dashed for each group", () => {
  const group = (id: string, name: string) => ({
    id,
    name,
    p50: [300, 340],
    p95: [900, 1200],
    p99: [2000, 3000],
  });
  render(
    <PercentileChart
      label="Model call latency"
      emptyMessage="No model calls in the last 24 hours"
      unit="ms"
      colorBy="harness"
      state={{
        status: "success",
        data: {
          bucket: HOURLY,
          times: [0, HOUR],
          groups: [group("claude-code", "Claude Code"), group("codex", "Codex")],
        },
      }}
    />,
  );
  const rows = within(screen.getByRole("table")).getAllByRole("row").slice(1);
  expect(rows.map((row) => row.querySelector("td")?.textContent)).toEqual([
    "Claude Code p50",
    "Claude Code p95",
    "Codex p50",
    "Codex p95",
  ]);
  expect(rows.map((row) => row.querySelector("svg path") !== null)).toEqual([
    false,
    true,
    false,
    true,
  ]);
});

test("category bars stay off the time crosshair", async () => {
  render(
    <CategoryBarsChart
      label="Tool calls by tool"
      emptyMessage="No tool calls in the last 24 hours"
      unit="count"
      colorBy="harness"
      state={{
        status: "success",
        data: {
          categories: ["Bash", "Edit", "Read"],
          series: [
            { id: "claude-code", name: "Claude Code", values: [10, 4, 7] },
            { id: "codex", name: "Codex", values: [6, 0, 2] },
          ],
          totalSplit: null,
        },
      }}
    />,
  );
  const option = await drawnOption();
  expect(engine.mounts[0]?.isTimeChart).toBe(false);
  expect(seriesNames(option)).toEqual(["Claude Code", "Codex"]);
  expect(within(screen.getByRole("table")).getAllByRole("row")).toHaveLength(3);
});

/** Each spark line's x positions and its line cap. */
function lineRuns(container: HTMLElement) {
  return [...container.querySelectorAll("polyline")].map((line) => ({
    xs: line
      .getAttribute("points")
      ?.split(" ")
      .map((point) => point.split(",")[0]),
    cap: line.getAttribute("stroke-linecap"),
  }));
}

describe("spark", () => {
  const series = [
    { id: "claude-code", values: [1, 2, 3] },
    { id: "codex", values: [2, 1, 0] },
  ];

  test.each([
    ["area", 2, 2, 0],
    ["overlay", 1, 2, 0],
    ["line", 0, 2, 0],
    ["bars", 0, 0, 5],
  ] as const)("the %s shape draws %d fills, %d lines and %d bars", (shape, fills, lines, bars) => {
    const { container } = render(<Spark series={series} colorBy="harness" shape={shape} />);
    expect(container.querySelectorAll("polygon")).toHaveLength(fills);
    expect(container.querySelectorAll("polyline")).toHaveLength(lines);
    expect(container.querySelectorAll("span[style*='--h']")).toHaveLength(bars);
  });

  test("stacked areas sit on the series below; harness colors come from the tokens", () => {
    const { container } = render(<Spark series={series} colorBy="harness" shape="area" />);
    const [claude, codex] = [...container.querySelectorAll("polyline")];
    expect(claude?.getAttribute("stroke")).toBe("#d97757");
    expect(codex?.getAttribute("stroke")).toBe("#2a78d6");
    // Both tops end at the stack's height of 3, the top of the box.
    expect(codex?.getAttribute("points")?.split(" ").at(-1)).toBe("100,3");
  });

  test("overlaid series shade only the one with the largest total, which owns the top edge", () => {
    const { container } = render(<Spark series={series} colorBy="harness" shape="overlay" />);
    expect(container.querySelector("polygon")?.getAttribute("fill")).toBe("#d97757");
  });

  test("bars over a range of zeros draw a flat baseline, as the other shapes do", () => {
    const zeros = [{ id: "claude-code", values: [0, 0, 0] }];
    const { container } = render(<Spark series={zeros} colorBy="harness" shape="bars" />);
    expect(container.querySelectorAll("span[style*='--h']")).toHaveLength(0);
    expect(container.querySelector("polyline")?.getAttribute("points")).toBe("0,32 100,32");
  });

  test("a range of zeros draws one grey baseline, never a harness-colored line", () => {
    document.documentElement.style.setProperty("--fg-3", "#a3a3a3");
    // A class change makes the chart theme read the tokens again.
    document.documentElement.classList.add("theme-refresh");
    const zeros = [
      { id: "claude-code", values: [0, 0, 0] },
      { id: "codex", values: [0, 0, 0] },
    ];
    const { container } = render(<Spark series={zeros} colorBy="harness" shape="overlay" />);
    const lines = container.querySelectorAll("polyline");
    expect(lines).toHaveLength(1);
    expect(lines[0]?.getAttribute("stroke")).toBe("#a3a3a3");
    expect(container.querySelector("polygon")).toBeNull();
    document.documentElement.classList.remove("theme-refresh");
  });

  test.each(["bars", "line"] as const)(
    "each labelled %s point is an image a screen reader names, not a span whose label it drops",
    (shape) => {
      const labels = ["9 Mon, 20:00 · 2,143 records", "9 Mon, 21:00 · 1,870 records"];
      render(
        <Spark
          series={[{ id: "records", values: [2143, 1870] }]}
          colorBy="neutral"
          shape={shape}
          labels={labels}
        />,
      );
      expect(screen.getAllByRole("img").map((point) => point.getAttribute("aria-label"))).toEqual(
        labels,
      );
    },
  );

  test("no values draw nothing", () => {
    const { container, rerender } = render(<Spark series={[]} colorBy="neutral" shape="line" />);
    expect(container.innerHTML).toBe("");

    // A range no source reported is no data, not a measured zero, so it draws no baseline either.
    const unreported = [{ id: "codex", values: [null, null, null] }];
    rerender(<Spark series={unreported} colorBy="harness" shape="overlay" />);
    expect(container.innerHTML).toBe("");
  });

  test.each(["line", "overlay"] as const)(
    "a %s spark bridges a bucket without a value instead of plotting it as a low",
    (shape) => {
      const gappy = [{ id: "codex", values: [10, null, 10, 12] }];
      const { container } = render(<Spark series={gappy} colorBy="harness" shape={shape} />);
      // One line from the first value straight to the next, with no point at the empty bucket.
      expect(lineRuns(container)).toEqual([{ xs: ["0", "66.66666666666666", "100"], cap: null }]);
    },
  );

  test.each(["line", "overlay"] as const)(
    "a %s spark of zeros bridges a bucket without a value, as one with values does",
    (shape) => {
      const gappy = [{ id: "a", values: [0, null, 0] }];
      const { container } = render(<Spark series={gappy} colorBy="harness" shape={shape} />);
      expect(lineRuns(container)).toEqual([{ xs: ["0", "100"], cap: null }]);
    },
  );

  test("a spark follows the line style and its fill shares the curved edge", async () => {
    const { container } = render(
      <Spark series={[{ id: "all", values: [1, 4, 3, 2, 5] }]} colorBy="accent" shape="overlay" />,
    );
    const stroke = container.querySelector("path[stroke]")?.getAttribute("d");
    expect(stroke).toMatch(/C/u);
    expect(container.querySelector("path:not([stroke])")?.getAttribute("d")).toMatch(`${stroke}L`);

    await act(async () => {
      setAppearance({ chartStyle: CHART_STYLE_PRESETS.detailed });
    });
    expect(container.querySelector("path")).toBeNull();
    expect(lineRuns(container)).toEqual([{ xs: ["0", "25", "50", "75", "100"], cap: null }]);
  });

  test("a stacked spark breaks where no series has a value", () => {
    const gappy = [
      { id: "claude-code", values: [10, null, 10] },
      { id: "codex", values: [5, null, 5] },
    ];
    const { container } = render(<Spark series={gappy} colorBy="harness" shape="area" />);
    expect(lineRuns(container).slice(0, 2)).toEqual([
      { xs: ["0", "0"], cap: "round" },
      { xs: ["100", "100"], cap: "round" },
    ]);
  });

  test("a stacked spark counts one series' missing bucket as nothing where another has a value", () => {
    const stacked = [
      { id: "claude-code", values: [10, 10, 10] },
      { id: "codex", values: [5, null, 5] },
    ];
    const { container } = render(<Spark series={stacked} colorBy="harness" shape="area" />);
    expect(lineRuns(container).map((run) => run.xs)).toEqual([
      ["0", "50", "100"],
      ["0", "50", "100"],
    ]);
  });

  test.each(["line", "area", "overlay"] as const)(
    "a %s spark of one bucket draws its value across the width",
    (shape) => {
      const { container } = render(
        <Spark series={[{ id: "a", values: [5] }]} colorBy="neutral" shape={shape} />,
      );
      const points = container.querySelector("polyline")?.getAttribute("points")?.split(" ") ?? [];
      expect(points.map((point) => point.split(",")[0])).toEqual(["0", "100"]);
    },
  );

  test("past 30 buckets, neighbours merge, so a week of 4-hour bars draws 21", () => {
    const week = [{ id: "claude-code", values: Array.from({ length: 42 }, (_, i) => 1 + (i % 3)) }];
    const { container } = render(<Spark series={week} colorBy="harness" shape="bars" />);
    expect(container.querySelectorAll("span[style*='--h']")).toHaveLength(21);
  });

  test("a line spans at least its minimum, so a small wobble stays small", () => {
    const rate = [{ id: "all", values: [88, 89.5, 88] }];
    const heights = (minSpan: number) => {
      const { container } = render(
        <Spark series={rate} colorBy="neutral" shape="line" minSpan={minSpan} />,
      );
      const ys = (container.querySelector("polyline")?.getAttribute("points") ?? "")
        .split(" ")
        .map((point) => Number(point.split(",")[1]));
      cleanup();
      return Math.max(...ys) - Math.min(...ys);
    };
    // Unbounded, the 1.5-point move fills the box; at a 10-point span it takes a sixth of it.
    expect(heights(0)).toBeGreaterThan(20);
    expect(heights(10)).toBeLessThan(5);
  });

  test("one neutral series draws in the muted ink", () => {
    const { container } = render(
      <Spark series={[{ id: "all", values: [1, 2] }]} colorBy="neutral" shape="line" />,
    );
    expect(container.querySelector("polyline")?.getAttribute("stroke")).toBe("#737373");
  });
});
