import { cleanup, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { renderInRouter } from "#/test-router";
import { SplitSpend } from "./split-spend";

afterEach(cleanup);

/** What the cell shows on screen: its text without what only screen readers hear. */
function visibleText(container: HTMLElement): string {
  const copy = container.cloneNode(true);
  if (!(copy instanceof HTMLElement)) throw new Error("a cell's copy is an element");
  for (const hidden of copy.querySelectorAll(".sr-only")) hidden.remove();
  return copy.textContent;
}

const AMOUNTS = { metered: 4.81, overflow: 0, included: 2.5, unknown: 0.69 };

test.each([
  { search: "", shown: "≈$8.00" },
  { search: "?basis=spent", shown: "$4.81" },
  { search: "?basis=plan_value", shown: "≈$2.50" },
])("a cell at '$search' shows the top bar's basis alone", async ({ search, shown }) => {
  await renderInRouter(
    <span data-testid="cell">
      <SplitSpend amounts={AMOUNTS} previous={null} note={null} />
    </span>,
    `/${search}`,
  );

  const cell = await screen.findByTestId("cell");
  expect(visibleText(cell).replaceAll(/\s/gu, "")).toBe(shown);
});
