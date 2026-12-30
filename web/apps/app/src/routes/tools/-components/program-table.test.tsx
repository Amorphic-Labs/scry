import { cleanup, fireEvent, screen, within } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { NO_BILLING_AMOUNTS } from "#/lib/billing";
import type { BillingAmounts } from "#/lib/billing";
import { renderInRouter } from "#/test-router";
import { ProgramTable } from "./program-table";
import type { ToolRow } from "./tool-rows";

afterEach(() => {
  cleanup();
});

/** A program's row named `name` whose shared context cost `amounts`. */
function row(name: string, amounts: BillingAmounts): ToolRow {
  return {
    id: name,
    kind: "shell",
    name,
    ref: { kind: "shell", name },
    harness: null,
    calls: 10,
    failures: 0,
    failureRate: 0,
    denied: 0,
    totalMs: 100,
    p50Ms: 10,
    p95Ms: 20,
    p99Ms: null,
    executionP50Ms: null,
    executionP95Ms: null,
    executionP99Ms: null,
    permissionCheckP95Ms: null,
    previousP95Ms: null,
    resultBytesP95: null,
    wait: { count: 0, ms: 0, p95Ms: null },
    decisions: null,
    outcome: null,
    attributed: null,
    contextTokens: null,
    contextCost: { amounts, unpricedKinds: new Set() },
    trend: [],
    problems: [],
  };
}

/** The names of the table's body rows, top to bottom. */
function rowNames(): string[] {
  return screen
    .getAllByRole("row")
    .slice(1)
    .map((tableRow) => within(tableRow).getAllByRole("cell")[0]?.textContent ?? "");
}

// Plan usage ranks "plan" above "api" at API prices, and below it in money spent.
const ROWS = [
  row("api", { ...NO_BILLING_AMOUNTS, metered: 2 }),
  row("plan", { ...NO_BILLING_AMOUNTS, metered: 1, included: 100 }),
];

test.each([
  { url: "/", order: ["plan", "api"] },
  { url: "/?basis=spent", order: ["api", "plan"] },
])("at $url Shared est. cost sorts by the money its cells show", async ({ url, order }) => {
  await renderInRouter(<ProgramTable rows={ROWS} exitCodes={new Map()} isPending={false} />, url);
  fireEvent.click(screen.getByRole("button", { name: "Shared est. cost" }));
  expect(rowNames()).toEqual(order);
});
