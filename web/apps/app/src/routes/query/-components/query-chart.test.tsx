import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { BarChart } from "echarts/charts";
import { GridComponent } from "echarts/components";
import { init, use } from "echarts/core";
import { SVGRenderer } from "echarts/renderers";
import type { ChartOption } from "#/components/charts/options";
import { QueryChart } from "./query-chart";

use([BarChart, GridComponent, SVGRenderer]);

// happy-dom has no canvas; retain the options handed to the chart engine.
const engine = vi.hoisted(() => {
  const options: ChartOption[] = [];
  return { options };
});

test("exposes actual SQL point timestamps, zero and missing values with duplicate-name identities", async () => {
  const firstMs = Date.parse("2026-01-01T00:00:01.123Z");
  const secondMs = firstMs + 67_890;
  render(
    <QueryChart
      shape="stacked"
      plot={{
        axis: { kind: "time", column: "at" },
        valueColumns: ["value"],
        splitColumns: [],
        series: [
          {
            id: "[1]",
            name: "value",
            points: [
              [firstMs, 0],
              [secondMs, null],
            ],
          },
          { id: "[2]", name: "value", points: [[secondMs, 1.31]] },
        ],
      }}
    />,
  );
  expect(screen.queryByRole("table", { name: "Query visualization data" })).toBeNull();
  const summary = screen.getByText("View data", { exact: true });
  const details = summary.closest("details");
  if (details === null) throw new Error("missing data disclosure");
  details.open = true;
  fireEvent(details, new Event("toggle"));
  const table = await screen.findByRole("table", { name: "Query visualization data" });
  const rows = within(table)
    .getAllByRole("row")
    .map((row) => row.textContent);
  expect(rows.slice(1)).toEqual([
    "2026-01-01T00:00:01.123Zvalue ([1])0",
    "2026-01-01T00:00:01.123Zvalue ([2])No data",
    "2026-01-01T00:01:09.013Zvalue ([1])No data",
    "2026-01-01T00:01:09.013Zvalue ([2])1.31",
  ]);
});
vi.mock(import("#/components/charts/echarts-engine"), () => ({
  mountChart: () => ({
    setOption: (option: ChartOption) => engine.options.push(option),
    dispose: () => {},
    showTipAt: () => {},
    hideTip: () => {},
  }),
}));
afterEach(() => {
  cleanup();
  engine.options.length = 0;
});

test("wide numeric ticks stay inside the query chart on a phone", async () => {
  render(
    <QueryChart
      shape="stacked"
      plot={{
        axis: { kind: "time", column: "at" },
        valueColumns: ["requests"],
        splitColumns: [],
        series: [
          {
            id: "a",
            name: "Requests",
            points: [
              [0, 100_000],
              [1000, 1_000_000],
            ],
          },
        ],
      }}
    />,
  );
  await waitFor(() => expect(engine.options.length).toBeGreaterThan(0));
  const chart = init(null, null, { renderer: "svg", ssr: true, width: 280, height: 220 });
  try {
    chart.setOption({ ...engine.options.at(-1), tooltip: { show: false } });
    const tick = chart
      .getZr()
      .storage.getDisplayList(true)
      .find((element) => "text" in element.style && element.style["text"] === "1,000,000");
    if (tick === undefined) throw new Error("missing million tick");
    const bounds = tick.getBoundingRect().clone();
    bounds.applyTransform(tick.getComputedTransform());
    expect(bounds.width).toBeGreaterThan(36);
    expect(bounds.x).toBeGreaterThanOrEqual(2);
  } finally {
    chart.dispose();
  }
});

test("stacks sparse series at matching timestamps, keeping missing points explicit", async () => {
  const firstMs = Date.parse("2026-01-01T00:00:00Z");
  const secondMs = firstMs + 60_000;
  const thirdMs = secondMs + 60_000;
  render(
    <QueryChart
      shape="stacked"
      plot={{
        axis: { kind: "time", column: "at" },
        valueColumns: ["value"],
        splitColumns: [],
        series: [
          {
            id: "a",
            name: "A",
            points: [
              [firstMs, 10],
              [secondMs, 20],
            ],
          },
          {
            id: "b",
            name: "B",
            points: [
              [secondMs, 5],
              [thirdMs, 6],
            ],
          },
        ],
      }}
    />,
  );
  await waitFor(() => expect(engine.options.length).toBeGreaterThan(0));
  const chartSeries = [engine.options.at(-1)?.series ?? []].flat();
  expect(
    chartSeries.map((series) => ({
      data: series.data,
      stack: "stack" in series ? series.stack : undefined,
    })),
  ).toEqual([
    {
      stack: "query",
      data: [
        [firstMs, 10],
        [secondMs, 20],
        [thirdMs, null],
      ],
    },
    {
      stack: "query",
      data: [
        [firstMs, null],
        [secondMs, 5],
        [thirdMs, 6],
      ],
    },
  ]);
  const chart = init(null, null, { renderer: "svg", ssr: true, width: 600, height: 220 });
  try {
    chart.setOption({
      ...engine.options.at(-1),
      tooltip: { show: false },
      series: chartSeries.map((series, index) => ({
        ...series,
        itemStyle: { color: index === 0 ? "#0000ff" : "#ff0000" },
      })),
    });
    const bars = chart
      .getZr()
      .storage.getDisplayList(true)
      .filter(
        (element) =>
          element.type === "rect" && "fill" in element.style && element.style["fill"] === "#ff0000",
      )
      .map((element) => element.getBoundingRect());
    expect(bars).toHaveLength(2);
    // The drawn tops must represent 20 + 5 at t2 and 6 alone at t3.
    expect(bars[0]?.y).toBeCloseTo(chart.convertToPixel({ yAxisIndex: 0 }, 25));
    expect(bars[1]?.y).toBeCloseTo(chart.convertToPixel({ yAxisIndex: 0 }, 6));
  } finally {
    chart.dispose();
  }
});
