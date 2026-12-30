// @vitest-environment node
import { starterResult } from "./composition-fixture";
import type { QueryResultOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { starterParts } from "./starter-split";

/** Distinct chains may have the same starter and billing kind. */
function chainAnswer(
  rows: ReadonlyArray<[string, string, string, number | null]>,
): QueryResultOutput {
  return starterResult(rows.map(([, starter, kind, cost]) => [starter, kind, cost]));
}

// Every billing kind for each starter, over both chains, so a basis that adds another kind's
// dollars shows.
const MIXED = chainAnswer([
  ["main", "person", "metered", 1e9],
  ["main", "person", "overflow", 2e9],
  ["main", "person", "included", 40e9],
  ["main", "person", "unknown", 100e9],
  ["subagents", "harness", "metered", 3e9],
  ["subagents", "harness", "included", 50e9],
  ["main", "", "overflow", 4e9],
  ["main", "", "included", 60e9],
  ["subagents", "harness", "metered", null],
]);

test.each([
  {
    basis: "total",
    parts: [
      { key: "person", label: "Person", amount: 143 },
      { key: "harness", label: "Harness", amount: 53 },
      { key: "unknown", label: "Not recorded", amount: 64, tone: "muted" },
    ],
  },
  {
    basis: "spent",
    parts: [
      { key: "person", label: "Person", amount: 3 },
      { key: "harness", label: "Harness", amount: 3 },
      { key: "unknown", label: "Not recorded", amount: 4, tone: "muted" },
    ],
  },
  {
    basis: "plan_value",
    parts: [
      { key: "person", label: "Person", amount: 40 },
      { key: "harness", label: "Harness", amount: 50 },
      { key: "unknown", label: "Not recorded", amount: 60, tone: "muted" },
    ],
  },
] as const)("the starters' split counts only the billing kinds $basis adds", ({ basis, parts }) => {
  expect(starterParts(MIXED, basis)).toEqual(parts);
});

test("the starters' split leaves out turns with no recorded starter when they spent nothing", () => {
  expect(starterParts(chainAnswer([["main", "person", "metered", 2e9]]), "spent")).toEqual([
    { key: "person", label: "Person", amount: 2 },
    { key: "harness", label: "Harness", amount: 0 },
  ]);
});
