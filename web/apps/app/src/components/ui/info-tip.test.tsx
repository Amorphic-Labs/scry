import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { InfoTip } from "./info-tip";

afterEach(cleanup);

const DEFINITION = "Spend is estimated at API prices.";

function renderTip() {
  render(
    <>
      <InfoTip label="About Spend">
        <p>{DEFINITION}</p>
      </InfoTip>
      <button type="button">Next</button>
    </>,
  );
  return screen.getByRole("button", { name: "About Spend" });
}

/** Waits out the popover's exit, after which its content leaves the page. */
async function closed() {
  await waitFor(() => {
    expect(screen.queryByText(DEFINITION)).toBeNull();
  });
}

test("the button is named by its label and starts closed", () => {
  renderTip();

  expect(screen.queryByText(DEFINITION)).toBeNull();
});

test("hovering opens it after the tooltips' delay", async () => {
  const button = renderTip();

  // React reads a pointer entering from `pointerover`; Base UI opens once the mouse rests on it.
  fireEvent.pointerOver(button, { pointerType: "mouse" });
  fireEvent.mouseEnter(button);
  fireEvent.mouseMove(button);
  expect(screen.queryByText(DEFINITION)).toBeNull();
  expect(await screen.findByText(DEFINITION, {}, { timeout: 1000 })).toBeDefined();
});

test("keyboard focus opens it and leaves the focus on the button; Tab onward closes it", async () => {
  const button = renderTip();

  act(() => button.focus());
  expect(screen.getByText(DEFINITION)).toBeDefined();
  expect(document.activeElement).toBe(button);

  // The tip closes on the Tab key itself, before the focus moves.
  fireEvent.keyDown(button, { key: "Tab" });
  await closed();
});

test("Enter on a tip the focus opened moves the focus into it; Escape returns it", async () => {
  const button = renderTip();

  act(() => button.focus());
  // A button's Enter and Space arrive as a click.
  fireEvent.click(button);

  expect(button.getAttribute("aria-expanded")).toBe("true");
  expect(document.activeElement?.contains(screen.getByText(DEFINITION))).toBe(true);

  fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
  await closed();
  expect(document.activeElement).toBe(button);
});

test("a click opens and closes it", async () => {
  const button = renderTip();

  fireEvent.click(button);
  expect(screen.getByText(DEFINITION)).toBeDefined();
  fireEvent.click(button);
  await closed();
});

test("Escape closes it and returns the focus to the button, which doesn't reopen it", async () => {
  const button = renderTip();

  fireEvent.click(button);
  expect(screen.getByText(DEFINITION)).toBeDefined();
  fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });

  await closed();
  expect(document.activeElement).toBe(button);
});
