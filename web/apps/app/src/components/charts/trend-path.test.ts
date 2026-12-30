// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { trendPath } from "./trend-path";

function x(i: number) {
  return i * 10;
}

function y(i: number) {
  return i === 1 ? 8 : 2;
}

test("curves hit the same peaks and use the same controls on both sides of a band", () => {
  const run = [0, 1, 2];
  const { stroke, fill } = trendPath(run, x, y, { isSmooth: true, lower: y });
  expect(stroke).toBe("M0,2C4,2 6,8 10,8C14,8 16,2 20,2");
  expect(fill).toBe(`${stroke}L20,2C16,2 14,8 10,8C6,8 4,2 0,2Z`);
});

test("straight lines and gaps leave no curved segments", () => {
  expect(trendPath([0, 1, 2], x, y, { isSmooth: false }).stroke).toBe("M0,2L10,8L20,2");
  expect(trendPath([0, 1, 3], x, y, { isSmooth: true }).stroke).toBe("M0,2C4,2 6,8 10,8L30,2");
});
