import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { ChartLegend } from "./chart-legend";
import { dataSeriesId } from "./series";

afterEach(cleanup);

const ENTRY = { id: "total", name: "Total", values: [1, 2], overall: 12.4, color: "#000" };

test.each([
  { moneyKind: "total" as const, shown: "Total≈$12.40" },
  { moneyKind: "plan_value" as const, shown: "Total≈$12.40" },
  { moneyKind: "spent" as const, shown: "Total$12.40" },
  { moneyKind: undefined, shown: "Total$12.40" },
])("a money key marks its figures with the $moneyKind prefix", ({ moneyKind, shown }) => {
  render(
    <ChartLegend
      entries={[ENTRY]}
      plotted={new Set([dataSeriesId(ENTRY.id)])}
      unit="usd"
      moneyKind={moneyKind}
      form="key"
      hidden={new Set()}
    />,
  );

  expect(screen.getByRole("listitem").textContent).toBe(shown);
  expect(screen.getByRole("button", { name: "Total", pressed: true })).toBeDefined();
});

test("a key of another unit ignores a money kind", () => {
  render(
    <ChartLegend
      entries={[{ ...ENTRY, overall: 1200 }]}
      plotted={new Set([dataSeriesId(ENTRY.id)])}
      unit="count"
      moneyKind="total"
      form="key"
      hidden={new Set()}
    />,
  );

  expect(screen.getByRole("listitem").textContent).toBe("Total1,200");
});

test("an entry's own money kind marks its figure in place of the chart's", () => {
  render(
    <ChartLegend
      entries={[
        { ...ENTRY, id: "metered", name: "API", moneyKind: "spent" },
        { ...ENTRY, id: "unknown", name: "Billing unknown", moneyKind: "unknown" },
        { ...ENTRY, id: "previous", name: "Previous period" },
      ]}
      plotted={new Set(["metered", "unknown", "previous"].map(dataSeriesId))}
      unit="usd"
      moneyKind="total"
      form="key"
      hidden={new Set()}
    />,
  );

  expect(screen.getAllByRole("listitem").map((item) => item.textContent)).toEqual([
    "API$12.40",
    "Billing unknown?$12.40",
    "Previous period≈$12.40",
  ]);
});
