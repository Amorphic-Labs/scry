import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { InputGroup, InputGroupAddon, InputGroupInput } from "./input-group";

afterEach(cleanup);

test("clicking an addon beside an input focuses the input", () => {
  render(
    <InputGroup>
      <InputGroupInput aria-label="Note" />
      <InputGroupAddon>Markdown</InputGroupAddon>
    </InputGroup>,
  );

  fireEvent.click(screen.getByText("Markdown"));
  expect(document.activeElement).toBe(screen.getByRole("textbox", { name: "Note" }));
});
