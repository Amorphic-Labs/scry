import { act, cleanup, fireEvent, screen, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { NO_VALUE } from "#/components/charts/format";
import { NO_BILLING_AMOUNTS } from "#/lib/billing";
import { renderInRouter } from "#/test-router";
import { CONTEXT_COST_NOTE } from "./context-cost-text";
import { ServerToolTable } from "./server-tool-table";
import type { ServerToolRow } from "./tool-page-rows";
import type { AttributedCost } from "./tool-rows";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

function row(id: string, overrides: Partial<ServerToolRow>): ServerToolRow {
  return {
    id,
    name: id,
    calls: 10,
    failures: 0,
    failureRate: 0,
    p50Ms: 10,
    p95Ms: 20,
    resultBytesP95: null,
    contextTokens: null,
    contextCost: null,
    attributed: null,
    wait: null,
    trend: [],
    ...overrides,
  };
}

/** The names of the table's body rows, top to bottom. */
function rowNames(): string[] {
  return screen
    .getAllByRole("row")
    .slice(1)
    .map((tableRow) => within(tableRow).getAllByRole("cell")[0]?.textContent ?? "");
}

/** The cell of the row named `name` in the column named `header`. */
function cellOf(name: string, header: string): HTMLElement | undefined {
  const at = screen
    .getAllByRole("columnheader")
    .findIndex((column) => column.textContent === header);
  return screen
    .getAllByRole("row")
    .map((tableRow) => within(tableRow).queryAllByRole("cell"))
    .find((cells) => cells[0]?.textContent === name)?.[at];
}

/** A row's attributed spend of `amounts` over its usage lines. */
function attributed(
  amounts: AttributedCost["amounts"],
  lines: { priced: number; unpriced: number },
  unpricedKinds: ReadonlyArray<"metered" | "included"> = [],
) {
  return {
    amounts,
    pricedLineCount: lines.priced,
    unpricedLineCount: lines.unpriced,
    unpricedKinds: new Set(unpricedKinds),
  };
}

const SPENT_ROWS = [
  row("zero", { attributed: attributed(NO_BILLING_AMOUNTS, { priced: 1, unpriced: 0 }) }),
  row("unknown", { attributed: attributed(null, { priced: 0, unpriced: 2 }, ["metered"]) }),
  row("partial", {
    attributed: attributed({ ...NO_BILLING_AMOUNTS, included: 1 }, { priced: 1, unpriced: 1 }, [
      "metered",
    ]),
  }),
  row("multiline", {
    attributed: attributed({ ...NO_BILLING_AMOUNTS, metered: 2 }, { priced: 2, unpriced: 0 }),
  }),
];

test("attributed dollars distinguish known zero, unavailable prices and a partial priced subtotal", async () => {
  await renderInRouter(<ServerToolTable rows={SPENT_ROWS} isPending={false} />, "/");
  // A known zero reads at the top bar's basis, the total at API prices by default.
  expect(cellOf("zero", "Attributed")?.textContent).toMatch(/^≈Total at API prices, \$0\.00,/u);
  expect(cellOf("unknown", "Attributed")?.textContent).toMatch(/^No price,/u);
  expect(cellOf("unknown", "Attributed")?.textContent).not.toContain("$0.00");
  expect(cellOf("partial", "Attributed")?.textContent).toContain("$1.00 · partial");
  expect(cellOf("partial", "Attributed")?.textContent).toContain(
    "1 priced usage lines; 1 unpriced usage lines",
  );
  expect(cellOf("partial", "Attributed")?.textContent).toContain("missing prices under API");
  expect(cellOf("multiline", "Attributed")?.textContent).toContain(
    "2 priced usage lines; 0 unpriced usage lines",
  );
});

test("sorting by Attributed puts a row with no price with the rows with no value, not at $0", async () => {
  await renderInRouter(<ServerToolTable rows={SPENT_ROWS} isPending={false} />, "/");
  fireEvent.click(screen.getByRole("button", { name: "Attributed" }));
  expect(rowNames()).toEqual(["multiline", "partial", "zero", "unknown"]);
});

test("sorting by Est. cost puts a row with no price with the rows with no value, not at $0", async () => {
  await renderInRouter(
    <ServerToolTable
      rows={[
        row("Read", {
          contextCost: {
            amounts: { ...NO_BILLING_AMOUNTS, metered: 2 },
            unpricedKinds: new Set(["included"]),
          },
        }),
        row("Grep", { contextCost: { amounts: NO_BILLING_AMOUNTS, unpricedKinds: new Set() } }),
        row("exec", {
          contextCost: { amounts: null, unpricedKinds: new Set(["included", "overflow"]) },
        }),
        row("git", {}),
      ]}
      isPending={false}
    />,
    "/",
  );
  fireEvent.click(screen.getByRole("button", { name: "Est. cost" }));
  expect(rowNames()).toEqual(["Read", "Grep", "exec", "git"]);
  expect(cellOf("git", "Est. cost")?.textContent).toBe(NO_VALUE);
});

// Plan usage ranks "plan" above "api" at API prices, and below it in money spent.
const BASIS_ROWS = [
  row("api", {
    contextCost: { amounts: { ...NO_BILLING_AMOUNTS, metered: 2 }, unpricedKinds: new Set() },
    attributed: attributed({ ...NO_BILLING_AMOUNTS, metered: 2 }, { priced: 1, unpriced: 0 }),
  }),
  row("plan", {
    contextCost: {
      amounts: { ...NO_BILLING_AMOUNTS, metered: 1, included: 100 },
      unpricedKinds: new Set(),
    },
    attributed: attributed(
      { ...NO_BILLING_AMOUNTS, metered: 1, included: 100 },
      { priced: 1, unpriced: 0 },
    ),
  }),
];

test.each([
  { url: "/", order: ["plan", "api"] },
  { url: "/?basis=spent", order: ["api", "plan"] },
])(
  "at $url Est. cost and Attributed sort by the money their cells show",
  async ({ url, order }) => {
    await renderInRouter(<ServerToolTable rows={BASIS_ROWS} isPending={false} />, url);
    for (const column of ["Est. cost", "Attributed"]) {
      fireEvent.click(screen.getByRole("button", { name: column }));
      expect(rowNames()).toEqual(order);
    }
  },
);

const FOCUSED_ROW = row("create_issue", {
  contextCost: { amounts: { ...NO_BILLING_AMOUNTS, metered: 2 }, unpricedKinds: new Set() },
  attributed: attributed({ ...NO_BILLING_AMOUNTS, unknown: 1 }, { priced: 1, unpriced: 0 }),
});

test("a focused row opens one tooltip, its Est. cost's, which carries the attributed spend's split", async () => {
  await renderInRouter(<ServerToolTable rows={[FOCUSED_ROW]} isPending={false} />, "/");
  const focused = screen.getAllByRole("row")[1];
  if (focused === undefined) throw new Error("no row");
  act(() => {
    focused.focus();
  });
  const tooltips = document.querySelectorAll<HTMLElement>("[data-slot=tooltip-content]");
  expect(tooltips).toHaveLength(1);
  const [tooltip] = tooltips;
  if (tooltip === undefined) throw new Error("no tooltip");
  // Its Est. cost split, then the attributed spend's under it.
  const text = tooltip.textContent;
  const parts = [
    "Est. cost",
    "API",
    "$2.00",
    "Attributed",
    "Billing unknown",
    "$1.00",
    "1 priced usage lines",
  ];
  expect(
    parts
      .map((part) => text.indexOf(part))
      .every((at, index, all) => at >= 0 && at > (all[index - 1] ?? -1)),
  ).toBe(true);
  expect(tooltip.textContent).toContain(CONTEXT_COST_NOTE);
  // Each cell still reads its own split to screen readers.
  expect(cellOf("create_issue", "Attributed")?.textContent).toContain(
    "$1.00, Billing unknown ?$1.00 1 priced usage lines; 0 unpriced usage lines.",
  );
});

test("hovering the attributed spend of a focused row opens no second tooltip over its Est. cost's", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  await renderInRouter(<ServerToolTable rows={[FOCUSED_ROW]} isPending={false} />, "/");
  const focused = screen.getAllByRole("row")[1];
  if (focused === undefined) throw new Error("no row");
  act(() => {
    focused.focus();
  });
  const cell = cellOf("create_issue", "Attributed");
  if (cell === undefined) throw new Error("no Attributed cell");
  const spend = within(cell).getByText("$1.00");
  fireEvent.pointerEnter(spend, { pointerType: "mouse" });
  fireEvent.mouseEnter(spend);
  fireEvent.mouseMove(spend);
  act(() => {
    vi.advanceTimersByTime(1000);
  });
  const tooltips = document.querySelectorAll("[data-slot=tooltip-content]");
  expect(tooltips).toHaveLength(1);
  expect(tooltips[0]?.textContent).toContain(CONTEXT_COST_NOTE);
});
