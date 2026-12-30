import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { Button } from "./button";

afterEach(cleanup);

test("a loading button keeps its label, so its name and width hold", () => {
  render(<Button loading>Save filters</Button>);

  const button = screen.getByRole("button", { name: "Save filters" });
  expect(button.textContent).toBe("Save filters");
});

test("a loading button shows its spinner before its label", () => {
  render(<Button loading>Save filters</Button>);

  const button = screen.getByRole("button", { name: "Save filters" });
  expect(button.firstElementChild?.getAttribute("data-slot")).toBe("spinner");
});

test("a loading button is disabled and busy", () => {
  render(<Button loading>Save filters</Button>);

  const button = screen.getByRole("button", { name: "Save filters" });
  expect(button.hasAttribute("disabled")).toBe(true);
  expect(button.getAttribute("aria-busy")).toBe("true");
});

test("a button that isn't loading is enabled and not busy", () => {
  render(<Button>Save filters</Button>);

  const button = screen.getByRole("button", { name: "Save filters" });
  expect(button.hasAttribute("disabled")).toBe(false);
  expect(button.hasAttribute("aria-busy")).toBe(false);
});
