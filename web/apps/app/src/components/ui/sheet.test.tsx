import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { Sheet, SheetContent, SheetTitle } from "./sheet";

afterEach(cleanup);

function renderSheet({ modal }: { modal: boolean | "trap-focus" }) {
  const onOpenChange = vi.fn<(open: boolean) => void>();
  const onListClick = vi.fn<() => void>();
  render(
    <>
      <button type="button" onClick={onListClick}>
        Next session
      </button>
      <Sheet open modal={modal} onOpenChange={(open) => onOpenChange(open)}>
        <SheetContent>
          <SheetTitle>ses_01</SheetTitle>
        </SheetContent>
      </Sheet>
    </>,
  );
  return { onOpenChange, onListClick };
}

test("a modal sheet dims the page behind a backdrop", () => {
  renderSheet({ modal: true });

  expect(document.querySelector("[data-slot=sheet-overlay]")).not.toBeNull();
});

test("a sheet beside the page has no backdrop, leaves the page usable and closes on Escape", () => {
  const { onOpenChange, onListClick } = renderSheet({ modal: false });

  expect(document.querySelector("[data-slot=sheet-overlay]")).toBeNull();
  fireEvent.pointerDown(screen.getByRole("button", { name: "Next session" }));
  fireEvent.click(screen.getByRole("button", { name: "Next session" }));
  expect(onListClick).toHaveBeenCalledOnce();
  expect(onOpenChange).not.toHaveBeenCalled();

  fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
  expect(onOpenChange).toHaveBeenCalledWith(false);
});

test("a sheet that traps the focus keeps the panel's look and closes the page to the keyboard", async () => {
  const { onOpenChange } = renderSheet({ modal: "trap-focus" });

  expect(document.querySelector("[data-slot=sheet-overlay]")).toBeNull();
  await vi.waitFor(() => {
    expect(document.activeElement?.closest("[role=dialog]")).not.toBeNull();
  });
  // The page under the panel leaves the accessibility tree, and Tab can't reach it.
  expect(screen.queryByRole("button", { name: "Next session" })).toBeNull();

  fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
  expect(onOpenChange).toHaveBeenCalledWith(false);
});
