import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { FilterChip } from "./filter-chip";

afterEach(cleanup);

test("an unset chip shows only its field, and nothing to remove", () => {
  render(
    <FilterChip field="Model" value={null} onRemove={vi.fn<() => void>()}>
      {null}
    </FilterChip>,
  );

  expect(screen.getByRole("button").textContent).toBe("Model");
  expect(screen.queryByRole("button", { name: "Remove the Model filter" })).toBeNull();
});

test("a set chip shows its field and value", () => {
  render(
    <FilterChip field="Model" value="gpt-5">
      {null}
    </FilterChip>,
  );

  expect(screen.getByRole("button").textContent).toBe("Modelgpt-5");
});

test("a set chip with a remove handler clears the filter on request", () => {
  const onRemove = vi.fn<() => void>();
  render(
    <FilterChip field="Model" value="gpt-5" onRemove={onRemove}>
      {null}
    </FilterChip>,
  );

  fireEvent.click(screen.getByRole("button", { name: "Remove the Model filter" }));
  expect(onRemove).toHaveBeenCalledOnce();
});
