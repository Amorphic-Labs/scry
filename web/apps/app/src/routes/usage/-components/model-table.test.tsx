import { act, cleanup, fireEvent, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { NO_VALUE } from "#/components/charts/format";
import { BILLING_UNKNOWN_REASON, NO_BILLING_AMOUNTS } from "#/lib/billing";
import { renderInRouter } from "#/test-router";
import { ModelTable } from "./model-table";
import { HarnessShare } from "./harness-share";
import type { ModelStanding } from "./standings";

afterEach(() => {
  cleanup();
});

const CHART = {
  colors: new Map<string, string>(),
  metric: "spend",
  isComparisonPending: false,
} as const;

/** One model whose spend moved from the plan to an API key. */
const ROW = {
  id: "claude-code\u0000claude-opus-4-1",
  model: "claude-opus-4-1",
  harness: "claude-code",
  calls: 42,
  newTokens: 9000,
  cacheHit: null,
  amounts: { ...NO_BILLING_AMOUNTS, metered: 100 },
  usdPerMillion: null,
  previous: {
    newTokens: 8000,
    amounts: { ...NO_BILLING_AMOUNTS, included: 100 },
  },
} satisfies ModelStanding;

test("unpriced models and harnesses keep token counts without showing free usage or a cost drop", async () => {
  const model = {
    ...ROW,
    harness: "antigravity",
    amounts: null,
  };
  await renderInRouter(
    <>
      <ModelTable
        {...CHART}
        rows={[model]}
        isPending={false}
        comparedName="Previous period"
        newLabel={null}
      />
      <HarnessShare harnesses={[model]} state={{ status: "success" }} comparedName={null} />
    </>,
    "/",
  );
  expect(screen.getAllByText("Unpriced")).toHaveLength(2);
  expect(screen.queryByText(/\$\d/u)).toBeNull();
  expect(screen.getByText("9,000")).toBeDefined();
});

test("a recorded zero sorts above unpriced usage and has no change from an unpriced period", async () => {
  const unpriced = { ...ROW, id: "a", model: "A", amounts: null };
  const zero = { ...ROW, id: "b", model: "B", amounts: NO_BILLING_AMOUNTS, previous: unpriced };
  await renderInRouter(
    <ModelTable
      {...CHART}
      rows={[unpriced, zero, ROW]}
      isPending={false}
      comparedName="Previous period"
      newLabel={null}
    />,
    "/",
  );

  const [, measured, free, last] = screen.getAllByRole("row");
  expect(free?.lastElementChild?.textContent).toContain("$0.00");
  expect(free?.lastElementChild?.previousElementSibling?.textContent).toBe(NO_VALUE);
  expect(last?.lastElementChild?.textContent).toBe("Unpriced");

  // A missing price must not look like the largest drop in ascending order.
  const change = screen.getByRole("button", { name: "Change" });
  fireEvent.click(change);
  fireEvent.click(change);
  expect(screen.getAllByRole("row")[1]).toBe(measured);
});

test("a harness with a recorded zero still shows its price", async () => {
  await renderInRouter(
    <HarnessShare
      harnesses={[{ ...ROW, harness: "antigravity", amounts: NO_BILLING_AMOUNTS }]}
      state={{ status: "success" }}
      comparedName={null}
    />,
    "/",
  );
  expect(screen.getByRole("table").textContent).toContain("$0.00");
});

test("a focused row opens one tooltip, its spend's, with both periods' splits", async () => {
  await renderInRouter(
    <ModelTable
      {...CHART}
      rows={[ROW]}
      isPending={false}
      comparedName="Previous period"
      newLabel={null}
    />,
    "/",
  );

  const row = screen.getAllByRole("row").find((candidate) => candidate.tabIndex === 0);
  if (row === undefined) throw new Error("no model row");
  act(() => row.focus());

  await waitFor(() => {
    expect(document.querySelectorAll("[data-slot=tooltip-content]")).toHaveLength(1);
  });
  const tooltips = document.querySelectorAll<HTMLElement>("[data-slot=tooltip-content]");
  const [tooltip] = tooltips;
  if (tooltip === undefined) throw new Error("no tooltip");
  // A card of rows per billing kind under each period's name: the range's, then the compared one's.
  expect(tooltip.textContent).toBe(
    "This rangeAPI$100.00Previous periodPlan value≈Plan value, $100.00",
  );
});

test("current model rows stay visible while only the change is loading", async () => {
  await renderInRouter(
    <ModelTable
      {...CHART}
      rows={[{ ...ROW, previous: null }]}
      isPending={false}
      isComparisonPending
      comparedName="Previous period"
      newLabel={null}
    />,
    "/",
  );
  const table = screen.getByRole("table");
  expect(table.getAttribute("aria-busy")).toBe("true");
  expect(screen.getByRole("link", { name: /as primary model/u })).toBeTruthy();
  expect(table.querySelectorAll("tbody [data-slot=skeleton]")).toHaveLength(1);
});

test("a model row hands focus to one native link and j and k move one row at a time", async () => {
  const rows = [
    ROW,
    ...["gpt-5", "gpt-5.1"].map((model) => ({
      ...ROW,
      id: model,
      model,
      harness: "codex",
      amounts: { ...ROW.amounts, metered: 50 },
    })),
  ];
  await renderInRouter(
    <ModelTable {...CHART} rows={rows} isPending={false} comparedName={null} newLabel={null} />,
    "/",
  );
  const [first, next] = screen.getAllByRole("link", { name: /as primary model/u });
  const row = first?.closest("tr");
  if (!row || first === undefined || next === undefined) throw new Error("missing model links");
  act(() => row.focus());
  expect(document.activeElement).toBe(first);
  const destination = new URL(first.getAttribute("href") ?? "", "https://example.test");
  expect(destination.pathname).toBe("/sessions");
  expect(destination.searchParams.get("model")).toBe(JSON.stringify([ROW.model]));
  expect(destination.searchParams.get("harness")).toBe(JSON.stringify([ROW.harness]));
  fireEvent.keyDown(first, { key: "j" });
  expect(document.activeElement).toBe(next);
  expect(document.querySelectorAll("tbody [tabindex='0']")).toHaveLength(1);
  fireEvent.keyDown(next, { key: "k" });
  expect(document.activeElement).toBe(first);
});

test("a split holds no definition; the Spend header's info button defines Billing unknown", async () => {
  await renderInRouter(
    <ModelTable
      {...CHART}
      rows={[{ ...ROW, amounts: { ...NO_BILLING_AMOUNTS, unknown: 100 } }]}
      isPending={false}
      comparedName={null}
      newLabel={null}
    />,
    "/",
  );

  const row = screen.getAllByRole("row").find((candidate) => candidate.tabIndex === 0);
  if (row === undefined) throw new Error("no model row");
  act(() => row.focus());
  await waitFor(() => {
    expect(document.querySelector("[data-slot=tooltip-content]")).not.toBeNull();
  });
  const tooltip = document.querySelector("[data-slot=tooltip-content]");
  expect(tooltip?.textContent).toContain("Billing unknown");
  expect(tooltip?.textContent).not.toContain(BILLING_UNKNOWN_REASON);

  fireEvent.click(screen.getByRole("button", { name: "About spend" }));
  expect(screen.getByText(BILLING_UNKNOWN_REASON, { exact: false })).toBeDefined();
});

test.each([
  { url: "/", cost: "≈Total at API prices, $120.00" },
  { url: "/?basis=spent", cost: "$100.00" },
  { url: "/?basis=plan_value", cost: "≈Plan value, $20.00" },
])("at $url the Cost column shows the top bar's basis", async ({ url, cost }) => {
  await renderInRouter(
    <ModelTable
      {...CHART}
      rows={[{ ...ROW, amounts: { ...NO_BILLING_AMOUNTS, metered: 100, included: 20 } }]}
      isPending={false}
      comparedName={null}
      newLabel={null}
    />,
    url,
  );

  // The cell reads its figure, then its split for screen readers.
  expect(screen.getAllByRole("cell").at(-1)?.textContent.split(", API")[0]).toBe(cost);
});
