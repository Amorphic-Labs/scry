// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { defaultSessionColumns } from "./sessions-table";

test.each([
  [0, false, 9],
  [1030, false, 9],
  [774, false, 7],
  [630, false, 5],
  [390, true, 9],
])("a %ipx table (phone %s) defaults to %i columns", (width, isPhone, count) => {
  expect(defaultSessionColumns(width, isPhone).size).toBe(count);
});

test("a table that is too narrow for every base column drops Model and Project first", () => {
  const columns = defaultSessionColumns(774, false);
  expect(columns.has("model")).toBe(false);
  expect(columns.has("project")).toBe(false);
  expect(columns.has("session") && columns.has("cost")).toBe(true);
});
