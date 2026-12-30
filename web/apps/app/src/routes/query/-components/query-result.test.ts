// @vitest-environment node
import type { QueryResultOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { QUERY_SERIES_MAX, queryChartFit, resultCsv } from "./query-result";
import type { QueryPlot } from "./query-result";
import { recentQueries } from "./query-input";

function answer(rows: QueryResultOutput["rows"]): QueryResultOutput {
  return {
    columns: ["at", "model", "count"],
    column_types: ["DateTime64(9, 'UTC')", "String", "UInt64"],
    rows,
    read: null,
    is_truncated: false,
  };
}

/** The plot a result suits, or a failure naming the fit it got instead. */
function plotOf(result: QueryResultOutput): QueryPlot {
  const fit = queryChartFit(result);
  if (fit.fit !== "chart") throw new Error(`cannot plot a result whose fit is ${fit.fit}`);
  return fit.plot;
}

test("plots quoted counts by the varying label in time order, retaining missing values", () => {
  const plot = plotOf(
    answer([
      ["2026-01-02 02:00:00.123456789", "first", "12"],
      ["2026-01-02 01:00:00", "first", null],
      ["2026-01-02 01:00:00", "second", "7"],
    ]),
  );
  expect(plot.axis).toEqual({ kind: "time", column: "at" });
  expect(plot.splitColumns).toEqual(["model"]);
  expect(plot.series.map(({ name, points }) => ({ name, points }))).toEqual([
    {
      name: "first",
      points: [
        [Date.parse("2026-01-02T01:00:00Z"), null],
        [Date.parse("2026-01-02T02:00:00.123Z"), 12],
      ],
    },
    { name: "second", points: [[Date.parse("2026-01-02T01:00:00Z"), 7]] },
  ]);
});

test("names series by the dimensions that vary only, and by value column when several", () => {
  const plot = plotOf({
    columns: ["hour", "tenant", "model", "calls", "tokens"],
    column_types: ["DateTime", "String", "String", "UInt64", "UInt64"],
    rows: [
      ["2026-01-02 01:00:00", "only", "a", "1", "10"],
      ["2026-01-02 01:00:00", "only", "b", "2", "20"],
    ],
    read: null,
    is_truncated: false,
  });
  expect(plot.splitColumns).toEqual(["model"]);
  expect(plot.series.map(({ name }) => name)).toEqual([
    "a, calls",
    "a, tokens",
    "b, calls",
    "b, tokens",
  ]);
});

test("charts numbers by category when the result has no time column", () => {
  const plot = plotOf({
    columns: ["model", "calls"],
    column_types: ["LowCardinality(String)", "UInt64"],
    rows: [
      ["b", "2"],
      ["a", "5"],
    ],
    read: null,
    is_truncated: false,
  });
  expect(plot.axis).toEqual({ kind: "category", column: "model", categories: ["b", "a"] });
  expect(plot.series.map(({ name, points }) => ({ name, points }))).toEqual([
    {
      name: "calls",
      points: [
        [0, 2],
        [1, 5],
      ],
    },
  ]);
});

test("offers no chart without a time or category column and a number", () => {
  expect(queryChartFit({ ...answer([]), rows: [] })).toEqual({ fit: "none" });
  expect(
    queryChartFit({
      columns: ["model"],
      column_types: ["String"],
      rows: [["a"]],
      read: null,
      is_truncated: false,
    }),
  ).toEqual({ fit: "none" });
});

test("names how many series a result splits into past the cap instead of drawing them", () => {
  const rows = Array.from({ length: QUERY_SERIES_MAX + 1 }, (_, index) => [
    "2026-01-02 01:00:00",
    `model-${String(index)}`,
    "1",
  ]);
  expect(queryChartFit(answer(rows))).toEqual({
    fit: "too-many",
    of: "series",
    count: QUERY_SERIES_MAX + 1,
  });
});

test("reads the timestamp in the column's zone rather than the browser's", () => {
  const result = answer([["2026-01-02 01:00:00", "a", "2"]]);
  result.column_types[0] = "DateTime('America/Los_Angeles')";
  expect(plotOf(result).series[0]?.points[0]?.[0]).toBe(Date.parse("2026-01-02T09:00:00Z"));
});

test.each([
  ["", null],
  [" ", null],
  [true, null],
  [[], null],
  [{}, null],
  [undefined, null],
  ["Infinity", null],
  ["NaN", null],
  ["1x", null],
  ["0x10", null],
  ["1.5", 1.5],
  ["-.5", -0.5],
  ["1e2", 100],
  ["+2.5E-1", 0.25],
  [0, 0],
  [1.5, 1.5],
  [null, null],
])("validates numeric cell %j before plotting", (cell, expected) => {
  const fit = queryChartFit(answer([["2026-01-02 01:00:00", "a", cell]]));
  if (cell === null || expected !== null) {
    expect(fit.fit === "chart" ? fit.plot.series[0]?.points[0]?.[1] : fit.fit).toBe(expected);
  } else expect(fit).toEqual({ fit: "none" });
});

test("keeps ambiguous or imprecise data available only in the table", () => {
  expect(queryChartFit(answer([["2026-01-02 01:00:00", "a", "9007199254740993"]]))).toEqual({
    fit: "none",
  });
  expect(
    queryChartFit(
      answer([
        ["2026-01-02 01:00:00", "a", "1"],
        ["2026-01-02 01:00:00", "a", "2"],
      ]),
    ),
  ).toEqual({ fit: "none" });
  expect(queryChartFit(answer([[null, "a", "1"]]))).toEqual({ fit: "none" });
});

test("exports quotes, newlines, duplicate headers and exact integers without object-key loss", () => {
  const result = answer([['a,"b\n', "literal", "9007199254740993"]]);
  result.columns = ["same", "same", "count"];
  expect(resultCsv(result)).toBe('"same","same","count"\r\n"a,""b\n","literal","9007199254740993"');
});

test("exports formula-starting cells with a quote prefix and NULL as an empty cell", () => {
  const result = answer([["=HYPERLINK(1)", "+a", "-1+2", "@a", "\tb", "\rc", null, "null", -1.5]]);
  result.columns = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
  expect(resultCsv(result).split("\r\n")[1]).toBe(
    `"'=HYPERLINK(1)","'+a","'-1+2","'@a","'\tb","'\rc","","null","-1.5"`,
  );
});

test("recent queries move a rerun to the front and retain at most fifty", () => {
  const history = Array.from({ length: 50 }, (_, index) => ({
    sql: `SELECT ${index}`,
    parameters: [],
  }));
  expect(recentQueries(history, { sql: "SELECT 20", parameters: [] })).toEqual([
    { sql: "SELECT 20", parameters: [] },
    ...history.filter(({ sql }) => sql !== "SELECT 20"),
  ]);
  const next = recentQueries(history, { sql: "SELECT 50", parameters: [] });
  expect(next).toHaveLength(50);
  expect(next.at(-1)).toEqual({ sql: "SELECT 48", parameters: [] });
});
