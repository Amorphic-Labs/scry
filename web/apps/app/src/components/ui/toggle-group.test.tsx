import { cleanup, render, screen } from "@testing-library/react";
import type { CSSProperties } from "react";
import { afterEach, expect, test } from "vite-plus/test";
import { ToggleGroup, ToggleGroupItem } from "./toggle-group";

afterEach(cleanup);

interface InsetStyle extends CSSProperties {
  "--inset": number;
}

test("a caller's style keeps the gap the group sets from its spacing", () => {
  const inset: InsetStyle = { "--inset": 3 };
  render(
    <ToggleGroup spacing={2} style={inset} aria-label="Shape">
      <ToggleGroupItem value="bars">Bars</ToggleGroupItem>
    </ToggleGroup>,
  );
  const group = screen.getByRole("group", { name: "Shape" });

  expect(group.style.getPropertyValue("--gap")).toBe("2");
  expect(group.style.getPropertyValue("--inset")).toBe("3");
});
