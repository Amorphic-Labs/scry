// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { numberedNames } from "./numbered-names";

test("duplicate names skip numbers already in use, regardless of the order of the rows", () => {
  const rows = [
    { id: "c", name: "Review" },
    { id: "a", name: "Review" },
    { id: "b", name: "#2 · Review" },
  ];
  const names = new Map([
    ["a", "#1 · Review"],
    ["c", "#3 · Review"],
  ]);
  expect(numberedNames(rows)).toEqual(names);
  expect(numberedNames(rows.toReversed())).toEqual(names);
});
