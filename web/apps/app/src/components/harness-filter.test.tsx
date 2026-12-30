import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { HarnessFilter } from "./harness-filter";

afterEach(cleanup);

test("an applied Harness filter changes its value and can be removed", async () => {
  const change = vi.fn();
  render(<HarnessFilter value="claude-code" onChange={change} />);
  fireEvent.click(screen.getByRole("button", { name: "Harness Claude Code" }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Codex" }));
  expect(change).toHaveBeenLastCalledWith("codex");
  fireEvent.click(screen.getByRole("button", { name: "Remove the Harness filter" }));
  expect(change).toHaveBeenLastCalledWith(undefined);
});

test("Add filter opens the supported field then its captured harness choices", async () => {
  const change = vi.fn();
  render(<HarnessFilter value={undefined} onChange={change} />);
  fireEvent.click(screen.getByRole("button", { name: "Add filter" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Harness" }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Codex" }));
  expect(change).toHaveBeenCalledWith("codex");
});
