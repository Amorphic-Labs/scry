import { expect, test } from "vite-plus/test";
import { waffleCells } from "./token-mix";

test("shares round to 20 cells by largest remainder", () => {
  expect(waffleCells([50, 30, 20])).toEqual([10, 6, 4]);
  expect(waffleCells([1, 1, 1])).toEqual([7, 7, 6]);
});

test("every kind with tokens takes a cell; the largest gives it back", () => {
  const cells = waffleCells([9_990, 0, 5, 5]);
  expect(cells).toEqual([18, 0, 1, 1]);
  expect(cells.reduce((a, b) => a + b, 0)).toBe(20);
});

test("no tokens, no cells", () => {
  expect(waffleCells([0, 0, 0, 0])).toEqual([0, 0, 0, 0]);
});
