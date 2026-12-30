import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, onTestFinished, test } from "vite-plus/test";
import { setAppearance } from "#/lib/appearance";
import { ShortcutsSheet } from "./shortcuts-sheet";

afterEach(cleanup);

test("the sheet lists the keys that move through a table's rows", async () => {
  render(<ShortcutsSheet open onOpenChange={() => undefined} shortcuts={[]} />);

  const next = await screen.findByText("Next row");
  expect(next.nextElementSibling?.textContent).toBe("j");
  expect(screen.getByText("Open the row").nextElementSibling?.textContent).toBe("Enter");
});

test("the sheet says when single-key shortcuts are off, and where to turn them on", async () => {
  setAppearance({ hasSingleKeyShortcuts: false });
  onTestFinished(() => setAppearance({ hasSingleKeyShortcuts: true }));
  render(<ShortcutsSheet open onOpenChange={() => undefined} shortcuts={[]} />);

  expect(
    await screen.findByText(/^Single-key shortcuts are off in Settings → Appearance/u),
  ).toBeTruthy();
});
