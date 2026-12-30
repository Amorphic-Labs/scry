import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { AppliedFilter } from "./applied-filter";

afterEach(cleanup);

test("the filter's menu button names its field with its value", () => {
  render(
    <AppliedFilter field="Model" value="claude-opus-4, gpt-5" onRemove={() => undefined}>
      {null}
    </AppliedFilter>,
  );

  expect(screen.getByRole("button", { name: "Model is claude-opus-4, gpt-5" })).toBeDefined();
});
