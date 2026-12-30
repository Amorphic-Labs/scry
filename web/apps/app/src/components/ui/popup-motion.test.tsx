import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { Sheet, SheetContent, SheetTitle } from "./sheet";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "./tooltip";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

test("a tooltip waits before opening, so a pointer crossing a table flashes none", () => {
  vi.useFakeTimers();
  render(
    <TooltipProvider>
      <Tooltip>
        <TooltipTrigger>$21.84</TooltipTrigger>
        <TooltipContent>API $21.84</TooltipContent>
      </Tooltip>
    </TooltipProvider>,
  );

  const trigger = screen.getByText("$21.84");
  fireEvent.pointerEnter(trigger, { pointerType: "mouse" });
  fireEvent.mouseEnter(trigger);
  fireEvent.mouseMove(trigger);
  act(() => {
    vi.advanceTimersByTime(200);
  });
  expect(screen.queryByText("API $21.84")).toBeNull();
  act(() => {
    vi.advanceTimersByTime(300);
  });
  expect(screen.getByText("API $21.84")).toBeDefined();
});

test("a tooltip skips its fade when Base UI marks the open as instant", () => {
  render(
    <Tooltip open>
      <TooltipTrigger>$21.84</TooltipTrigger>
      <TooltipContent>API $21.84</TooltipContent>
    </Tooltip>,
  );

  expect(screen.getByText("API $21.84").className).toContain("data-instant:transition-none");
});

test("a tooltip its caller opens from the keyboard shows without a fade", () => {
  render(
    <Tooltip open>
      <TooltipTrigger>$21.84</TooltipTrigger>
      <TooltipContent isInstant>API $21.84</TooltipContent>
    </Tooltip>,
  );

  expect(screen.getByText("API $21.84").className).not.toContain("transition-[opacity,scale]");
});

test("a sheet opened from the keyboard opens without sliding", () => {
  render(
    <Sheet open>
      <SheetContent isInstant>
        <SheetTitle>ses_01</SheetTitle>
      </SheetContent>
    </Sheet>,
  );

  expect(screen.getByRole("dialog").className).not.toContain("transition-[opacity,translate]");
  expect(document.querySelector("[data-slot=sheet-overlay]")?.className).not.toContain(
    "transition-opacity",
  );
});
