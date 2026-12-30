import { cleanup, render } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { MoneyFigure } from "./money-cell";

afterEach(cleanup);

test("a figure names its billing kind to screen readers in place of its prefix", () => {
  const { container } = render(
    <>
      <MoneyFigure kind="spent" dollars={1} />
      <MoneyFigure kind="plan_value" dollars={2} />
      <MoneyFigure kind="unknown" dollars={3} />
    </>,
  );

  const spoken = [...container.querySelectorAll(".sr-only")].map((name) => name.textContent);
  expect(spoken).toEqual(["", "Plan value, ", "Billing unknown, "]);
});
