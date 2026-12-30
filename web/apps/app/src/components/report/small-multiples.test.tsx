import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { SmallMultiples } from "./small-multiples";

afterEach(cleanup);

test("a running total's hover reads the bucket's own value under the total so far", async () => {
  const { container } = render(
    <SmallMultiples
      items={[
        {
          id: "opus",
          label: "Opus",
          values: [1, 3, 6],
          bucketValues: [1, 2, 3],
          color: "red",
          total: "6",
        },
      ]}
      startLabel="Nov 5"
      endLabel="Nov 7"
      bucketLabels={["Through Nov 5", "Through Nov 6", "Through Nov 7"]}
      previousName="Previous period"
      format={(value) => `${String(value)} calls`}
      label="Calls by model"
      shape="step"
    />,
  );
  const plot = container.querySelector("svg")?.parentElement;
  if (plot === null || plot === undefined) throw new Error("the panel has no plot");
  plot.getBoundingClientRect = () => new DOMRect(0, 0, 300, 56);

  // The middle third of the plot is the second bucket.
  fireEvent.pointerMove(plot, { clientX: 150 });

  await screen.findByText("Through Nov 6");
  expect(screen.getByText("In this bucket").nextElementSibling?.textContent).toBe("2 calls");
  expect(screen.getByText("3 calls")).toBeDefined();
});
