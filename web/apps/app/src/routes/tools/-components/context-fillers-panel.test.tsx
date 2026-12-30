import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import { cleanup, render, screen, within } from "@testing-library/react";
import type { ReactElement } from "react";
import { afterEach, expect, test } from "vite-plus/test";
import { NO_VALUE } from "#/components/charts/format";
import { NO_BILLING_AMOUNTS } from "#/lib/billing";
import { CONTEXT_COST_NOTE, SHARED_CONTEXT_COST_NOTE } from "./context-cost-text";
import { ContextFillersPanel } from "./context-fillers-panel";
import type { ToolRow } from "./tool-rows";

afterEach(() => {
  cleanup();
});

/** Renders `panel` in a router that has the tool page's path, which its rows link to. */
async function renderPanel(panel: ReactElement) {
  const rootRoute = createRootRoute({ component: () => panel });
  const toolRoute = createRoute({ getParentRoute: () => rootRoute, path: "/tools/$toolId" });
  const router = createRouter({
    routeTree: rootRoute.addChildren([toolRoute]),
    history: createMemoryHistory(),
  });
  await router.load();
  render(<RouterProvider router={router} />);
}

function row(id: string, overrides: Partial<ToolRow>): ToolRow {
  return {
    id,
    kind: "builtin",
    name: id,
    ref: { kind: overrides.kind ?? "builtin", name: id },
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
    wait: null,
    decisions: null,
    outcome: null,
    attributed: null,
    contextTokens: null,
    contextCost: null,
    trend: [],
    problems: [],
    ...overrides,
  };
}

/** Each table's body rows as their cells' text, top to bottom. */
function tableRows(): string[][][] {
  return screen.getAllByRole("table").map((table) =>
    within(table)
      .getAllByRole("row")
      .slice(1)
      .map((tableRow) =>
        within(tableRow)
          .getAllByRole("cell")
          .map((cell) => cell.textContent),
      ),
  );
}

const ROWS = [
  row("Read", {
    contextTokens: 300,
    contextCost: {
      amounts: { ...NO_BILLING_AMOUNTS, metered: 2 },
      unpricedKinds: new Set(["included"]),
    },
  }),
  row("linear", {
    kind: "mcp",
    contextTokens: 100,
    contextCost: { amounts: null, unpricedKinds: new Set(["included", "overflow"]) },
  }),
  row("Grep", { contextTokens: 600, contextCost: null }),
  row("Edit", {}),
  row("git", {
    kind: "shell",
    contextTokens: 900,
    contextCost: { amounts: NO_BILLING_AMOUNTS, unpricedKinds: new Set() },
  }),
];

test("tools rank by the context their results added, with their share and estimated cost", async () => {
  await renderPanel(
    <ContextFillersPanel
      ref={null}
      programsState={{ status: "success" }}
      programErrors={null}
      rows={ROWS}
      state={{ status: "success" }}
      errors={null}
      besidePrograms={null}
    />,
  );
  // Programs leads the panel since it pairs with the call map; the tools table follows.
  const [, tools] = tableRows();
  expect(tools).toEqual([
    ["Grep", "10", "600", "60%", NO_VALUE],
    [
      "Read",
      "10",
      "300",
      "30%",
      `≈Total at API prices, $2.00, API $2.00 A model with no price read results under Plan value. ${CONTEXT_COST_NOTE}`,
    ],
    [
      "linear",
      "10",
      "100",
      "10%",
      `No price, A model with no price read results under Extra usage, Plan value. ${CONTEXT_COST_NOTE}`,
    ],
  ]);
  expect(CONTEXT_COST_NOTE).toContain("leaves out the output tokens of the calls' arguments");
});

test("programs inside shell calls list apart, under shared headers, with no share of the whole", async () => {
  await renderPanel(
    <ContextFillersPanel
      ref={null}
      programsState={{ status: "success" }}
      programErrors={null}
      rows={ROWS}
      state={{ status: "success" }}
      errors={null}
      besidePrograms={null}
    />,
  );
  const [programs] = tableRows();
  expect(programs).toEqual([
    ["git", "10", "900", `≈Total at API prices, $0.00, $0.00 ${SHARED_CONTEXT_COST_NOTE}`],
  ]);
  expect(screen.getByRole("columnheader", { name: "Shared context" })).toBeDefined();
  expect(screen.getByRole("columnheader", { name: "Shared est. cost" })).toBeDefined();
});

test("with no measured result, the panel says so", async () => {
  await renderPanel(
    <ContextFillersPanel
      ref={null}
      programsState={{ status: "success" }}
      programErrors={null}
      rows={[row("Edit", {})]}
      state={{ status: "success" }}
      errors={null}
      besidePrograms={null}
    />,
  );
  expect(screen.getByText("No measured tool results in this range")).toBeDefined();
});
