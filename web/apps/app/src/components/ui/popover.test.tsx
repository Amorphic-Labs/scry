import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { Popover, PopoverContent, PopoverTrigger } from "./popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "./tooltip";

afterEach(cleanup);

test("an open popover is a dialog named by its trigger, or by its own label when it has one", async () => {
  render(
    <>
      {/* A tooltip's trigger around the popover's gives it the tooltip's id, as the top bar's menu does. */}
      <Popover>
        <Tooltip>
          <TooltipTrigger render={<PopoverTrigger aria-label="Menu" />}>≡</TooltipTrigger>
          <TooltipContent>Appearance and settings</TooltipContent>
        </Tooltip>
        <PopoverContent>Theme</PopoverContent>
      </Popover>
      <Popover>
        <PopoverTrigger>Last 24 hours</PopoverTrigger>
        <PopoverContent aria-label="Time range">Presets</PopoverContent>
      </Popover>
    </>,
  );

  fireEvent.click(screen.getByRole("button", { name: "Menu" }));
  expect(await screen.findByRole("dialog", { name: "Menu" })).toBeDefined();
  fireEvent.click(screen.getByRole("button", { name: "Last 24 hours" }));
  expect(await screen.findByRole("dialog", { name: "Time range" })).toBeDefined();
});
