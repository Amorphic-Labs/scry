// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { quantileHeat } from "./heat";

test.each([
  { name: "nothing", values: [1, 2, 3], value: 0, step: 0 },
  { name: "a negative value", values: [1, 2, 3], value: -5, step: 0 },
  { name: "any value over an empty list", values: [], value: 5, step: 0 },
  { name: "a list of only zeros", values: [0, 0, 0], value: 5, step: 0 },
  { name: "a value below the least", values: [10, 20, 30, 40], value: 1, step: 0 },
  { name: "the least value", values: [10, 20, 30, 40], value: 10, step: 0 },
  { name: "a value between two", values: [10, 20, 30, 40], value: 25, step: 4 },
  { name: "the greatest value", values: [10, 20, 30, 40], value: 40, step: 6 },
  { name: "a value above the greatest", values: [10, 20, 30, 40], value: 99, step: 7 },
  { name: "a value tied with several", values: [5, 5, 5, 5, 9, 9, 9, 9], value: 9, step: 4 },
  { name: "a value tied with the least", values: [5, 5, 5, 5, 9, 9, 9, 9], value: 5, step: 0 },
  { name: "unsorted values", values: [40, 10, 30, 20], value: 30, step: 4 },
  { name: "values with zeros left out", values: [0, 0, 10, 20], value: 20, step: 4 },
])("quantileHeat ranks $name by the values strictly below it", ({ values, value, step }) => {
  expect(quantileHeat(values)(value)).toBe(step);
});

test("quantileHeat ranks 200,000 values against each of 200,000 lookups at once", () => {
  const values = Array.from({ length: 200_000 }, (_, index) => index + 1);
  const heatOf = quantileHeat(values);
  const steps = values.map((value) => heatOf(value));
  expect(steps.at(0)).toBe(0);
  expect(steps.at(-1)).toBe(7);
}, 2000);
