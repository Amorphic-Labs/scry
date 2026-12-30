import { cleanup, within } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { RowFocusContext } from "#/components/ui/row-tooltip";
import { BILLING_UNKNOWN_REASON } from "#/lib/billing";
import { renderInRouter } from "#/test-router";
import { SpendAmount } from "./spend-amount";

afterEach(cleanup);

test("a focused row's spend opens its split as rows, then why billing is unknown and what it leaves out", async () => {
  await renderInRouter(
    <RowFocusContext value>
      <SpendAmount
        cost={{ metered: 0, overflow: 0, included: 1_000_000_000, unknown: 2_000_000_000 }}
        unpricedLineCount={1}
      />
    </RowFocusContext>,
    "/",
  );

  const tooltip = document.querySelector<HTMLElement>("[data-slot=tooltip-content]");
  if (tooltip === null) throw new Error("the split isn't in the tooltip");
  // Each split row reads its kind's name, then its figure beside it.
  const figureOf = (kind: string) =>
    within(tooltip).getByText(kind).nextElementSibling?.textContent;
  expect(figureOf("Plan value")).toBe("≈Plan value, $1.00");
  expect(figureOf("Billing unknown")).toBe("?Billing unknown, $2.00");
  expect(figureOf("Total (API prices)")).toBe("≈Total at API prices, $3.00");
  expect(
    within(tooltip)
      .getAllByRole("paragraph")
      .map((note) => note.textContent),
  ).toEqual([BILLING_UNKNOWN_REASON, "Leaves out 1 unpriced call line"]);
});

test.each([
  { url: "/", shown: /^≈Total at API prices, \$10\.50, API \$1\.00 · Plan value ≈\$9\.08/u },
  { url: "/?basis=spent", shown: /^\$1\.00, API \$1\.00 · Plan value ≈\$9\.08/u },
  { url: "/?basis=plan_value", shown: /^≈Plan value, \$9\.08, API \$1\.00 · Plan value ≈\$9\.08/u },
])("a spend at $url prints its amount toward the top bar's basis", async ({ url, shown }) => {
  await renderInRouter(
    <SpendAmount
      cost={{ metered: 1_000_000_000, overflow: 0, included: 9_080_000_000, unknown: 420_000_000 }}
      unpricedLineCount={0}
    />,
    url,
  );

  const amount = document.querySelector("[data-slot=tooltip-trigger]");
  expect(amount?.textContent).toMatch(shown);
});
